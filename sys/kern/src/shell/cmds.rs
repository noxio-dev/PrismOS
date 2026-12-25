// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Shell command table and dispatch, plus the generic and hardware commands
// (help, cpu, regs, in/out, crash, kbd, acpi, lspci, ahci, reboot, ...).
// Memory, file system and user-space commands live in shmem.rs, shfs.rs and
// shuser.rs.

use super::{bad_number, hexdump, parse_u64, shfs, shmem, shuser, yn, Args, Size};

// ------------------------------------------------------------------ shell

/// One entry of the command table.
pub(crate) struct Cmd {
    /// Name typed by the user.
    pub(crate) name: &'static str,
    /// Argument synopsis, shown by `help` and on usage errors.
    pub(crate) usage: &'static str,
    /// One-line description.
    pub(crate) desc: &'static str,
    pub(crate) run: fn(&mut Args),
}

/// Every command: the portable table, then the architecture's own (CPU,
/// registers, port I/O, firmware tables... see arch/<arch>/shell.rs).
fn all_commands() -> impl Iterator<Item = &'static Cmd> {
    COMMANDS.iter().chain(crate::arch::shell::COMMANDS.iter())
}

const COMMANDS: &[Cmd] = &[
    Cmd { name: "help", usage: "", desc: "show this help", run: cmd_help },
    Cmd { name: "version", usage: "", desc: "kernel version", run: cmd_version },
    Cmd { name: "echo", usage: "<text>", desc: "print text", run: cmd_echo },
    Cmd { name: "lsmem", usage: "", desc: "show the memory map from the loader", run: shmem::cmd_lsmem },
    Cmd { name: "peek", usage: "<addr> [w]", desc: "read memory (w = 8|16|32|64 bits)", run: shmem::cmd_peek },
    Cmd { name: "poke", usage: "<addr> <val> [w]", desc: "write memory (w = 8|16|32|64 bits)", run: shmem::cmd_poke },
    Cmd { name: "dump", usage: "<addr> [len]", desc: "hexdump memory (default 64 bytes)", run: shmem::cmd_dump },
    Cmd { name: "layout", usage: "[us|fr]", desc: "show or switch the keyboard layout", run: cmd_layout },
    Cmd { name: "uptime", usage: "", desc: "time since boot (PIT ticks)", run: cmd_uptime },
    Cmd { name: "date", usage: "", desc: "RTC date and time", run: cmd_date },
    Cmd { name: "meminfo", usage: "", desc: "PMM / heap statistics", run: shmem::cmd_meminfo },
    Cmd { name: "lspci", usage: "[-v]", desc: "list PCI devices (-v: BARs)", run: cmd_lspci },
    Cmd { name: "ifconfig", usage: "", desc: "network interface: address, MAC, frame counters", run: cmd_ifconfig },
    Cmd { name: "ping", usage: "<a.b.c.d> [count]", desc: "ICMP echo (virtio-net)", run: cmd_ping },
    Cmd { name: "disks", usage: "", desc: "every disk: SATA, NVMe, USB", run: cmd_disks },
    Cmd { name: "usb", usage: "[rescan]", desc: "USB (xHCI) devices; rescan the root ports", run: cmd_usb },
    Cmd { name: "ahci", usage: "[read <disk> <lba> [n]]", desc: "AHCI controller / disks; read sectors", run: cmd_ahci },
    Cmd { name: "heaptest", usage: "[n]", desc: "stress the heap with n objects (default 100000)", run: shmem::cmd_heaptest },
    Cmd { name: "mount", usage: "[-r] [-l] [<disk>[:<part>] <path>]", desc: "list / mount ext2/3/4 volumes (-l: volumes found)", run: shfs::cmd_mount },
    Cmd { name: "umount", usage: "<path>", desc: "flush and unmount a file system", run: shfs::cmd_umount },
    Cmd { name: "df", usage: "", desc: "file system usage", run: shfs::cmd_df },
    Cmd { name: "sync", usage: "", desc: "write pending changes to disk", run: shfs::cmd_sync },
    Cmd { name: "pwd", usage: "", desc: "print the current directory", run: shfs::cmd_pwd },
    Cmd { name: "cd", usage: "[dir]", desc: "change the current directory", run: shfs::cmd_cd },
    Cmd { name: "ls", usage: "[-la] [path...]", desc: "list a directory", run: shfs::cmd_ls },
    Cmd { name: "stat", usage: "<path>", desc: "inode details", run: shfs::cmd_stat },
    Cmd { name: "cat", usage: "<path...>", desc: "print files", run: shfs::cmd_cat },
    Cmd { name: "hd", usage: "<path> [off] [len]", desc: "hexdump a file (len <= 4096)", run: shfs::cmd_hd },
    Cmd { name: "write", usage: "<path> <text>", desc: "create/replace a file with text + newline (\\n \\t escapes)", run: shfs::cmd_write },
    Cmd { name: "append", usage: "<path> <text>", desc: "append text + newline to a file", run: shfs::cmd_append },
    Cmd { name: "mkdir", usage: "[-p] <dir...>", desc: "create directories", run: shfs::cmd_mkdir },
    Cmd { name: "rmdir", usage: "<dir...>", desc: "remove empty directories", run: shfs::cmd_rmdir },
    Cmd { name: "rm", usage: "[-r] <path...>", desc: "remove files (-r: whole trees)", run: shfs::cmd_rm },
    Cmd { name: "mv", usage: "<src> <dst>", desc: "move / rename", run: shfs::cmd_mv },
    Cmd { name: "cp", usage: "<src> <dst>", desc: "copy a file", run: shfs::cmd_cp },
    Cmd { name: "ln", usage: "[-s] <target> <name>", desc: "hard or symbolic link", run: shfs::cmd_ln },
    Cmd { name: "touch", usage: "<path...>", desc: "create empty files", run: shfs::cmd_touch },
    Cmd { name: "truncate", usage: "<path> <size>", desc: "resize a file", run: shfs::cmd_truncate },
    Cmd { name: "chmod", usage: "<octal> <path>", desc: "change permission bits", run: shfs::cmd_chmod },
    Cmd { name: "clear", usage: "", desc: "clear the screen", run: cmd_clear },
    Cmd { name: "reboot", usage: "", desc: "restart the machine", run: cmd_reboot },
    Cmd { name: "halt", usage: "", desc: "stop the machine", run: cmd_halt },
    Cmd { name: "unicode", usage: "", desc: "print a Unicode test page", run: cmd_unicode },
    Cmd { name: "snake", usage: "", desc: "play Snake (pixels on a framebuffer, text on VGA)", run: cmd_snake },
    Cmd { name: "cube", usage: "", desc: "spinning 3D cube (needs a framebuffer)", run: cmd_cube },
    Cmd { name: "user", usage: "[<program>...]", desc: "run ring 3 test programs as processes (none: list)", run: shuser::cmd_user },
    Cmd { name: "usertest", usage: "", desc: "run every ring 3 test and check the outcomes", run: shuser::cmd_usertest },
    Cmd { name: "exec", usage: "[-p prio] <program> [args...] [-- ...]", desc: "run ELF programs from the file system (bare name: /bin)", run: shuser::cmd_exec },
    Cmd { name: "ps", usage: "", desc: "list the process table", run: shuser::cmd_ps },
    Cmd { name: "kill", usage: "<pid>", desc: "terminate a process", run: shuser::cmd_kill },
    Cmd { name: "dmesg", usage: "[-l level]", desc: "kernel log ring (debug/info/warn/error)", run: cmd_dmesg },
    Cmd { name: "ktest", usage: "", desc: "run the in-kernel unit tests (phase 1.5)", run: cmd_ktest },
    Cmd { name: "sym", usage: "<addr>", desc: "resolve a kernel address through kallsyms", run: cmd_sym },
    Cmd { name: "fallocate", usage: "[-k] <path> <off> <len>", desc: "preallocate blocks (unwritten extents); -k keeps the size", run: shfs::cmd_fallocate },
];

pub(super) fn dispatch(name: &str, args: &mut Args) {
    // Exact match first, then a unique prefix ("l" -> lsmem).
    let mut prefix: Option<&Cmd> = None;
    let mut hits = 0;
    for c in all_commands() {
        if c.name == name {
            (c.run)(args);
            return;
        }
        if c.name.starts_with(name) {
            prefix = Some(c);
            hits += 1;
        }
    }
    if hits == 1 {
        if let Some(c) = prefix {
            (c.run)(args);
        }
        return;
    }
    if hits > 1 {
        crate::kprintln!("{}: ambiguous command, matches:", name);
        for c in all_commands() {
            if c.name.starts_with(name) {
                crate::kprintln!("  {}", c.name);
            }
        }
        return;
    }
    crate::kprintln!("{}: command not found", name);
    if let Some(s) = suggest(name) {
        crate::kprintln!("did you mean '{}'?", s);
    }
}

// --------------------------------------------------------------- commands

/// Print the usage line of a command, straight from the table.
pub(crate) fn usage(name: &str) {
    if let Some(c) = all_commands().find(|c| c.name == name) {
        if c.usage.is_empty() {
            crate::kprintln!("usage: {}", name);
        } else {
            crate::kprintln!("usage: {} {}", name, c.usage);
        }
    }
}

fn cmd_help(_args: &mut Args) {
    crate::kprintln!("commands:");
    // Width of the "name usage" column so descriptions line up.
    let mut width = 0;
    for c in all_commands() {
        let l = c.name.len() + if c.usage.is_empty() { 0 } else { 1 + c.usage.len() };
        width = width.max(l);
    }
    let target = width + 4; // 2 spaces indent + label + 2 spaces gutter
    for c in all_commands() {
        crate::kprint!("  {}", c.name);
        let mut col = 2 + c.name.len();
        if !c.usage.is_empty() {
            crate::kprint!(" {}", c.usage);
            col += 1 + c.usage.len();
        }
        while col < target {
            crate::kprint!(" ");
            col += 1;
        }
        crate::kprintln!("{}", c.desc);
    }
    crate::kprintln!("unambiguous prefixes work ('l' -> lsmem); numbers: decimal or 0x-hex");
    crate::kprintln!("peek/poke/dump/in/out/crash hit raw hardware; bad values can reset the box");
}

fn cmd_version(_args: &mut Args) {
    #[cfg(target_arch = "x86_64")]
    const ARCH: &str = "x86_64";
    #[cfg(target_arch = "aarch64")]
    const ARCH: &str = "aarch64";
    crate::kprintln!("PrismOS kernel {} (build {}) (Rust, {})",
                 env!("CARGO_PKG_VERSION"), env!("BUILD_DATE"), ARCH);
}

fn cmd_echo(args: &mut Args) {
    crate::kprintln!("{}", args.rest());
}

fn cmd_layout(args: &mut Args) {
    match args.next() {
        None => {
            crate::kprintln!("layout: {} (layouts: us, fr)", crate::hw::kbd::layout_name());
            crate::kprintln!("  fr: AltGr+8 = backslash, AltGr+9 = ^, AltGr+0 = @");
            crate::kprintln!("  us: the key next to ] prints the backslash");
        }
        Some(l) => {
            if crate::hw::kbd::set_layout(l) {
                crate::kprintln!("layout: switched to {}", l);
            } else {
                crate::kprintln!("layout: unknown layout '{}' (use us or fr)", l);
            }
        }
    }
}

fn cmd_uptime(_args: &mut Args) {
    let ms = crate::hw::tick::uptime_ms();
    crate::kprintln!("uptime   : {}.{:03} s ({} ticks at {} Hz)",
        ms / 1000, ms % 1000, crate::hw::tick::ticks(), crate::hw::tick::HZ);
}

fn cmd_date(_args: &mut Args) {
    match crate::arch::rtc::read() {
        Some(dt) => crate::kprintln!(
            "rtc      : {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            dt.year, dt.month, dt.day, dt.hour, dt.min, dt.sec
        ),
        None => crate::kprintln!("rtc      : not available"),
    }
}

fn cmd_lspci(args: &mut Args) {
    let verbose = args.next() == Some("-v");
    for d in crate::hw::pci::devices() {
        crate::kprintln!("{:02x}:{:02x}.{} {:04x}:{:04x}  {} [{:02x}{:02x}] ({}) irq {}",
            d.bus, d.dev, d.func, d.vendor, d.device,
            crate::hw::pci::class_name(d.class, d.subclass), d.class, d.subclass,
            crate::hw::pci::vendor_name(d.vendor), d.irq_line);
        if verbose {
            crate::kprintln!("         progif {:#04x} rev {:#04x} cmd {:#06x}", d.progif, d.revision, d.read_command());
            for i in 0..6 {
                if let Some(b) = d.bar(i) {
                    crate::kprintln!("         bar{} {} {:#x} size {:#x}{}", i, if b.io { "io " } else { "mem" },
                        b.addr, b.size, if b.is64 { " (64-bit)" } else { "" });
                }
            }
        }
    }
}

fn cmd_ifconfig(_args: &mut Args) {
    let Some((mac, ip, mask, gw)) = crate::net::config() else {
        return crate::kprintln!("net      : no interface");
    };
    crate::kprintln!("net0     : mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    crate::kprintln!("           inet {}.{}.{}.{} netmask {}.{}.{}.{} gateway {}.{}.{}.{}",
        ip[0], ip[1], ip[2], ip[3], mask[0], mask[1], mask[2], mask[3], gw[0], gw[1], gw[2], gw[3]);
    for (ip, plen, tentative, _) in crate::net::addrs6() {
        crate::kprintln!("           inet6 {}/{}{}", crate::net::fmt6(&ip), plen, if tentative { " tentative" } else { "" });
    }
    if let Some((tx, rx, drop)) = crate::hw::virtio_net::stats() {
        crate::kprintln!("           tx {} rx {} dropped {}", tx, rx, drop);
    }
}

fn cmd_ping(args: &mut Args) {
    use crate::net::PingError;
    let Some(dst) = args.next().and_then(crate::net::parse_ip) else {
        return crate::kprintln!("usage: ping <a.b.c.d> [count]");
    };
    let count = args.next().and_then(parse_u64).unwrap_or(4).clamp(1, 100) as u16;
    crate::kprintln!("PING {}.{}.{}.{}: 32 data bytes", dst[0], dst[1], dst[2], dst[3]);
    let (mut ok, mut sum) = (0u32, 0u64);
    for seq in 1..=count {
        match crate::net::ping(dst, 0x5052, seq, &[0x61; 32], 1000) {
            Ok(Some(us)) => {
                ok += 1;
                sum += us;
                crate::kprintln!("40 bytes from {}.{}.{}.{}: seq={} time={}.{:03} ms",
                    dst[0], dst[1], dst[2], dst[3], seq, us / 1000, us % 1000);
            }
            Ok(None) => crate::kprintln!("request timeout for seq={}", seq),
            Err(PingError::NoInterface) => return crate::kprintln!("ping: no network interface"),
            Err(PingError::Unreachable) => crate::kprintln!("seq={}: host unreachable (no ARP answer)", seq),
            Err(e) => return crate::kprintln!("ping: {:?}", e),
        }
        if seq < count {
            crate::hw::hal::delay_ms(1000);
        }
    }
    crate::kprintln!("{} sent, {} received, {}% loss{}", count, ok, 100 - ok * 100 / count as u32,
        if ok > 0 { alloc::format!(", avg {} us", sum / ok as u64) } else { alloc::string::String::new() });
}

fn cmd_disks(_args: &mut Args) {
    use crate::hw::blk::BlockDev;
    use crate::hw::disk;
    if disk::count() == 0 {
        return crate::kprintln!("disks    : none");
    }
    for i in 0..disk::count() {
        if let Some(d) = disk::get(i) {
            crate::kprintln!("disk {}   : {:4} {} sectors ({}), block {}, \"{}\" serial {}",
                i, d.bus().name(), d.sectors(), Size(d.sectors() * 512), d.block_size(), d.model(), d.serial());
        }
    }
}

fn cmd_usb(args: &mut Args) {
    use crate::hw::{disk, usbhc, xhci};
    match args.next() {
        None => {
            let n = xhci::controllers();
            let legacy = usbhc::controller_info();
            if n == 0 && legacy.is_empty() {
                return crate::kprintln!("usb      : no USB controller");
            }
            if n > 0 {
                crate::kprintln!("usb      : {} xHCI controller(s)", n);
                for d in xhci::list() {
                    crate::kprintln!("  ctrl {} slot {} port {:2} {:6} {:04x}:{:04x} {}",
                        d.h.ctrl, d.h.slot, d.port, d.speed, d.vid, d.pid, d.class);
                }
            }
            for (c, kind, ports) in legacy {
                crate::kprintln!("usb      : ctrl {} {} ({} ports)", c, kind, ports);
            }
            for d in usbhc::list() {
                crate::kprintln!("  ctrl {} slot {} port {:2} {:6} {:04x}:{:04x} {}",
                    d.h.ctrl, d.h.slot, d.port, d.speed, d.vid, d.pid, d.class);
            }
            if xhci::port_event_pending() {
                crate::kprintln!("  (port change pending: `usb rescan`)");
            }
        }
        Some("rescan") => {
            let n = xhci::rescan() + usbhc::rescan();
            disk::rescan();
            crate::kprintln!("usb      : rescanned, {} new storage device(s), {} disk(s) in all", n, disk::count());
        }
        Some(_) => usage("usb"),
    }
}

fn cmd_ahci(args: &mut Args) {
    use crate::hw::blk::BlockDev;
    match args.next() {
        None => {
            let Some(c) = crate::hw::ahci::controller() else {
                crate::kprintln!("ahci     : no controller");
                return;
            };
            crate::kprintln!("ahci     : {:02x}:{:02x}.{}, AHCI {}.{}, {} port(s), {} slot(s), 64-bit DMA {}, msi {}, {} completion irq(s)",
                c.pci.0, c.pci.1, c.pci.2, c.version >> 16, (c.version >> 8) & 0xFF, c.ports, c.slots,
                yn(c.s64a), yn(c.msi), c.irqs);
            for i in 0..crate::hw::ahci::MAX_DISKS {
                if let Some(d) = crate::hw::ahci::disk(i) {
                    crate::kprintln!("disk {}   : port {}, {} sectors ({}), \"{}\" serial {}, ncq {}",
                        i, d.port(), d.sectors(), Size(d.sectors() * 512), d.model(), d.serial(), yn(d.ncq()));
                }
            }
        }
        Some("read") => {
            let (Some(di), Some(lba)) = (args.next(), args.next()) else { return usage("ahci") };
            let (Some(di), Some(lba)) = (parse_u64(di), parse_u64(lba)) else {
                return crate::kprintln!("ahci: bad number");
            };
            let count = args.next().and_then(parse_u64).unwrap_or(1).clamp(1, 8) as usize;
            let Some(d) = crate::hw::ahci::disk(di as usize) else {
                return crate::kprintln!("ahci: no disk {}", di);
            };
            let mut buf = [0u8; 8 * 512];
            let buf = &mut buf[..count * 512];
            match d.read(lba, buf) {
                Ok(()) => hexdump(buf, lba * 512),
                Err(e) => crate::kprintln!("ahci: read of sector {} failed: {:?}", lba, e),
            }
        }
        Some(_) => usage("ahci"),
    }
}

fn cmd_clear(_args: &mut Args) {
    crate::console::clear();
}

fn cmd_reboot(_args: &mut Args) {
    crate::fs::fsys::sync_all();
    reboot_now();
}

fn cmd_halt(_args: &mut Args) {
    crate::fs::fsys::sync_all();
    crate::halt();
}

fn cmd_unicode(_args: &mut Args) {
    crate::kprintln!("ASCII    : The quick brown fox \\ | / ~ ` ^ jumps over 0123456789");
    crate::kprintln!("Latin    : Ça va ? Très bien, merci — œuvre, naïve, Straße, ÿ, Ł, ß, €, £, ¥");
    crate::kprintln!("Greek    : Α Β Γ Δ α β γ δ ω   ελληνικά");
    crate::kprintln!("Cyrillic : Привет, мир!  Ж ж Щ щ");
    crate::kprintln!("Hebrew   : שלום   Arabic: مرحبا");
    crate::kprintln!("Devanagari: नमस्ते   Thai: สวัสดี");
    crate::kprintln!("CJK      : 你好，世界  こんにちは  안녕하세요");
    crate::kprintln!("Symbols  : ← ↑ → ↓ ∑ ∞ ≠ ≤ ≥ √ π ∂ ∫ ★ ☺ ♥ ♪ ✓ ✗");
    crate::kprintln!("Boxes    : ┌─┬─┐ │ ╔═╗ ░▒▓█ ▀▄ ┘");
    crate::kprintln!("Emoji    : 😀 🚀 🐧 🦀");
    crate::kprintln!("Combining: e\u{301} a\u{300} o\u{302} n\u{303}  (e + accent marks)");
}

fn cmd_snake(_args: &mut Args) {
    crate::lib::snake::run();
}

fn cmd_cube(_args: &mut Args) {
    crate::lib::cube::run();
}

// ---------------------------------------------------------------- reboot

fn reboot_now() -> ! {
    crate::kprintln!("rebooting...");
    crate::arch::power::restart()
}

// ---------------------------------------------------------------- helpers

/// Closest command name within edit distance 2, for typo hints.
fn suggest(cmd: &str) -> Option<&'static str> {
    let mut best = ("", usize::MAX);
    for c in all_commands() {
        let d = edit_distance(cmd, c.name);
        if d < best.1 {
            best = (c.name, d);
        }
    }
    (best.1 <= 2).then_some(best.0)
}

/// Levenshtein distance over bytes; anything longer than MAX is treated as
/// infinitely far, which keeps the DP rows in fixed stack arrays.
fn edit_distance(a: &str, b: &str) -> usize {
    const MAX: usize = 24;
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() > MAX || b.len() > MAX {
        return usize::MAX;
    }
    let mut prev = [0usize; MAX + 1];
    let mut cur = [0usize; MAX + 1];
    for (i, slot) in prev.iter_mut().enumerate() {
        *slot = i;
    }
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        core::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

// ----------------------------------------------------- phase 1.5 commands

/// `dmesg [-l level]`: dump the kernel log ring.
fn cmd_dmesg(args: &mut Args) {
    use crate::lib::klog::{self, Level};
    let mut level = Level::Debug;
    while let Some(tok) = args.next() {
        if tok == "-l" {
            match args.next().and_then(|l| Level::parse(l)) {
                Some(l) => level = l,
                None => return usage("dmesg"),
            }
        } else {
            return usage("dmesg");
        }
    }
    let (used, retired) = klog::usage();
    let recs = klog::read(level);
    for r in &recs {
        let whole = r.ts_ms / 1000;
        let tenth = (r.ts_ms % 1000) / 100;
        crate::kprintln!("[{:>5}.{}] {:<5} {}", whole, tenth, r.level.as_str(), r.text);
    }
    crate::kprintln!("-- {} record(s), {} bytes live, {} retired by wrapping --",
        recs.len(), used, retired);
}

/// `ktest`: run the in-kernel unit test table.
fn cmd_ktest(_args: &mut Args) {
    crate::kprintln!("running {} in-kernel tests", crate::lib::ktest::TESTS.len() + crate::arch::ktest::TESTS.len());
    let (pass, fail) = crate::lib::ktest::run_all();
    if fail == 0 {
        crate::kprintln!("ktest: all {} passed", pass);
    } else {
        crate::kprintln!("ktest: {} passed, {} FAILED", pass, fail);
    }
}

/// `sym <addr>`: resolve a kernel address.
fn cmd_sym(args: &mut Args) {
    let Some(tok) = args.next() else { return usage("sym") };
    let Some(addr) = super::parse_u64(tok) else { return bad_number("sym", tok) };
    match crate::lib::kallsyms::lookup(addr) {
        Some((name, 0)) => crate::kprintln!("{:#018x} {}", addr, name),
        Some((name, off)) => crate::kprintln!("{:#018x} {}+{:#x}", addr, name, off),
        None => crate::kprintln!("{:#018x} ? (no symbol covers this address)", addr),
    }
}

