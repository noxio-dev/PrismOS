// SPDX-License-Identifier: GPL-3.0-or-later
//
// Kernel console: always the serial port, plus VGA text or the framebuffer
// depending on what the loader tells us is available.

use core::fmt;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::boot::{BootInfo, FLAG_FB, FLAG_VGATEXT};
use crate::console::ansi::{self, Action, Out};
use crate::console::fb::FbConsole;
use crate::arch::serial;
use crate::arch::vga::Vga;

struct Console {
    vga: Option<Vga>,
    fb: Option<FbConsole>,
}

static mut CONSOLE: Console = Console { vga: None, fb: None };

/// True while the boot splash owns the screen: text still goes to the serial
/// line (and the kernel log) but not to the display.
static SPLASH: AtomicBool = AtomicBool::new(false);

/// Last progress value given to `splash_progress`: the timer tick redraws the
/// animated bar with it.
static SPLASH_PCT: AtomicU32 = AtomicU32::new(0);

impl fmt::Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            if ch == '\n' {
                serial::write_byte(b'\r');
            }
            // The serial line carries UTF-8 as is.
            let mut buf = [0u8; 4];
            for &b in ch.encode_utf8(&mut buf).as_bytes() {
                serial::write_byte(b);
            }
            if SPLASH.load(Ordering::Relaxed) {
                continue;
            }
            if let Some(v) = self.vga.as_mut() {
                v.put_char(ch);
            }
            if let Some(f) = self.fb.as_mut() {
                f.put_char(ch);
            }
        }
        Ok(())
    }
}

/// Bring up the console. Only the serial port works before this is called.
pub fn init(bi: Option<&BootInfo>) {
    serial::init();
    // SAFETY: single CPU, called once at boot before anything else prints.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    if let Some(bi) = bi {
        if bi.flags & FLAG_VGATEXT != 0 {
            let mut v = Vga::new();
            v.clear();
            c.vga = Some(v);
        }
        if bi.flags & FLAG_FB != 0 {
            c.fb = FbConsole::new(bi.fb);
        }
    } else {
        // No boot info: assume legacy VGA text, the safest guess on a PC.
        let mut v = Vga::new();
        v.clear();
        c.vga = Some(v);
    }
}

/// Serializes _print across CPUs (phase 1.5 SMP): the IrqGuard only stops
/// re-entrancy on the LOCAL cpu; another cpu printing concurrently would
/// interleave on the serial line and the framebuffer.
static PRINT_LOCK: crate::lib::spin::SpinLock<()> = crate::lib::spin::SpinLock::new(());

/// Break the console lock before printing a FATAL diagnostic (#PF/exception
/// report, panic).  The faulting code may itself have been inside `_print`
/// holding PRINT_LOCK; without this the report would spin on it forever and
/// the machine would freeze silently instead of showing the crash.
///
/// # Safety
/// Call only on a path that never resumes the interrupted code.
pub unsafe fn break_print_lock() {
    PRINT_LOCK.force_unlock();
    // A crash report must be readable: take the splash off first.
    splash_end();
}

pub fn _print(args: fmt::Arguments) {
    use fmt::Write;
    // Keep IRQ-context prints from interleaving with task-context ones, on
    // this cpu (IrqGuard) and across cpus (the spin lock).  No deadlock is
    // possible: nothing takes PRINT_LOCK twice on the same cpu, and no
    // interrupt handler prints while the holder is in IRQ context.
    let _guard = crate::arch::irq::IrqGuard::new();
    let _cross = PRINT_LOCK.lock();
    // Format once into a stack buffer so the kernel log ring (dmesg) can
    // record the exact same text; no allocation, safe before heap init.
    let mut buf = LogBuf::default();
    let _ = buf.write_fmt(args);
    // SAFETY: single CPU; the guard serializes output paths.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    let _ = c.write_str(buf.as_str());
    // One copy to the screen per print call, not one per character.
    if !SPLASH.load(Ordering::Relaxed) {
        if let Some(f) = c.fb.as_mut() {
            f.flush();
        }
    }
    // Tee into the ring while the boot log plays (before the shell starts).
    if crate::lib::klog::boot_capturing() {
        crate::lib::klog::record(crate::lib::klog::Level::Info, buf.as_str());
    }
}

// ---------------------------------------------- escape sequences

/// The ANSI interpreter both user write paths share: they write the same
/// screens, so one state machine (its SGR attribute included) is right.
static mut PARSER: ansi::Parser = ansi::Parser::new();

/// Where save-cursor (CSI s / u, ESC 7 / 8) parks the position.
static mut SAVED: (usize, usize) = (0, 0);

/// The raw character stream to the serial line, untranslated -- escapes
/// included.  A real terminal applies its own colors; the kernel's screens
/// apply theirs through the interpreter (write_bytes below).
fn serial_tee(ch: char) {
    let mut buf = [0u8; 4];
    for &b in ch.encode_utf8(&mut buf).as_bytes() {
        if b == b'\n' {
            serial::write_byte(b'\r');
        }
        serial::write_byte(b);
    }
}

/// One character on the screens only: what both write paths print a
/// ground character through (the serial copy is the caller's business).
fn screen_char(ch: char) {
    // Keep IRQ-context prints from interleaving, like _print does; the
    // flush below needs the same single-flight discipline.
    let _guard = crate::arch::irq::IrqGuard::new();
    let _cross = PRINT_LOCK.lock();
    // SAFETY: single CPU; the guard serializes output paths.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    if let Some(v) = c.vga.as_mut() {
        v.put_char(ch);
    }
    if let Some(f) = c.fb.as_mut() {
        f.put_char(ch);
        f.flush();
    }
}

/// Carry out one finished escape action on every active screen.
fn apply(a: Action) {
    let _guard = crate::arch::irq::IrqGuard::new();
    let _cross = PRINT_LOCK.lock();
    // SAFETY: single CPU; the guard serializes output paths.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    match a {
        Action::Sgr(s) => {
            if let Some(v) = c.vga.as_mut() {
                v.set_attr(ansi::vga_attr(s));
            }
            if let Some(f) = c.fb.as_mut() {
                f.set_sgr_full(s);
                f.flush();
            }
        }
        Action::Cup(row, col) => {
            if let Some(v) = c.vga.as_mut() {
                v.cursor_to(row, col);
            }
            if let Some(f) = c.fb.as_mut() {
                f.cursor_to(row, col);
                f.flush();
            }
        }
        Action::Move(drow, dcol) => {
            if let Some(v) = c.vga.as_mut() {
                v.move_rel(drow, dcol);
            }
            if let Some(f) = c.fb.as_mut() {
                f.move_rel(drow, dcol);
                f.flush();
            }
        }
        Action::Col(col) => {
            if let Some(v) = c.vga.as_mut() {
                v.col_set(col);
            }
            if let Some(f) = c.fb.as_mut() {
                f.col_set(col);
                f.flush();
            }
        }
        Action::Row(row) => {
            if let Some(v) = c.vga.as_mut() {
                v.row_set(row);
            }
            if let Some(f) = c.fb.as_mut() {
                f.row_set(row);
                f.flush();
            }
        }
        Action::EraseLine(mode) => {
            if let Some(v) = c.vga.as_mut() {
                v.erase_line(mode);
            }
            if let Some(f) = c.fb.as_mut() {
                f.erase_line(mode);
                f.flush();
            }
        }
        Action::EraseDisplay(mode) => {
            if let Some(v) = c.vga.as_mut() {
                v.erase_display(mode);
            }
            if let Some(f) = c.fb.as_mut() {
                f.erase_display(mode);
                f.flush();
            }
        }
        Action::SaveCursor => {
            let pos = if let Some(v) = c.vga.as_ref() {
                v.cursor_pos()
            } else if let Some(f) = c.fb.as_ref() {
                f.cursor_pos()
            } else {
                (0, 0)
            };
            // SAFETY: single CPU; the lock serializes the writers.
            unsafe { *addr_of_mut!(SAVED) = pos };
        }
        Action::RestoreCursor => {
            // SAFETY: single CPU; plain read.
            let (row, col) = unsafe { *addr_of_mut!(SAVED) };
            if let Some(v) = c.vga.as_mut() {
                v.cursor_to(row, col);
            }
            if let Some(f) = c.fb.as_mut() {
                f.cursor_to(row, col);
                f.flush();
            }
        }
        Action::HideCursor => {
            if let Some(v) = c.vga.as_mut() {
                v.hide_cursor();
            }
            if let Some(f) = c.fb.as_mut() {
                f.hide_cursor();
                f.flush();
            }
        }
        Action::ShowCursor => {
            if let Some(v) = c.vga.as_mut() {
                v.show_cursor();
            }
            if let Some(f) = c.fb.as_mut() {
                f.show_cursor();
                f.flush();
            }
        }
        Action::Index => {
            if let Some(v) = c.vga.as_mut() {
                v.index();
            }
            if let Some(f) = c.fb.as_mut() {
                f.index();
                f.flush();
            }
        }
        Action::ReverseIndex => {
            if let Some(v) = c.vga.as_mut() {
                v.reverse_index();
            }
            if let Some(f) = c.fb.as_mut() {
                f.reverse_index();
                f.flush();
            }
        }
        Action::Nel => {
            if let Some(v) = c.vga.as_mut() {
                v.col_set(0);
                v.index();
            }
            if let Some(f) = c.fb.as_mut() {
                f.col_set(0);
                f.index();
                f.flush();
            }
        }
        Action::ScrollUp(n) => {
            if let Some(v) = c.vga.as_mut() {
                for _ in 0..n {
                    v.index();
                }
            }
            if let Some(f) = c.fb.as_mut() {
                for _ in 0..n {
                    f.index();
                }
                f.flush();
            }
        }
        Action::Stbm(m) => {
            // The screens clamp the 1-based VT spelling into their own
            // grid (a missing bottom is "as many rows as there are");
            // a degenerate region is ignored there, like xterm's.
            let (top, bot) = m.unwrap_or((0, usize::MAX));
            if let Some(v) = c.vga.as_mut() {
                v.set_margins(top, bot);
            }
            if let Some(f) = c.fb.as_mut() {
                f.set_margins(top, bot);
                f.flush();
            }
        }
        Action::Reset => {
            // RIS: margins back to the full screen with the rest.
            if let Some(v) = c.vga.as_mut() {
                v.reset_margins();
                v.set_attr(ansi::vga_attr(ansi::SGR_RESET));
                v.erase_display(2);
                v.cursor_to(0, 0);
            }
            if let Some(f) = c.fb.as_mut() {
                f.reset_margins();
                f.set_sgr(7, 0, false);
                f.erase_display(2);
                f.cursor_to(0, 0);
                f.flush();
            }
        }
    }
}

/// Run one character through the interpreter, then carry out or print
/// what it says.  The screen half of both user write paths.
fn feed_screen(ch: char) {
    // SAFETY: single CPU; output paths are serialized by the callers.
    let out = unsafe { (&mut *addr_of_mut!(PARSER)).feed(ch) };
    match out {
        Out::Print(c) => screen_char(c),
        Out::Swallow => {}
        Out::Act(a) => apply(a),
    }
}

/// Print raw bytes on the console (phase 2.6): every write to the console
/// device -- fd 1 / fd 2 of a process, `/dev/console`, -- funnels here.
/// The serial line sees the stream raw (escapes included, so a real
/// terminal keeps its colors); the screens run the ANSI interpreter --
/// ground characters print, sequences become cursor and attribute
/// operations, and stray control characters print as '?', so a user
/// program cannot garble the screens with half-formed sequences.
/// Incomplete multi-byte sequences are decoded across the chunk
/// boundaries the callers copy with.
pub fn write_bytes(b: &[u8]) {
    static mut CARRY: Carry = Carry::new();
    // SAFETY: single CPU; output paths are serialized by the callers.
    decode(unsafe { &mut *addr_of_mut!(CARRY) }, b, |ch| {
        serial_tee(ch);
        feed_screen(ch);
    });
}

/// The start of a UTF-8 character whose end the next write will bring.
struct Carry {
    buf: [u8; 4],
    len: usize,
}

impl Carry {
    const fn new() -> Carry {
        Carry { buf: [0; 4], len: 0 }
    }
}

/// Feed the characters of `b` to `put`; an invalid sequence prints '?'.  A
/// character cut by the end of `b` (a full-screen program flushes its buffer
/// anywhere) waits in `carry`.
fn decode(carry: &mut Carry, mut b: &[u8], mut put: impl FnMut(char)) {
    while carry.len > 0 && !b.is_empty() {
        carry.buf[carry.len] = b[0];
        match core::str::from_utf8(&carry.buf[..carry.len + 1]) {
            Ok(s) => {
                s.chars().for_each(&mut put);
                carry.len = 0;
                b = &b[1..];
            }
            // Four bytes are always a character or an error, never "more".
            Err(e) if e.error_len().is_none() => {
                carry.len += 1;
                b = &b[1..];
            }
            Err(_) => {
                screen_char('?');
                carry.len = 0; // b[0] starts afresh below
            }
        }
    }
    while !b.is_empty() {
        let (valid, skip, bad) = match core::str::from_utf8(b) {
            Ok(s) => (s, b.len(), false),
            Err(e) => {
                let v = e.valid_up_to();
                // SAFETY: from_utf8 vouches for the prefix.
                let s = unsafe { core::str::from_utf8_unchecked(&b[..v]) };
                match e.error_len() {
                    Some(n) => (s, v + n, true),
                    None => {
                        let tail = &b[v..]; // at most three bytes
                        carry.buf[..tail.len()].copy_from_slice(tail);
                        carry.len = tail.len();
                        (s, b.len(), false)
                    }
                }
            }
        };
        valid.chars().for_each(&mut put);
        if bad {
            screen_char('?');
        }
        b = &b[skip..];
    }
}

/// The console session's own output (phase 3.3.5): the text screen and
/// only it -- the interpreted write_bytes path minus its serial tee, which
/// is what keeps a console session's prompt off ttyS0 (the serial session
/// is busy answering the same keystrokes there itself).  Same rules as
/// write_bytes otherwise: escapes become operations, stray controls '?'.
pub fn write_local(b: &[u8]) {
    static mut CARRY: Carry = Carry::new();
    // SAFETY: single CPU; output paths are serialized by the callers.
    decode(unsafe { &mut *addr_of_mut!(CARRY) }, b, feed_screen);
}

impl Default for LogBuf {
    fn default() -> Self {
        LogBuf { buf: [0; 1024], len: 0 }
    }
}

/// Fixed-capacity formatting target for the console tee (1 KiB, no alloc).
struct LogBuf {
    buf: [u8; 1024],
    len: usize,
}

impl LogBuf {
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl fmt::Write for LogBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let take = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

/// Cells `c` occupies on screen (0, 1 or 2).  VGA text mode always uses 1.
pub fn char_width(c: char) -> usize {
    // SAFETY: read-only access to the console configuration.
    let con = unsafe { &*addr_of_mut!(CONSOLE) };
    if con.fb.is_some() {
        crate::console::unifont::width(c)
    } else if (c as u32) < 0x20 || c == '\u{7F}' || crate::console::unifont::width(c) == 0 {
        0
    } else {
        1
    }
}

/// The text grid of the active console, (columns, rows) -- the framebuffer's
/// own geometry (phase 3.3: TIOCGWINSZ answers it), 80x25 in VGA text mode.
pub fn text_dims() -> (usize, usize) {
    // SAFETY: read-only access to the console configuration.
    let con = unsafe { &*addr_of_mut!(CONSOLE) };
    if let Some(f) = con.fb.as_ref() {
        f.text_dims()
    } else {
        (80, 25)
    }
}

/// Clear every active console.
pub fn clear() {
    // SAFETY: single CPU, called from the boot console context.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    if let Some(v) = c.vga.as_mut() {
        v.clear();
    }
    if let Some(f) = c.fb.as_mut() {
        f.clear();
        f.flush();
    }
}

/// Put the text cursor back at the top-left corner without erasing the
/// screen (redraw a fixed-size text screen in place, without flicker).
pub fn home() {
    let _guard = crate::arch::irq::IrqGuard::new();
    // SAFETY: single CPU, guarded against IRQ-context prints.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    if let Some(v) = c.vga.as_mut() {
        v.home();
    }
    if let Some(f) = c.fb.as_mut() {
        f.home();
    }
}

/// The framebuffer console double-buffers (DRM needs that: it borrows the
/// screen without losing what the console drew).
pub fn is_buffered() -> bool {
    // SAFETY: read-only access to the console configuration.
    let con = unsafe { &*addr_of_mut!(CONSOLE) };
    con.fb.as_ref().map_or(false, |f| f.is_buffered())
}

/// Redraw the text console in full -- the screen comes back from DRM.
pub fn repaint() {
    let _guard = crate::arch::irq::IrqGuard::new();
    // SAFETY: single CPU, guarded against IRQ-context prints.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    if let Some(f) = c.fb.as_mut() {
        f.repaint();
    }
}

/// Switch the framebuffer console to a RAM back buffer.  Needs the PMM and
/// the live page tables, so call it right after `vmm::init`.  Returns true
/// when the back buffer is active (false: no framebuffer, or no memory --
/// drawing then keeps going straight to the screen).
pub fn enable_backbuffer() -> bool {
    let _guard = crate::arch::irq::IrqGuard::new();
    // SAFETY: single CPU, guarded against IRQ-context prints.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    match c.fb.as_mut() {
        Some(f) => f.enable_backbuffer(),
        None => false,
    }
}

/// Run `f` on the framebuffer surface and present what it drew.  Returns
/// `None` when there is no framebuffer (BIOS / VGA text boot).
///
/// Interrupts stay masked while `f` runs (one frame: well under one 10 ms
/// timer tick), and `f` must not print: the console is borrowed.
pub fn with_surface<R>(f: impl FnOnce(&mut crate::console::gfx::Surface) -> R) -> Option<R> {
    let _guard = crate::arch::irq::IrqGuard::new();
    // SAFETY: single CPU with IRQs masked, so no print can interleave.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    let fbc = c.fb.as_mut()?;
    let r = f(fbc.surface());
    fbc.flush();
    Some(r)
}

/// Show the boot splash (`splash` kernel option) and keep the text console
/// off the screen until `splash_end`.  Needs a framebuffer: returns false
/// (and changes nothing) on a VGA text boot.
pub fn splash_begin() -> bool {
    let _guard = crate::arch::irq::IrqGuard::new();
    // SAFETY: single CPU with IRQs masked, so no print can interleave.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    let Some(f) = c.fb.as_mut() else { return false };
    f.hide_cursor();
    let s = f.surface();
    // Background first, then the logo fades in (ease-out).  No timer exists
    // yet at this point: the pace is the cost of the software rendering.
    let bg = s.rgb(
        crate::console::splash::BG.0,
        crate::console::splash::BG.1,
        crate::console::splash::BG.2,
    );
    s.clear(bg);
    s.present();
    const STEPS: u32 = 12;
    for i in 1..=STEPS {
        let t = 256 * i / STEPS;
        let a = 256 - (256 - t) * (256 - t) / 256;
        crate::console::splash::draw_alpha(s, a);
        s.present();
    }
    SPLASH_PCT.store(0, Ordering::Relaxed);
    crate::console::splash::tick(s, 0, 0);
    s.present();
    SPLASH.store(true, Ordering::Relaxed);
    true
}

/// Move the splash's loading bar to `pct` percent (0..=100).  No-op when no
/// splash is showing.
pub fn splash_progress(pct: u32) {
    if !SPLASH.load(Ordering::Relaxed) {
        return;
    }
    let _guard = crate::arch::irq::IrqGuard::new();
    // SAFETY: single CPU with IRQs masked, so no print can interleave.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    SPLASH_PCT.store(pct, Ordering::Relaxed);
    if let Some(f) = c.fb.as_mut() {
        let frame = (crate::hw::tick::ticks() / 3) as u32;
        crate::console::splash::tick(f.surface(), pct, frame);
        f.surface().present();
    }
}

/// Animate the splash's loading bar (soft highlight sweeping over it).  Called
/// from the timer tick (~33 images/s), so the screen keeps moving during the
/// long boot stages (USB wait, disk probing).  No-op when no splash is
/// showing, and only the boot CPU draws.
pub fn splash_tick() {
    if !SPLASH.load(Ordering::Relaxed) {
        return;
    }
    let t = crate::hw::tick::ticks();
    if t % 3 != 0 || crate::arch::smp::current_cpu() != 0 {
        return;
    }
    // SAFETY: timer IRQ on the boot CPU with IRQs masked.  Every other console
    // entry point runs under an IrqGuard on this CPU, so the tick never
    // interrupts one; `splash_end` clears SPLASH first, so a tick landing in
    // the middle of it returns above.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    if let Some(f) = c.fb.as_mut() {
        crate::console::splash::tick(f.surface(), SPLASH_PCT.load(Ordering::Relaxed), (t / 3) as u32);
        f.surface().present();
    }
}

/// Take the splash off and give the screen back to the text console (blank,
/// cursor home).  Does nothing when no splash is showing.  Takes no lock, so
/// the panic handler can call it.
pub fn splash_end() {
    if !SPLASH.swap(false, Ordering::Relaxed) {
        return;
    }
    // SAFETY: called with IRQs masked or from a path that never resumes.
    let c = unsafe { &mut *addr_of_mut!(CONSOLE) };
    if let Some(f) = c.fb.as_mut() {
        f.show_cursor();
        f.clear();
        f.flush();
    }
}