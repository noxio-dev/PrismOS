// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The terminals (phase 3.3): two ttys, each with its own line
// discipline -- the console one fed by the keyboard and echoing to the
// text screen, the serial one fed by COM1's receive queue and echoing
// to the serial line (that is what 3.3.5 means: /dev/ttyS0 has a queue
// of its own, the console merge is over).
//
//   * `termios` state per terminal, exchanged with ring 3 through the
//     TCGETS / TCSETS pair (the Linux x86-64 struct layout, 60 bytes) --
//     mlibc's tcgetattr / tcsetattr / isatty ride on those;
//   * a line discipline each: canonical mode (ICANON) assembles a line,
//     echoes (ECHO), erases whole characters (ECHOE -- a wide CJK glyph
//     loses both of its cells), kills the line (^U) and answers ^D with
//     an end of file.  ISIG turns ^C into SIGINT for the foreground
//     process group of that terminal (the shell owns that number
//     through TIOCSPGRP, see fd.rs) and ^\ into SIGQUIT; without a
//     foreground the reader parked on the tty gets it.  Raw mode
//     (ICANON clear) hands bytes through as they come -- what a program
//     like cube puts the terminal into for its keyboard;
//   * the input is drained by `pump()`: from the read paths (syscall
//     context) and from the tick (so a ^C typed while nothing reads is
//     still acted on within one tick).  Every entry into the discipline
//     runs with interrupts masked: the two callers must not interleave
//     their queue pops, and the keyboard / serial rings are SPSC.
//
// Sessions (roadmap 3.3.4): the foreground number is a process group
// (what TIOCSPGRP exchanges); a ^C is delivered to the whole group.  A
// session claims its controlling terminal with TIOCSCTTY, and /dev/tty
// routes to it (fd.rs).

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::user::process;
use crate::user::signal;

// --------------------------------------------------------------- termios

// c_iflag (the Linux values)
const ICRNL: u32 = 0o400;
// c_oflag
const OPOST: u32 = 0o1;
const ONLCR: u32 = 0o4;
// c_cflag
const CS8: u32 = 0o60;
const CREAD: u32 = 0o200;
// c_lflag
const ISIG: u32 = 0o1;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;
const IEXTEN: u32 = 0o100000;

// c_cc indices (the Linux order)
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VSUSP: usize = 10;
const NCCS: usize = 32;

/// The `c_iflag` / `c_oflag` / `c_cflag` / `c_lflag` bits this side of the
/// tty looks at; everything else is stored and handed back untouched.
const KNOWN_LFLAG: u32 = ISIG | ICANON | ECHO | ECHOE | ECHOK | IEXTEN;

// ------------------------------------------------------------ the two ttys

/// Which terminal: the console one (keyboard in, text screen out), the
/// serial one (COM1's queue in, COM1 out) -- /dev/ttyS0's own discipline --
/// or one of the pseudoterminal pairs (index 0..MAX_PTYS).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Term {
    Console,
    Serial,
    Pty(usize),
}

/// How many pseudoterminal slots exist (/dev/ptmx allocates one, its
/// slave is /dev/pts/<n>).
pub const MAX_PTYS: usize = 32;

/// The state of one terminal.  Everything below is touched only under
/// masked interrupts (see the header): the discipline is not re-entrant.
struct Tty {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    cc: [u8; NCCS],
    /// Canonical line under assembly (without its terminator).
    canon: Vec<u8>,
    /// Completed lines (canonical reads pop one per read; an empty entry
    /// is the end of file a ^D produced).
    lines: VecDeque<Vec<u8>>,
    /// Raw mode's byte queue.
    raw: VecDeque<u8>,
    /// The foreground process group (TIOCSPGRP): who a ^C is for.
    fg: AtomicU64,
    /// The size TIOCSWINSZ stored (user/winsize_core.rs `pack`); 0 = none,
    /// TIOCGWINSZ then reports the console's own text grid.
    winsz: AtomicU64,
    /// The process parked in a read of this tty, if any (the ^C fallback
    /// when nobody claimed the foreground).
    reader: AtomicU64,
    /// Bytes of a multi-byte character being echoed: the tty sees input one
    /// byte at a time, the console wants whole characters.
    echo_utf8: Vec<u8>,
    /// How many screen cells the character the last erase dropped occupied
    /// (1 or 2 -- the erase echo repeats the sequence that many times).
    echo_width: usize,
    /// PTY master-side output (slave writes and input echo).
    out: VecDeque<u8>,
    /// PTY slot bookkeeping: allocated, locked by TIOCSPTLCK until
    /// unlockpt, and the live-open counts on each end.
    pty_active: bool,
    pty_locked: bool,
    pty_master_open: u32,
    pty_slave_open: u32,
    /// The slave was open once: only then does its absence mean a hangup.
    pty_slave_seen: bool,
    /// TIOCPKT: what the master reads starts with a control byte.
    pty_packet: bool,
}

impl Tty {
    const fn new() -> Tty {
        let mut cc = [0u8; NCCS];
        cc[VINTR] = 0x03; // ^C
        cc[VQUIT] = 0x1C; // ^\
        cc[VERASE] = 0x7F; // backspace
        cc[VKILL] = 0x15; // ^U
        cc[VEOF] = 0x04; // ^D
        cc[VTIME] = 0;
        cc[VMIN] = 1;
        cc[VSUSP] = 0x1A; // ^Z
        Tty {
            iflag: ICRNL,
            oflag: OPOST | ONLCR,
            cflag: CS8 | CREAD,
            lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | IEXTEN,
            cc,
            canon: Vec::new(),
            lines: VecDeque::new(),
            raw: VecDeque::new(),
            fg: AtomicU64::new(0),
            winsz: AtomicU64::new(0),
            reader: AtomicU64::new(0),
            echo_utf8: Vec::new(),
            echo_width: 1,
            out: VecDeque::new(),
            pty_active: false,
            pty_locked: false,
            pty_master_open: 0,
            pty_slave_open: 0,
            pty_slave_seen: false,
            pty_packet: false,
        }
    }
}

static mut CONSOLE_TTY: Tty = Tty::new();
static mut SERIAL_TTY: Tty = Tty::new();
static mut PTYS: [Tty; MAX_PTYS] = [const { Tty::new() }; MAX_PTYS];

/// The tty of `which`, under the masked-interrupt contract of the
/// discipline (the caller has the flags saved).
///
/// # Safety
/// Interrupts must be masked by the caller.
unsafe fn tty_of(which: Term) -> &'static mut Tty {
    // SAFETY: as the contract; the two statics never alias a live caller.
    unsafe {
        match which {
            Term::Console => &mut *addr_of_mut!(CONSOLE_TTY),
            Term::Serial => &mut *addr_of_mut!(SERIAL_TTY),
            Term::Pty(n) => {
                debug_assert!(n < MAX_PTYS);
                let base = addr_of_mut!(PTYS) as *mut Tty;
                &mut *base.add(n)
            }
        }
    }
}

/// Longest canonical line (like the kernel's line reader buffer).
const LINE_MAX: usize = 1024;

// ------------------------------------------------------------- discipline

/// Next input byte of `which`, or None when idle.  The console tty reads
/// the keyboard, the serial tty COM1's receive ring -- a queue of its
/// own (the pre-3.3.5 merge, where the serial line fed the console, is
/// what this split replaces).
fn get_input_byte(which: Term) -> Option<u8> {
    match which {
        Term::Console => {
            if let Some(c) = crate::hw::kbd::pop_char() {
                return Some(c);
            }
            // The rescue merge (no userland session -- the kernel shell
            // owns the console): the serial line feeds the console tty
            // the way it always did, so a program the kernel shell execs
            // answers a keyboard typed over the null-modem cable.  With a
            // session up the two terminals stay strangers: ttyS0's queue
            // is its getty's, and the console is the keyboard's.
            if process::init_pid().is_none() {
                return crate::arch::serial::pop_rx();
            }
            None
        }
        Term::Serial => crate::arch::serial::pop_rx(),
        Term::Pty(_) => None,
    }
}

/// Drain whatever is pending through both disciplines (echo, line
/// assembly, ISIG).  Called from the tick and from the read paths -- a
/// ^C typed while the foreground process renders is acted on within one
/// tick, not at its next read.
pub fn pump() {
    pump_term(Term::Console);
    pump_term(Term::Serial);
}

/// Drain one terminal's pending input.
pub fn pump_term(which: Term) {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: interrupts masked; the discipline is single-threaded by this
    // guard (the tick and a read path can never interleave a pop).
    let mut n = 0usize; // TEMP
    unsafe {
        while let Some(b) = get_input_byte(which) {
            feed(which, b);
            n += 1; // TEMP
        }
    }
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
    if n > 0 { // TEMP: locate the burst-typing stall (pump vs take vs copy_out)
        let w = if matches!(which, Term::Serial) { "ser" } else { "cons" };
        // crate::kprintln!("[pump] {} n={}", w, n);
    }
}

/// One input byte through the discipline (interrupts are masked by the
/// caller: `pump`, the ioctl paths and the read paths' take).
///
/// # Safety
/// Only under the `pump` / masked-interrupt contract; touches the tty state.
unsafe fn feed(which: Term, mut b: u8) {
    // SAFETY: as the contract.
    let tty = unsafe { tty_of(which) };
    if tty.lflag & ISIG != 0 {
        if b == tty.cc[VINTR] {
            tty.canon.clear();
            if tty.lflag & ECHO != 0 {
                echo(which, "^C\n");
            }
            raise(which, signal::SIGINT);
            return;
        }
        if b == tty.cc[VQUIT] {
            tty.canon.clear();
            if tty.lflag & ECHO != 0 {
                echo(which, "^\\\n");
            }
            raise(which, 3); // SIGQUIT
            return;
        }
        if b == tty.cc[VSUSP] {
            // No stop / continue yet: swallow it rather than inject a
            // control byte into the stream.
            return;
        }
    }
    if b == b'\r' && tty.iflag & ICRNL != 0 {
        b = b'\n';
    }
    if tty.lflag & ICANON != 0 {
        if b == tty.cc[VERASE] {
            if tty.canon.is_empty() {
                return;
            }
            // Erase the last character -- a whole character: a wide glyph
            // loses both of its cells (the same walk the kernel reader
            // does in lib/line.rs).
            erase_tail(tty);
            if tty.lflag & (ECHO | ECHOE) == (ECHO | ECHOE) {
                for _ in 0..tty.echo_width {
                    echo(which, "\u{8} \u{8}");
                }
                tty.echo_width = 1;
            }
            return;
        }
        if b == tty.cc[VKILL] {
            // Kill the line: erase it cell by cell (ECHOK, like ^U in the
            // kernel reader).
            while !tty.canon.is_empty() {
                erase_tail(tty);
                if tty.lflag & (ECHO | ECHOE) == (ECHO | ECHOE) {
                    for _ in 0..tty.echo_width {
                        echo(which, "\u{8} \u{8}");
                    }
                }
            }
            tty.echo_width = 1;
            return;
        }
        if b == tty.cc[VEOF] {
            // The line is complete as it stands; an empty one is the end
            // of the file the next read reports as a 0 count.
            tty.lines.push_back(core::mem::take(&mut tty.canon));
            return;
        }
        // A full line drops further characters (the terminator excepted)
        // instead of growing forever.
        if tty.canon.len() >= LINE_MAX && b != b'\n' {
            return;
        }
        tty.canon.push(b);
        if b == b'\n' {
            // The terminator is part of the line, like every unix.
            tty.lines.push_back(core::mem::take(&mut tty.canon));
        }
    } else {
        // Raw mode: bytes go through as they come; a read answers what is
        // there (VMIN above 1 counts as 1), and `dry_wait` when it is dry.
        tty.raw.push_back(b);
    }
    if tty.lflag & ECHO != 0 {
        echo_char(which, b);
    }
}

/// Drop the last character of the line under assembly and remember how
/// many screen cells it occupied (the erase echo needs the width).
///
/// # Safety
/// Under the masked-interrupt discipline contract; `tty` is the caller's.
unsafe fn erase_tail(tty: &mut Tty) {
    let mut start = tty.canon.len() - 1;
    while start > 0 && tty.canon[start] & 0xC0 == 0x80 {
        start -= 1;
    }
    let w = core::str::from_utf8(&tty.canon[start..])
        .ok()
        .and_then(|s| s.chars().next())
        .map_or(1, crate::console::char_width);
    tty.canon.truncate(start);
    tty.echo_width = w;
}

/// Deliver `sig` to the foreground process group of `which`, or to the
/// parked reader when nobody claimed it.  Nobody -- drop it.
///
/// # Safety
/// Under the `pump` masked-interrupt contract (may end the caller).
unsafe fn raise(which: Term, sig: u64) {
    let fg = fg_pgrp(which);
    if fg != 0 {
        signal::signal_pgrp(fg, sig);
        return;
    }
    let target = reader_pid(which);
    if target == 0 {
        return;
    }
    if target == process::tgid() {
        // Ourselves -- the interrupted process (the tick pumped) or the
        // caller of the read that pumped: pending for a handler (delivered
        // at the syscall return), the default action applied at once
        // (which never returns, exactly like the watchdog's tick exit).
        if let Some(cur) = process::current() {
            if cur.signals.queues(sig) {
                cur.signals.pending |= 1 << sig;
                return;
            }
        }
        process::exit_current(process::Outcome::Signaled(sig));
    } else {
        // Another process: it cannot be on the CPU (single CPU, we are),
        // so the whole kill path is safe from here.
        let _ = signal::sys_kill(target, sig);
    }
}

/// The tty's own output.  The console tty writes the text screen and
// only it (the serial line carries the serial session, kernel messages
// and whatever a program sends to /dev/console -- a console session
// echoing over ttyS0 would make two prompts per keystroke); the serial
/// tty writes COM1, newline expanded the way the OPOST / ONLCR flag
/// pair says (the line's own idea of oflag).
fn echo(which: Term, s: &str) {
    match which {
        Term::Console => crate::console::write_local(s.as_bytes()),
        Term::Serial => {
            let onlcr = {
                // SAFETY: an atomic-less read of a u32 the discipline owns
                // under masked interrupts; echo is only called from there.
                unsafe { tty_of(Term::Serial).oflag & (OPOST | ONLCR) == (OPOST | ONLCR) }
            };
            for &b in s.as_bytes() {
                if b == b'\n' && onlcr {
                    crate::arch::serial::write_byte(b'\r');
                }
                crate::arch::serial::write_byte(b);
            }
        }
        Term::Pty(n) => {
            // SAFETY: called from the discipline under masked interrupts.
            let tty = unsafe { tty_of(Term::Pty(n)) };
            let opost = tty.oflag & OPOST != 0;
            let onlcr = opost && tty.oflag & ONLCR != 0;
            for &b in s.as_bytes() {
                if b == b'\n' && onlcr {
                    tty.out.push_back(b'\r');
                }
                tty.out.push_back(b);
            }
        }
    }
}

/// Echo one input byte the way a terminal does (ECHOCTL): newline and tab
/// as themselves, any other control character as `^X`, printable ASCII
/// as is, and multi-byte UTF-8 once the whole character has arrived.
fn echo_char(which: Term, b: u8) {
    // SAFETY: the echo_utf8 staging belongs to the discipline; echo_char
    // is only called from feed (interrupts masked).
    // What the terminal shows for the byte: a whole string (the
    // multi-byte case), or nothing while a sequence is still arriving.
    let shown: Option<String> = unsafe {
        let tty = tty_of(which);
        if b >= 0x80 || !tty.echo_utf8.is_empty() {
            if b < 0x80 {
                // A sequence cut short by an ASCII byte: show the damage
                // once, then carry on with the byte itself.
                tty.echo_utf8.clear();
                Some(String::from("?"))
            } else {
                tty.echo_utf8.push(b);
                // 0 = a whole character, 1 = still incomplete, 2 = invalid.
                let state = match core::str::from_utf8(&tty.echo_utf8) {
                    Ok(_) => 0,
                    Err(e) if e.error_len().is_none() && tty.echo_utf8.len() < 4 => 1,
                    Err(_) => 2,
                };
                match state {
                    0 => {
                        let s = core::str::from_utf8(&tty.echo_utf8)
                            .map_or_else(|_| String::from("?"), String::from);
                        tty.echo_utf8.clear();
                        Some(s)
                    }
                    1 => None,
                    _ => {
                        tty.echo_utf8.clear();
                        Some(String::from("?"))
                    }
                }
            }
        } else {
            match b {
                b'\n' => Some(String::from("\n")),
                b'\t' => Some(String::from("\t")),
                0x00..=0x1F | 0x7F => {
                    Some(format!("^{}", (b ^ 0x40) as char))
                }
                // Printable ASCII: the byte itself.
                _ => Some(String::from((b as char).encode_utf8(&mut [0u8; 4]))),
            }
        }
    };
    if let Some(s) = shown {
        echo(which, &s);
    }
}

// ------------------------------------------------------------ the read side

/// Take up to `out.len()` bytes of completed input.  A canonical read
/// answers at most one line (an empty one is the end of file); a raw read
/// takes whatever is queued.  None = nothing complete yet.
pub fn take(which: Term, out: &mut [u8]) -> Option<usize> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: interrupts masked; the queues are ours for the duration.
    let r = unsafe {
        let tty = tty_of(which);
        if tty.lflag & ICANON != 0 {
            let mut line = tty.lines.pop_front()?;
            let n = out.len().min(line.len());
            out[..n].copy_from_slice(&line[..n]);
            if n < line.len() {
                line.drain(..n);
                tty.lines.push_front(line); // the remainder waits for the next read
            }
            Some(n)
        } else {
            let mut n = 0;
            while n < out.len() {
                match tty.raw.pop_front() {
                    Some(b) => out[n] = b,
                    None => break,
                }
                n += 1;
            }
            (n > 0).then_some(n)
        }
    };
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Whether a read of `which` has something to answer right now (poll /
/// select's probe).  Raw mode also counts undrained hardware bytes: the
/// read path pumps before it takes.
pub fn readable(which: Term) -> bool {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only look under masked interrupts.
    let r = unsafe {
        let tty = tty_of(which);
        if tty.lflag & ICANON != 0 {
            !tty.lines.is_empty()
        } else {
            !tty.raw.is_empty()
                || match which {
                    Term::Console => crate::hw::kbd::has_char(),
                    Term::Serial => crate::arch::serial::has_byte(),
                    Term::Pty(_) => false,
                }
        }
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// How long a read of the empty terminal waits, in ms: `None` until a byte
/// comes, `Some(t)` for a program that asked for VMIN = 0 in raw mode -- the
/// read then answers 0 after VTIME tenths of a second, at once when VTIME is
/// 0 too (btop empties the keyboard queue this way).
pub fn dry_wait(which: Term) -> Option<u64> {
    // SAFETY: a read-only look, from the read path as `queue_depths`.
    unsafe {
        let tty = tty_of(which);
        if tty.lflag & ICANON != 0 || tty.cc[VMIN] != 0 {
            None
        } else {
            Some(tty.cc[VTIME] as u64 * 100)
        }
    }
}

/// Queue depths for diagnostics: (raw bytes still in the discipline's
/// raw queue, canonical lines waiting to be taken).
pub fn queue_depths(which: Term) -> (usize, usize) {
    // SAFETY: read-only look under masked interrupts (the read paths
    // already mask before calling pump/take; diagnostics run inside that
    // window in practice).  Lock-free: atomics/field loads only.
    unsafe {
        let tty = tty_of(which);
        (tty.raw.len(), tty.lines.len())
    }
}

/// Whether the hardware still holds undrained input for `which`.
pub fn hardware_pending(which: Term) -> usize {
    match which {
        Term::Console => crate::hw::kbd::has_char() as usize,
        Term::Serial => crate::arch::serial::has_byte() as usize,
        Term::Pty(_) => 0,
    }
}
/// The read paths call this on entry and clear it (`0`) on the way out.
pub fn set_reader(which: Term, pid: u64) {
    // SAFETY: the tty is only touched under masked interrupts; this is an
    // atomic store on a static.
    unsafe { tty_of(which).reader.store(pid, Ordering::Relaxed) };
}

/// Drop everything both disciplines hold (phase 3.3's rescue hand-over:
/// what was typed during a dying session belongs to nobody).  The
/// foreground claims go with them -- the kernel shell owns the console
/// input again (and COM1's ring drains to nobody until the next serial
/// session opens).
pub fn reset_input() {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: the disciplines are ours under masked interrupts.
    unsafe {
        for which in [Term::Console, Term::Serial] {
            let t = tty_of(which);
            t.canon.clear();
            t.lines.clear();
            t.raw.clear();
            t.reader.store(0, Ordering::Relaxed);
            t.fg.store(0, Ordering::Relaxed);
        }
    }
    // SAFETY: flags came from cli_save on this stack.
    unsafe { crate::arch::irq::restore(flags) };
}

/// The parked reader of `which`, if any.
pub fn reader_pid(which: Term) -> u64 {
    // SAFETY: atomic load of a static.
    unsafe { tty_of(which).reader.load(Ordering::Relaxed) }
}

/// The foreground process group of `which` (TIOCSPGRP), 0 when unclaimed.
pub fn fg_pgrp(which: Term) -> u64 {
    // SAFETY: atomic load of a static.
    unsafe { tty_of(which).fg.load(Ordering::Relaxed) }
}

/// Claim the foreground of `which` (TIOCSPGRP): the shell parks its own
/// process group at the prompt and the group of the command it runs
/// while it waits.
pub fn set_fg(which: Term, pgrp: u64) {
    // SAFETY: atomic store on a static.
    unsafe { tty_of(which).fg.store(pgrp, Ordering::Relaxed) };
}

// -------------------------------------------------------------- the ioctls

/// `struct termios`, the x86-64 Linux layout mlibc's tcgetattr reads:
/// four u32 flags, c_line, c_cc[32], then the (padded) speed pair -- 60
/// bytes exactly, the size the pre-3.3 TCGETS used to zero out.
pub const TERMIOS_LEN: usize = 60;

/// Serialize the termios state of `which` into `out` (exactly
/// TERMIOS_LEN bytes).
pub fn get_termios(which: Term, out: &mut [u8; TERMIOS_LEN]) {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: read-only copy under masked interrupts.
    let (iflag, oflag, cflag, lflag, cc) = unsafe {
        let t = tty_of(which);
        (t.iflag, t.oflag, t.cflag, t.lflag, t.cc)
    };
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
    out[0..4].copy_from_slice(&iflag.to_le_bytes());
    out[4..8].copy_from_slice(&oflag.to_le_bytes());
    out[8..12].copy_from_slice(&cflag.to_le_bytes());
    out[12..16].copy_from_slice(&lflag.to_le_bytes());
    out[16] = 0; // c_line: the only line there is
    out[17..49].copy_from_slice(&cc);
    out[49..52].fill(0);
    out[52..56].copy_from_slice(&38400u32.to_le_bytes()); // ispeed (B38400)
    out[56..60].copy_from_slice(&38400u32.to_le_bytes()); // ospeed
}

/// Install a termios state of `which` (TCSETS / TCSETSW / TCSETSF -- the
/// three differ only in flushing rules we cannot wait for; the input
/// queue is flushed when ICANON is toggled, the honest part of
/// TCSAFLUSH).
pub fn set_termios(which: Term, bytes: &[u8; TERMIOS_LEN]) {
    let read_u32 = |off: usize| u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
    let oflag = read_u32(4) & (OPOST | ONLCR);
    let cflag = read_u32(8) & (CS8 | CREAD);
    let lflag = read_u32(12) & KNOWN_LFLAG;
    let mut cc = [0u8; NCCS];
    cc.copy_from_slice(&bytes[17..49]);
    let flags = crate::arch::irq::save_disable();
    // SAFETY: the discipline is ours under masked interrupts.
    unsafe {
        let t = tty_of(which);
        let was_canon = t.lflag & ICANON != 0;
        // Input translations: ICRNL is honoured as the program asks.  A
        // curses program (nano) turns it off with nonl() so that Enter
        // (CR) stays distinct from Ctrl-J (NL); forcing it on made every
        // Enter arrive as ^J.  The other directions are not modelled here.
        t.iflag = read_u32(0) & ICRNL;
        t.oflag = oflag;
        t.cflag = cflag;
        t.lflag = lflag;
        // A control character of 0 _disable_s its function (POSIX): only
        // copy the ones that stay alive so the defaults survive a raw
        // program restoring a zeroed struct.
        if cc[VINTR] != 0 {
            t.cc[VINTR] = cc[VINTR];
        }
        if cc[VQUIT] != 0 {
            t.cc[VQUIT] = cc[VQUIT];
        }
        if cc[VERASE] != 0 {
            t.cc[VERASE] = cc[VERASE];
        }
        if cc[VKILL] != 0 {
            t.cc[VKILL] = cc[VKILL];
        }
        if cc[VEOF] != 0 {
            t.cc[VEOF] = cc[VEOF];
        }
        t.cc[VTIME] = cc[VTIME];
        t.cc[VMIN] = cc[VMIN];
        if cc[VSUSP] != 0 {
            t.cc[VSUSP] = cc[VSUSP];
        }
        if was_canon != (lflag & ICANON != 0) {
            // Mode change: what the old mode had assembled cannot mean
            // anything to the new one.
            t.canon.clear();
            t.lines.clear();
            t.raw.clear();
        }
    }
    // SAFETY: as cli_save.
    unsafe { crate::arch::irq::restore(flags) };
}

/// The size TIOCGWINSZ reports for `which`: what TIOCSWINSZ stored, else
/// the text grid below (user/winsize_core.rs).
pub fn winsize(which: Term) -> crate::user::winsize_core::Winsize {
    let (cols, rows) = text_dims(which);
    // SAFETY: atomic load of a static.
    let stored = unsafe { tty_of(which).winsz.load(Ordering::Relaxed) };
    crate::user::winsize_core::resolve(stored, cols, rows)
}

/// TIOCSWINSZ: remember a size for `which` (all zeros = forget it).
/// When the size really changes the foreground group gets SIGWINCH, which is
/// how a full-screen program knows it must redraw.
pub fn set_winsize(which: Term, ws: crate::user::winsize_core::Winsize) {
    let before = crate::user::winsize_core::pack(winsize(which));
    // SAFETY: atomic store on a static.
    unsafe { tty_of(which).winsz.store(crate::user::winsize_core::pack(ws), Ordering::Relaxed) };
    let fg = fg_pgrp(which);
    if fg != 0 && crate::user::winsize_core::pack(winsize(which)) != before {
        crate::user::signal::signal_pgrp(fg, crate::user::signal::SIGWINCH);
    }
}

/// Text grid of a terminal (TIOCGWINSZ): the framebuffer's own geometry,
/// 80x25 in VGA text mode.  The serial line has no geometry -- the
/// zeros a real unix answers for ttyS0 before anything sets it.
pub fn text_dims(which: Term) -> (usize, usize) {
    match which {
        Term::Console | Term::Pty(_) => crate::console::text_dims(),
        Term::Serial => (0, 0),
    }
}

// ------------------------------------------------------------------- ptys

/// Allocate the next free pseudoterminal for /dev/ptmx: locked until
/// unlockpt (TIOCSPTLCK), master side held once.  None when all MAX_PTYS
/// slots are in use.
pub fn pty_alloc() -> Option<usize> {
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slots are ours under masked interrupts.
    let r = unsafe {
        let base = addr_of_mut!(PTYS) as *mut Tty;
        let mut found = None;
        for i in 0..MAX_PTYS {
            let t = &mut *base.add(i);
            if !t.pty_active {
                *t = Tty::new();
                t.pty_active = true;
                t.pty_locked = true;
                t.pty_master_open = 1;
                t.pty_slave_open = 0;
                found = Some(i);
                break;
            }
        }
        found
    };
    // SAFETY: flags came from save_disable on this stack.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Whether slot `n` is currently allocated.
pub fn pty_exists(n: usize) -> bool {
    if n >= MAX_PTYS {
        return false;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: field read under masked interrupts.
    let r = unsafe { tty_of(Term::Pty(n)).pty_active };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Acquire the slave side (/dev/pts/<n> or /dev/tty): allowed only while
/// the master is open and the slot was unlocked by unlockpt.
pub fn pty_open_slave(n: usize) -> bool {
    if n >= MAX_PTYS {
        return false;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    let r = unsafe {
        let t = tty_of(Term::Pty(n));
        if t.pty_active && !t.pty_locked && t.pty_master_open > 0 {
            t.pty_slave_open += 1;
            t.pty_slave_seen = true;
            true
        } else {
            false
        }
    };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Lock/unlock a pseudoterminal (TIOCSPTLCK on the master).
pub fn pty_set_lock(n: usize, locked: bool) {
    if n >= MAX_PTYS {
        return;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    unsafe {
        let t = tty_of(Term::Pty(n));
        if t.pty_active {
            t.pty_locked = locked;
        }
    }
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
}

/// TIOCPKT / TIOCGPKT on the master: set packet mode if asked to, and say
/// what it is now.
pub fn pty_packet(n: usize, set: Option<bool>) -> bool {
    if n >= MAX_PTYS {
        return false;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    let r = unsafe {
        let t = tty_of(Term::Pty(n));
        if let Some(on) = set {
            t.pty_packet = on;
        }
        t.pty_packet
    };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Whether the master end of slot `n` is still open.
pub fn pty_master_alive(n: usize) -> bool {
    if n >= MAX_PTYS {
        return false;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    let r = unsafe {
        let t = tty_of(Term::Pty(n));
        t.pty_active && t.pty_master_open > 0
    };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Whether slot `n` still has a slave side: false once its last description
/// is closed, not before the first is opened.
pub fn pty_slave_alive(n: usize) -> bool {
    if n >= MAX_PTYS {
        return false;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    let r = unsafe {
        let t = tty_of(Term::Pty(n));
        t.pty_active && (t.pty_slave_open > 0 || !t.pty_slave_seen)
    };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Whether the master has bytes waiting for a read.
pub fn pty_has_output(n: usize) -> bool {
    if n >= MAX_PTYS {
        return false;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    let r = unsafe { !tty_of(Term::Pty(n)).out.is_empty() };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Take up to `out.len()` bytes the slave side produced (or echoed) for
/// the master.  None when nothing is queued.
pub fn pty_master_take(n: usize, out: &mut [u8]) -> Option<usize> {
    if n >= MAX_PTYS {
        return None;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: queue under masked interrupts.
    let r = unsafe {
        let t = tty_of(Term::Pty(n));
        if t.out.is_empty() {
            None
        } else {
            let mut k = 0;
            if t.pty_packet && !out.is_empty() {
                out[0] = 0; // TIOCPKT_DATA; no flow control here to report
                k = 1;
            }
            while k < out.len() {
                match t.out.pop_front() {
                    Some(b) => out[k] = b,
                    None => break,
                }
                k += 1;
            }
            Some(k)
        }
    };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    r
}

/// Feed bytes written on the master into the slave's line discipline
/// (echo, canonical assembly, ISIG) -- what the "input" of a pty is.
pub fn pty_input(n: usize, data: &[u8]) {
    if n >= MAX_PTYS {
        return;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: discipline under masked interrupts.
    unsafe {
        if tty_of(Term::Pty(n)).pty_active {
            for &b in data {
                feed(Term::Pty(n), b);
            }
        }
    }
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    crate::user::fd::unix::notify();
}

/// Output written on the slave travels to the master's queue, with the
/// line's OPOST / ONLCR translation.  Answers how many input bytes fit
/// (the queue is bounded; a short count is a legal write).
pub fn pty_slave_write(n: usize, data: &[u8]) -> usize {
    if n >= MAX_PTYS {
        return 0;
    }
    const OUT_MAX: usize = 64 * 1024;
    let flags = crate::arch::irq::save_disable();
    // SAFETY: queue under masked interrupts.
    let wrote = unsafe {
        let t = tty_of(Term::Pty(n));
        let opost = t.oflag & OPOST != 0;
        let onlcr = opost && t.oflag & ONLCR != 0;
        let mut done = 0usize;
        for &b in data {
            let extra = if b == b'\n' && onlcr { 1 } else { 0 };
            if t.out.len() + 1 + extra > OUT_MAX {
                break;
            }
            if extra != 0 {
                t.out.push_back(b'\r');
            }
            t.out.push_back(b);
            done += 1;
        }
        done
    };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    if wrote > 0 {
        crate::user::fd::unix::notify();
    }
    wrote
}

/// One master description closed.  On the last one the slave gets SIGHUP
/// for its foreground group and reads start answering EIO; the slot is
/// freed once the slave is gone too.
pub fn pty_close_master(n: usize) {
    if n >= MAX_PTYS {
        return;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    let (fg, freed) = unsafe {
        let t = tty_of(Term::Pty(n));
        let mut fg = 0u64;
        let mut freed = false;
        if t.pty_active && t.pty_master_open > 0 {
            t.pty_master_open -= 1;
            if t.pty_master_open == 0 {
                fg = t.fg.load(Ordering::Relaxed);
                t.fg.store(0, Ordering::Relaxed);
                if t.pty_slave_open == 0 {
                    *t = Tty::new();
                    freed = true;
                }
            }
        }
        (fg, freed)
    };
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    if fg != 0 {
        signal::signal_pgrp(fg, signal::SIGHUP);
    }
    let _ = freed;
    crate::user::fd::unix::notify();
}

/// One slave description closed.  The master learns about it (EIO / HUP
/// once the count reaches zero); the slot is freed if the master is gone.
pub fn pty_close_slave(n: usize) {
    if n >= MAX_PTYS {
        return;
    }
    let flags = crate::arch::irq::save_disable();
    // SAFETY: slot state under masked interrupts.
    unsafe {
        let t = tty_of(Term::Pty(n));
        if t.pty_active {
            if t.pty_slave_open > 0 {
                t.pty_slave_open -= 1;
            }
            if t.pty_slave_open == 0 && t.pty_master_open == 0 {
                *t = Tty::new();
            }
        }
    }
    // SAFETY: as save_disable.
    unsafe { crate::arch::irq::restore(flags) };
    crate::user::fd::unix::notify();
}
