// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// PrismOS kernel.
//
// Entered by the PrismOS loader in 64-bit long mode with the boot info
// pointer in rdi (see boot.rs and include/prism/boot.h): interrupts off,
// CS=0x08 / DS=0x10, first 4 GiB identity mapped, kernel at KERNBASE.
//
// Bring-up order:
//   console -> GDT/TSS -> IDT -> PIC (masked) -> PIT -> serial IRQ
//   -> PMM -> VMM (own tables, CR3 switch) -> heap -> ring 3 MSRs
//   (syscall/sysret, per-CPU GS, SMEP/SMAP/UMIP) -> process table
//   -> ACPI -> APIC/IOAPIC (8259 off, LAPIC timer takes over from the PIT)
//   -> keyboard (i8042) -> sti -> PCI/AHCI -> VFS (ext4 on the first
//   volume found) -> shell
//
// The boot log is rc(8)-flavoured ("Starting init: ...", "Mounting local
// filesystems:.", FreeBSD-style "WARNING:" lines for the failures) and
// doubles as a bring-up check, but it is only shown when the loader's
// command line contains `-v` (verbose).  Errors and warnings are always
// printed.

#![no_std]
#![no_main]
// `lib/` is the kernel utility module, not a library crate target.
#![allow(special_module_name)]

extern crate alloc;

mod arch;
mod boot;
mod console;
mod drm;
mod fs;
mod hw;
mod input;
mod lib;
mod linux;
mod mem;
mod net;
mod random;
mod shell;
mod user;

#[cfg(target_arch = "x86_64")]
use arch::{cpu, gdt, idt, intr, vm};
#[cfg(target_arch = "x86_64")]
use arch::{acpi, apic, clock, hpet, pic, pit, serial, smp};
#[cfg(target_arch = "x86_64")]
use boot::BootInfo;
use fs::fsys;
#[cfg(target_arch = "x86_64")]
use lib::bootprof;
#[cfg(target_arch = "x86_64")]
use hw::{ahci, blk, disk, kbd, nvme, pci, xhci};
use mem::{heap, pmm, vmm};
use user::process;
use user::tty;

#[cfg(target_arch = "x86_64")]
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};

use alloc::string::String;
use alloc::vec::Vec;

/// Set from the loader's command line (`-v`): boot info lines are printed
/// only when true.
static VERBOSE: AtomicBool = AtomicBool::new(false);

/// `kprintln!` for informational boot lines: silent unless `-v` was given.
/// Failures and warnings keep using `kprintln!` so they always show.
macro_rules! vprintln {
    () => {
        if VERBOSE.load(Ordering::Relaxed) {
            kprintln!();
        }
    };
    ($($arg:tt)*) => {
        if VERBOSE.load(Ordering::Relaxed) {
            kprintln!($($arg)*);
        }
    };
}

#[no_mangle]
#[link_section = ".text._start"]
#[cfg(target_arch = "x86_64")]
pub extern "C" fn _start(boot_info: *const BootInfo) -> ! {
    // The loader enters with interrupts masked; make it explicit.
    arch::irq::disable();
    bootprof::start();

    // SAFETY: the pointer comes straight from the loader.
    let bi = unsafe { BootInfo::from_ptr(boot_info) };
    console::init(bi);
    bootprof::mark("console");
    // Kernel log ring (dmesg): timestamps come from the tick once the PIT
    // is up; before that they read as 0.
    crate::lib::klog::init(hw::tick::uptime_ms);

    // `-v` anywhere in the loader's command line turns the boot log on.
    let verbose = bi.map_or(false, |b| b.cmdline().split_whitespace().any(|o| o == "-v"));
    VERBOSE.store(verbose, Ordering::Relaxed);

    // `splash` shows the logo instead of the boot text (`-v` wins: someone
    // asking for the log wants to read it).  The serial line is unaffected.
    if !verbose && bi.map_or(false, |b| b.cmdline().split_whitespace().any(|o| o == "splash")) {
        console::splash_begin();
    }

    vprintln!("PrismOS {} (Rust, amd64)", env!("CARGO_PKG_VERSION"));

    match bi {
        Some(bi) => {
            vprintln!("Firmware: {}.", bi.firmware_name());
            vprintln!("Real memory: {} MiB usable.", bi.usable_bytes() >> 20);
            vprintln!(
                "Kernel: {} KiB at phys {:#x}, virt {:#x}.",
                bi.kernel_size >> 10,
                bi.kernel_phys,
                bi.kernel_virt
            );
            if bi.flags & boot::FLAG_FB != 0 {
                vprintln!("Display: {}x{} framebuffer.", bi.fb.width, bi.fb.height);
            } else {
                vprintln!("Display: VGA text 80x25.");
            }
            vprintln!("Modules: {}.", bi.modules().len());
            vprintln!("Command line: \"{}\".", bi.cmdline());
        }
        None => kprintln!("WARNING: no valid boot info from the loader"),
    }

    vprintln!();

    bootprof::mark("banner + splash");
    console::splash_progress(8);
    // --- CPU / VM detection -----------------------------------------------
    let cpu = cpu::Cpu::detect();
    let brand = cpu.brand();
    vprintln!("CPU: {}", if brand.is_empty() { "unknown" } else { brand });
    vprintln!(
        "  Origin=\"{}\"  Family {}  Model {}  Stepping {}",
        cpu.vendor(),
        cpu.family(),
        cpu.model(),
        cpu.stepping()
    );
    let mut feats = [0u8; 256];
    vprintln!("  Features={}", cpu.features_into(&mut feats));

    match vm::detect() {
        Some(v) => {
            vprintln!(
                "Hypervisor: {} (sig \"{}\", hv max leaf {:#x})",
                v.name(),
                v.signature_str(),
                v.max_leaf
            );
            if let Some(pv) = v.kvm_features() {
                vprintln!("  KVM paravirt features: {:#010x}", pv);
            }
        }
        None => vprintln!("Hypervisor: none (bare metal)"),
    }

    bootprof::mark("cpu / hypervisor detection");
    console::splash_progress(16);
    // --- Interrupt infrastructure -------------------------------------------
    gdt::init();
    vprintln!(
        "Loading GDT: code {:#x}, data {:#x}, tss {:#x}.",
        gdt::KERNEL_CS,
        gdt::KERNEL_DS,
        gdt::TSS_SEL
    );
    idt::init();
    vprintln!("Installing IDT: 256 gates, exceptions 0..20 + irqs 0x20..0x2f.");
    pic::init();
    vprintln!("Remapping PIC: 8259 to 0x20..0x2f, all lines masked.");
    pit::init();
    vprintln!("Programming PIT: channel 0 at {} Hz.", hw::tick::HZ);

    // --- Device IRQs (registered now, unmasked at the end) ------------------
    serial::init();
    intr::register_irq(pic::IRQ_COM1, |_f| serial::on_irq());
    // Nothing is unmasked yet: whether the 8259 or the IOAPIC delivers these
    // lines is decided after the ACPI/APIC probe (unmasking on the 8259 and
    // then switching leaves a stale INTR request behind).
    vprintln!(
        "Attaching serial: COM1 115200 8n1, rx on irq{}{}.",
        pic::IRQ_COM1,
        if serial::present() { "" } else { " (no UART detected)" }
    );

    intr::register_irq(pic::IRQ_TIMER, |f| {
        // The terminal drains here too (phase 3.3): a ^C typed while
        // nothing reads is acted on within one tick, not at the next
        // read.  Only while a userland session is up -- the kernel
        // shell's own reader owns the input queues otherwise.
        if process::init_pid().is_some() {
            tty::pump();
        }
        // Boot splash: animate the loading bar (no-op once the splash is off).
        console::splash_tick();
        hw::tick::on_tick(f.from_user())
    });
    intr::register_irq(pic::IRQ_KBD, |_f| kbd::on_irq());
    intr::register_irq(pic::IRQ_MOUSE, |_f| kbd::on_irq12());

    bootprof::mark("gdt, idt, pic, pit, serial");
    console::splash_progress(26);
    // --- Memory management ----------------------------------------------------
    let Some(bi) = bi else {
        kprintln!("fatal: cannot set up memory management without boot info");
        arch::irq::park()
    };
    let ps = pmm::init(bi);
    bootprof::mark("physical memory (pmm)");
    vprintln!(
        "Probing physical memory: {} MiB in {} pages ({} free), bitmap ok.",
        (ps.top - ps.base) >> 20,
        ps.total_pages,
        ps.free_pages.load(core::sync::atomic::Ordering::Relaxed)
    );

    if vmm::init(bi) {
        vprintln!(
            "Activating page tables: own pml4, direct map at {:#x}, kernel W^X.",
            vmm::DIRECT_MAP_BASE
        );
    } else {
        kprintln!("WARNING: vmm table build failed -- running on loader tables");
    }
    bootprof::mark("page tables (vmm)");
    if console::enable_backbuffer() {
        vprintln!("Enabling back buffer: text and graphics are double-buffered.");
    }
    bootprof::mark("console back buffer");
    if heap::init() {
        vprintln!(
            "Setting up kernel heap: {} KiB at {:#x} (buddy 4 KiB..4 MiB + slab 32..1024).",
            heap::size() >> 10,
            vmm::HEAP_BASE
        );
    } else {
        kprintln!("WARNING: heap init failed (no memory for the region)");
    }

    bootprof::mark("kernel heap");
    console::splash_progress(40);
    // --- DRM / KMS on the firmware framebuffer ------------------------------
    // Needs the heap (object tables) and the console's back buffer (the
    // console keeps drawing there while a client owns the screen).
    if bi.flags & boot::FLAG_FB != 0 && console::is_buffered() {
        if drm::init(bi.fb) {
            vprintln!("Starting prismfb: {}x{} -> /dev/dri/card0.", bi.fb.width, bi.fb.height);
        } else {
            vprintln!("prismfb: framebuffer not drivable (need 32 bpp), no /dev/dri/card0.");
        }
    }

    bootprof::mark("drm");
    console::splash_progress(50);
    // --- Ring 3 / processes (phase 2) ---------------------------------------
    // Needs the GDT (selector layout), the heap (process stacks) and the
    // VMM (per-process page tables).
    let ui = user::usermode::init();
    vprintln!(
        "Enabling ring 3: syscall/sysret ready, SMEP {} SMAP {} UMIP {}.",
        yn(ui.smep),
        yn(ui.smap),
        yn(ui.umip)
    );
    process::init();
    vprintln!(
        "Starting process table: pcb + {} KiB kernel stacks per process, preemptive priority scheduler.",
        process::KSTACK_SIZE >> 10
    );

    bootprof::mark("ring 3 + process table");
    console::splash_progress(58);
    // --- ACPI / APIC ------------------------------------------------------------
    // Needs the direct map (tables above 4 GiB) so it comes after the VMM.
    if acpi::init(bi) {
        let a = acpi::info().unwrap();
        vprintln!(
            "Enumerating ACPI: rev {} ({}), {} tables, {} cpu(s), {} ioapic(s), hpet {}.",
            a.rsdp_rev,
            if a.xsdt { "XSDT" } else { "RSDT" },
            a.n_tables,
            a.n_cpus,
            a.n_ioapics,
            if a.hpet { "yes" } else { "no" }
        );
    } else {
        vprintln!("ACPI: no usable tables, staying on the 8259.");
    }
    bootprof::mark("acpi");
    console::splash_progress(66);
    // --- Clock (phase 3.5.1) -----------------------------------------------------
    // The nanosecond clock: the TSC measured against the HPET (or PIT channel
    // 2), the HPET itself, or the tick count.  It needs the ACPI tables (the
    // HPET's address) and runs before the APIC because the LAPIC timer's
    // one-shot mode arms itself against it.  `clock=pit` / `clock=periodic`
    // on the command line are the escape hatches (see hw/clock.rs).
    match bi.cmdline().split_whitespace().find_map(|o| o.strip_prefix("clock=")) {
        Some("pit") => clock::force_pit(true),
        Some("periodic") => apic::allow_oneshot(false),
        _ => {}
    }
    let clock_src = clock::init();
    bootprof::mark("clock calibration");
    random::init(); // CSPRNG seed: RDSEED / RDRAND + TSC jitter (phase 3.5.2)
    bootprof::mark("random seed");
    vprintln!("Setting up harvesting: RDSEED,RDRAND,TSC_JITTER");
    vprintln!("Feeding entropy: .");
    if apic::init() {
        vprintln!(
            "Starting APIC: lapic id {} at {:#x} ({}), 8259 masked, timer {} Hz ({} counts/ms via {}).",
            apic::lapic_id(),
            apic::lapic_phys(),
            if apic::is_x2apic() { "x2APIC" } else { "xAPIC" },
            hw::tick::HZ,
            apic::timer_per_ms(),
            apic::calibration_source()
        );
        apic::unmask(pic::IRQ_COM1);
    } else {
        vprintln!("APIC: unavailable, timer stays on the PIT.");
        pic::unmask(pic::IRQ_TIMER);
        pic::unmask(pic::IRQ_COM1);
    }
    bootprof::mark("apic + timer calibration");
    match clock_src {
        clock::Source::Tsc => vprintln!(
            "Calibrating clock: tsc {}.{:03} MHz (measured on {}, {}{}), nanosecond resolution.",
            clock::tsc_hz() / 1_000_000,
            (clock::tsc_hz() / 1000) % 1000,
            clock::calibration_ref(),
            if clock::invariant() { "invariant" } else { "NOT invariant" },
            if clock::noisy() { ", noisy samples" } else { "" }
        ),
        clock::Source::Hpet => vprintln!("Clock: hpet {} Hz (no usable tsc).", hpet::freq_hz()),
        clock::Source::Pit => vprintln!("Clock: pit tick count, 10 ms resolution."),
    }
    vprintln!(
        "Setting timers: {}.",
        if apic::oneshot() {
            "lapic one-shot deadlines + 100 Hz scheduler tick"
        } else {
            "periodic 100 Hz tick"
        }
    );

    console::splash_progress(74);
    // --- Keyboard ------------------------------------------------------------
    let ks = kbd::init();
    bootprof::mark("ps/2 keyboard + mouse");
    if ks.present {
        vprintln!(
            "Probing keyboard: i8042 {}{}, scancode set {}, layout {}.",
            if ks.self_test { "self-test ok" } else { "self-test FAILED" },
            if ks.port_test { ", port ok" } else { ", port test FAILED" },
            if ks.set2 { 2 } else { 1 },
            kbd::layout_name()
        );
        if ks.set2 {
            vprintln!("  Translation unavailable: decoding raw set 2.");
        }
        if !ks.acked {
            kprintln!("  WARNING: keyboard did not ACK -- it may stay silent");
        }
        arch::irq::unmask_legacy(pic::IRQ_KBD);
        if kbd::mouse_present() {
            vprintln!("Starting PS/2 mouse: irq{}, evdev /dev/input/event1.", pic::IRQ_MOUSE);
            arch::irq::unmask_legacy(pic::IRQ_MOUSE);
            kbd::on_irq(); // a byte may already be waiting in the output buffer
        }
    } else {
        vprintln!("Probing keyboard: no PS/2 controller detected (USB-only machine?).");
        vprintln!("  Console input stays on the serial line.");
    }

    console::splash_progress(80);
    // --- Lift off --------------------------------------------------------------
    arch::irq::enable();
    vprintln!("Enabling interrupts.");

    // --- SMP (phase 1.5) --------------------------------------------------------
    // Bring the application processors up through the LAPIC: they run their
    // own timer, answer IPIs and idle; the scheduler stays on this CPU.
    let ncpu = smp::init();
    bootprof::mark("smp: start the APs");
    if ncpu > 1 {
        let (answered, aps) = smp::ipi_ping_all();
        vprintln!(
            "Starting SMP: {} cpu(s) online ({} AP up, IPI round-trip {}/{}).",
            ncpu,
            ncpu - 1,
            answered,
            aps
        );
    } else {
        vprintln!("SMP: single cpu (no AP in the MADT or APIC unavailable).");
    }

    bootprof::mark("smp: ipi check");
    console::splash_progress(86);
    // --- PCI / storage (needs the system tick for command time-outs) ----------
    // Run the init *outside* the macro: its arguments are not evaluated
    // when verbose is off.
    let npci = hw::pci::init();
    bootprof::mark("pci scan");
    vprintln!("Scanning PCI bus: {} function(s) found.", npci);
    let ndisks = ahci::init();
    bootprof::mark("ahci");
    match ahci::controller() {
        Some(c) => vprintln!(
            "Attaching ahci: controller {:02x}:{:02x}.{} AHCI {}.{}, {} port(s), {} slot(s), {} disk(s).",
            c.pci.0,
            c.pci.1,
            c.pci.2,
            c.version >> 16,
            (c.version >> 8) & 0xFF,
            c.ports,
            c.slots,
            ndisks
        ),
        None => vprintln!("ahci: no controller."),
    }
    for i in 0..ndisks {
        if let Some(d) = ahci::disk(i) {
            use blk::BlockDev;
            vprintln!(
                "  disk {} (port {}): {} MiB, \"{}\"",
                i,
                d.port(),
                d.sectors() >> 11,
                d.model()
            );
        }
    }

    // NVMe and USB (xHCI: keyboard + mass storage).  `nvme=off` / `xhci=off`
    // on the command line skip them.
    let opt = |name: &str| bi.cmdline().split_whitespace().any(|o| o == name);
    if !opt("nvme=off") {
        let n = nvme::init();
        vprintln!("Attaching nvme: {} namespace(s).", n);
    }
    bootprof::mark("nvme");
    if !opt("xhci=off") {
        let n = xhci::init();
        vprintln!("Attaching xhci: {} controller(s).", n);
    }
    bootprof::mark("xhci");
    // Classic USB controllers (EHCI, OHCI, UHCI): `usb=off` skips all three,
    // `ehci=off` / `ohci=off` / `uhci=off` one each.
    if !opt("usb=off") {
        let n = hw::usbhc::init(!opt("ehci=off"), !opt("ohci=off"), !opt("uhci=off"));
        vprintln!("Attaching usb: {} EHCI/OHCI/UHCI controller(s).", n);
    }
    bootprof::mark("ehci / ohci / uhci");
    // Network: virtio-net, static address (`nonet` on the command line skips it).
    if !opt("nonet") && hw::virtio_net::init() && net::init(bi.cmdline()) {
        if let Some((_, ip, mask, gw)) = net::config() {
            vprintln!(
                "Attaching net: virtio-net {}.{}.{}.{}/{}.{}.{}.{} gw {}.{}.{}.{}.",
                ip[0], ip[1], ip[2], ip[3], mask[0], mask[1], mask[2], mask[3], gw[0], gw[1], gw[2], gw[3]
            );
        }
    }
    bootprof::mark("network");
    disk::rescan();
    bootprof::mark("disk registry");
    // A USB stick often shows up (or finishes spinning up) well after the
    // controller started: with no USB disk yet, keep rescanning for a few
    // seconds before the root filesystem is looked for.  That long wait is
    // only worth it when the stick may hold the root: when an internal disk
    // (or the loader's rootfs module) already does, it comes first in any
    // case, and a short wait is enough to pick up slow keyboards -- nothing
    // rescans the ports after boot.  Without a USB controller there is
    // nothing to wait for.  `usbwait=<ms>` overrides, `usbwait=0` skips.
    if !opt("usb=off") && (hw::xhci::any() || hw::usbhc::any()) && !disk::iter_has_usb() {
        let limit = bi
            .cmdline()
            .split_whitespace()
            .find_map(|o| o.strip_prefix("usbwait=")?.parse::<u64>().ok())
            .unwrap_or_else(|| if fsys::system_present(bi) { 500 } else { 6000 });
        let mut waited = 0;
        while waited < limit && !disk::iter_has_usb() {
            hw::hal::delay_ms(250);
            waited += 250;
            hw::xhci::rescan();
            hw::usbhc::rescan();
            disk::rescan();
        }
    }
    bootprof::mark("usb wait");
    vprintln!("Probing disks: {} found.", disk::count());
    for i in 0..disk::count() {
        if let Some(d) = disk::get(i) {
            use blk::BlockDev;
            vprintln!(
                "  disk {:2}: {} {} MiB, \"{}\"",
                i,
                d.bus().name(),
                d.sectors() >> 11,
                d.model()
            );
        }
    }

    console::splash_progress(94);
    // --- VFS / ext4 (phase 1.4) ---------------------------------------------
    fsys::init(Some(bi));
    bootprof::mark("root file system");
    // --- swap (phase 6) ------------------------------------------------------
    // One "PrismOS swap" GPT partition (mkimage builds it into the boot
    // disk) becomes secondary memory: reclaim evicts anonymous pages to it
    // under pressure, the demand service reads them back, and the OOM
    // killer only fires when even the swap cannot absorb the load.
    crate::mem::swap::init_autodetect();
    bootprof::mark("swap");
    vprintln!("Mounting local filesystems:.");
    user::ident::init();

    // What /proc says about this boot (phase 3.3): the CPU probe and the
    // loader's command line (fsys recorded the root volume's name while
    // mounting /).
    {
        fs::procfs::set_boot_info(
            cpu.brand(),
            cpu.vendor(),
            cpu.family(),
            cpu.model(),
            cpu.stepping(),
            bi.cmdline(),
        );
    }

    // --- init (phase 3.3): the userland takes over ---------------------------
    // The kernel starts /sbin/init (the usr-merge symlink to
    // /usr/bin/init) as pid 1 instead of the kernel shell, which stays
    // as the rescue mode: `kernel_options="init=kshell"` in loader.conf
    // boots it, and a missing or crashed init falls back to it.
    bootprof::mark("users, procfs");
    let cmdline = bi.cmdline();
    crate::lib::uts::apply_cmdline(cmdline);
    crate::lib::stall::init(cmdline);
    vprintln!("Setting hostname: {}.", hostname());
    let mut init = "/sbin/init";
    let mut rescue = false;
    // Boot is over: the splash makes way for init (or the rescue shell).
    console::splash_end();
    for opt in cmdline.split_whitespace() {
        if let Some(v) = opt.strip_prefix("init=") {
            if v == "kshell" || v == "none" {
                rescue = true;
            } else if !v.is_empty() {
                init = v;
            }
        }
    }
    bootprof::mark("splash end");
    if !rescue {
        match spawn_init(init) {
            Ok(pid) => {
                bootprof::mark("load init");
                bootprof::report(cmdline);
                vprintln!("Starting init: {} as pid {}.", init, pid);
                // This is the idle loop of the session era: init waits, the
                // shell parks on its reads, commands come and go, and this
                // call returns only when the whole session is dead.
                process::run_until_idle();
                process::drain_and_reap();
                kprintln!("Init: session over -- dropping to the rescue shell.");
            }
            Err(e) => {
                kprintln!("WARNING: no init at {} ({})", init, e);
            }
        }
    } else {
        bootprof::report(cmdline);
        vprintln!("Rescue mode: init= is kshell.");
    }

    // The rescue kernel shell: the console input belongs to it alone
    // (the tty's queues go, the tick stops pumping).  It also gets the
    // /tmp and /proc a session would have mounted (phase 3.3.7: with no
    // init above it, the kernel is the one left holding the mount(2)).
    crate::fs::fsys::mount_proc_and_tmp();
    vprintln!("Mounting late filesystems:.");
    process::set_init(0);
    tty::reset_input();

    // The rescue banner, getty style: always printed, `-v` or not.
    kprintln!();
    kprintln!("PrismOS/amd64 ({}) (console)", hostname());
    kprintln!();

    // Defense in depth: the disk paths may only ever sleep with interrupts
    // on, but a leaked IF=0 here would freeze the shell on its first idle
    // hlt -- re-enable them unconditionally before handing over.
    arch::irq::enable();

    shell::set_boot_info(Some(bi));
    shell::run()
}

/// AArch64 entry into the shared kernel boot path. QEMU's bare ELF hand-off
/// does not provide PrismOS BootInfo; run-arm64-qemu.sh supplies the generated
/// machine DTB through fw_cfg so the platform module can build the handoff.
/// Without a valid DTB, it uses the fixed `virt` RAM layout. The rest of the flow is the same VFS,
/// process table and rescue shell used by amd64; with no root disk, init
/// fails to load and this drops directly into the normal kernel shell.
#[cfg(target_arch = "aarch64")]
#[no_mangle]
pub extern "C" fn arm64_main() -> ! {
    arch::irq::disable();
    let display = arch::boot::init_ramfb();
    let bi = arch::boot::boot_info();
    console::init(Some(bi));
    lib::klog::init(hw::tick::uptime_ms);
    // Match the x86 boot policy: -v shows boot details and overrides splash.
    let verbose = bi.cmdline().split_whitespace().any(|o| o == "-v");
    VERBOSE.store(verbose, Ordering::Relaxed);
    let splash = !verbose && bi.cmdline().split_whitespace().any(|o| o == "splash");
    if splash { let _ = console::splash_begin(); }
    vprintln!("PrismOS {} (Rust, arm64)", env!("CARGO_PKG_VERSION"));
    vprintln!("Firmware: {}.", bi.firmware_name());
    if arch::boot::dtb_valid() {
        vprintln!("Enumerating device tree: memory and bootargs parsed.");
        let (gicd, gicr, _gicc, gicv) = arch::boot::gic_bases();
        vprintln!("DTB platform: {} CPU(s), PL011 at {:#x}, GICv{} distributor {:#x}, redistributor {:#x}, timer PPI {}.",
            arch::boot::cpu_count(), arch::boot::uart_base(), gicv, gicd, gicr, arch::boot::timer_ppi());
    } else {
        let (dtb, reason) = arch::boot::dtb_diagnostic();
        let why = match reason {
            1 => "x0 is null",
            2 => "bad FDT magic",
            3 => "invalid FDT header bounds",
            4 => "malformed FDT structure",
            5 => "no memory node found",
            6 => "no FDT supplied in fw_cfg",
            _ => "unknown parser result",
        };
        vprintln!("Enumerating device tree: fallback layout ({}, x0={:#x}).", why, dtb);
    }
    vprintln!("Real memory: {} MiB usable.", bi.usable_bytes() >> 20);
    vprintln!("Kernel: {} KiB at phys {:#x}.", bi.kernel_size >> 10, bi.kernel_phys);
    if display.is_ok() {
        vprintln!("Display: QEMU ramfb {}x{}.", bi.fb.width, bi.fb.height);
    } else if arch::boot::qemu_virt() {
        kprintln!("Display: ramfb unavailable ({:#x}); console on PL011.", display.unwrap_err());
    } else {
        vprintln!("Display: no framebuffer provided; console on PL011.");
    }
    vprintln!("Modules: {}.", bi.modules().len());
    vprintln!("Command line: \"{}\".", bi.cmdline());
    vprintln!();

    let cpu = arch::cpu::Cpu::detect();
    vprintln!("CPU: {}", cpu.brand());
    vprintln!("  Origin=\"{}\"  Family {}  Model {}  Stepping {}",
        cpu.vendor(), cpu.family(), cpu.model(), cpu.stepping());
    let mut features = [0u8; 256];
    vprintln!("  Features={}", cpu.features_into(&mut features));
    vprintln!("Attaching serial: PL011 115200 8n1, polling RX (interrupt-driven RX unavailable).");
    console::splash_progress(12);

    let ps = pmm::init(bi);
    vprintln!("Probing physical memory: {} MiB in {} pages ({} free), bitmap ok.",
        (ps.top - ps.base) >> 20, ps.total_pages,
        ps.free_pages.load(core::sync::atomic::Ordering::Relaxed));
    let (mmu_on, tcr, ttbr0, ttbr1, mair) = arch::mmu::translation_state();
    if mmu_on {
        vprintln!("Address translation: MMU on (SCTLR_EL1.M=1), TCR_EL1={:#018x} (VA bits TTBR0={}, TTBR1={}), TTBR0={:#x}, TTBR1={:#x}, MAIR_EL1={:#018x}.",
            tcr, 64 - (tcr & 0x3f), 64 - ((tcr >> 16) & 0x3f), ttbr0, ttbr1, mair);
    } else {
        vprintln!("Address translation: MMU off (SCTLR_EL1.M=0), QEMU direct boot uses physical identity addressing; no kernel translation tables are active.");
    }
    if vmm::init(bi) {
        vprintln!("Address spaces: shared VMM initialized; ARM translation remains in the firmware/QEMU regime.");
    } else {
        kprintln!("WARNING: arm64 address-space setup failed");
    }
    console::splash_progress(28);
    if console::enable_backbuffer() {
        vprintln!("Enabling back buffer: text and graphics are double-buffered.");
    } else {
        kprintln!("WARNING: ARM framebuffer back buffer unavailable.");
    }
    if heap::init() {
        vprintln!("Setting up kernel heap: {} KiB at {:#x}.", heap::size() >> 10, vmm::HEAP_BASE);
    } else {
        kprintln!("WARNING: heap init failed");
    }
    if bi.flags & boot::FLAG_FB != 0 && console::is_buffered() {
        if drm::init(bi.fb) {
            vprintln!("Starting prismfb: {}x{} -> /dev/dri/card0.", bi.fb.width, bi.fb.height);
        } else {
            vprintln!("prismfb: framebuffer not drivable, no /dev/dri/card0.");
        }
    }
    console::splash_progress(42);

    let _ui = user::usermode::init();
    process::init();
    vprintln!("Starting process table: pcb + {} KiB kernel stacks; scheduler remains boot-CPU only.",
        process::KSTACK_SIZE >> 10);
    arch::clock::init();
    vprintln!("Calibrating clock: ARM generic counter {} Hz.", arch::clock::freq());
    vprintln!("Setting timers: generic timer PPI {}; scheduler tick {} Hz when GICv3 is available.", arch::boot::timer_ppi(), hw::tick::HZ);
    vprintln!("Setting up harvesting: RNDR,RNDRRS,CNTVCT jitter");
    random::init();
    console::splash_progress(55);
    arch::irq::init();
    vprintln!("Interrupt controller: GICv{} initialized; MSI routing is unavailable.", arch::irq::gic_version());
    // Install the default console keymap; the shared PS/2 initializer also
    // probes PC-only ports and must not run on this ARM platform.
    hw::kbd::set_layout("us");
    vprintln!("Probing keyboard: USB HID boot protocol, layout {}.", hw::kbd::layout_name());
    let npci = hw::pci::init();
    vprintln!("Probing PCIe: {} functions found.", npci);
    let nusb = hw::xhci::init();
    if nusb != 0 {
        vprintln!("Starting USB: {} xHCI controller(s).", nusb);
        for dev in hw::xhci::list() {
            vprintln!("USB {} port {}: {:04x}:{:04x} {}.",
                dev.h.slot, dev.port, dev.vid, dev.pid, dev.class);
        }
    } else {
        vprintln!("USB: no xHCI controller found.");
    }
    console::splash_progress(78);
    // The QEMU GICv2 memory-interface model is unreliable in TCG; leave its
    // timer masked and retain the polling console. GICv3 supports the generic
    // timer PPI and supplies the normal scheduler tick.
    if arch::irq::gic_version() >= 3 {
        arch::irq::arm_timer_at(arch::clock::now_ns().saturating_add(10_000_000));
        vprintln!("Starting ARM GICv3 timer, {} Hz.", hw::tick::HZ);
    } else {
        vprintln!("Starting ARM GICv2; scheduler tick disabled, serial console polling.");
    }
    vprintln!("Enabling interrupts (PL011 input remains polled).");

    // PL011 is polled by the normal tty reader on this first ARM64 milestone;
    // no interrupt controller is enabled until exception vectors/GIC land.
    arch::irq::enable();
    let ncpu = arch::smp::init();
    vprintln!("Starting SMP: {} cpu(s) online; scheduling and IPI services remain boot-CPU only.", ncpu);
    console::splash_progress(86);

    let nnvme = hw::nvme::init();
    vprintln!("Attaching nvme: {} namespace(s).", nnvme);
    let nsata = hw::ahci::init();
    match hw::ahci::controller() {
        Some(c) => vprintln!("Attaching ahci: controller {:02x}:{:02x}.{} AHCI {}.{}, {} port(s), {} slot(s), {} disk(s).",
            c.pci.0, c.pci.1, c.pci.2, c.version >> 16, (c.version >> 8) & 0xFF,
            c.ports, c.slots, nsata),
        None => vprintln!("Attaching ahci: no controller."),
    }
    for i in 0..nsata {
        if let Some(d) = hw::ahci::disk(i) {
            use hw::blk::BlockDev;
            vprintln!("  disk {} (port {}): {} MiB, \"{}\"", i, d.port(), d.sectors() >> 11, d.model());
        }
    }
    vprintln!("Attaching xhci: {} controller(s).", nusb);
    vprintln!("Attaching usb: no legacy EHCI/OHCI/UHCI controllers.");
    if hw::virtio_net::init() && net::init(bi.cmdline()) {
        if let Some((_, ip, mask, gw)) = net::config() {
            vprintln!("Attaching net: virtio-net {}.{}.{}.{}/{}.{}.{}.{} gw {}.{}.{}.{}.",
                ip[0], ip[1], ip[2], ip[3], mask[0], mask[1], mask[2], mask[3],
                gw[0], gw[1], gw[2], gw[3]);
        }
    } else {
        kprintln!("Attaching net: no supported virtio-net transport.");
    }
    hw::disk::rescan();
    vprintln!("Probing disks: {} found.", hw::disk::count());
    for i in 0..hw::disk::count() {
        if let Some(d) = hw::disk::get(i) {
            use hw::blk::BlockDev;
            vprintln!("  disk {:2}: {} {} MiB, \"{}\"", i, d.bus().name(), d.sectors() >> 11, d.model());
        }
    }

    fsys::init(Some(bi));
    crate::mem::swap::init_autodetect();
    vprintln!("Mounting local filesystems: filesystem registry initialized.");
    user::ident::init();
    fs::procfs::set_boot_info(cpu.brand(), cpu.vendor(), cpu.family(), cpu.model(), cpu.stepping(), bi.cmdline());

    crate::fs::fsys::mount_proc_and_tmp();
    vprintln!("Mounting late filesystems: procfs and tmpfs initialized.");
    console::splash_progress(100);
    process::set_init(0);
    tty::reset_input();
    if splash { console::splash_end(); }
    vprintln!();
    vprintln!("PrismOS/arm64 (prism) (console)");
    vprintln!();
    shell::set_boot_info(Some(bi));
    shell::run()
}

/// Start the userland init (phase 3.3): load the ELF, spawn it as pid 1
/// with no watchdog and the same environment the kernel shell's `exec`
/// gives its programs, and record the hand-over (the orphan re-parenting
/// and the tick's tty pump key off it).
fn spawn_init(path: &str) -> Result<u64, &'static str> {
    let argv = alloc::vec![path.as_bytes().to_vec()];
    let mut env = [
        "PATH=/usr/bin:/bin",
        "HOME=/",
        "TERM=prism",
        concat!("PRISMOS=", env!("CARGO_PKG_VERSION")),
    ];
    let mut extra: Vec<&str> = Vec::new();
    if crate::arch::serial::present() {
        // The serial UART is there (phase 3.3.5): init reads this and
        // puts a getty on /dev/ttyS0 -- a second session, the one the
        // headless machines and the boot tests talk to.
        extra.push("PRISM_TTYS0=1");
    }
    let envp: Vec<Vec<u8>> = env
        .iter()
        .chain(extra.iter())
        .map(|e| e.as_bytes().to_vec())
        .collect();
    let loaded = user::elf::load_path(path, &argv, &envp).map_err(|e| e.what())?;
    let name = user::elf::base_name(path);
    let flat = process::argv_flat(&argv);
    let pid = process::spawn_loaded(name, loaded, process::PRIO_DEFAULT, process::NO_WATCHDOG)?;
    process::set_init(pid);
    // /proc's view of pid 1: the argv it was started with and the binary
    // it is (a kernel-born process starts with both empty).
    let _ = process::with_pid_mut(pid, |p| {
        p.argv = flat;
        p.exe = String::from(path);
    });
    Ok(pid)
}


pub(crate) fn halt() -> ! {
    // Nothing left to run: sleep forever.
    arch::irq::halt_forever()
}

/// Hostname for the "Setting hostname:" line and the rescue banner; the
/// uts table holds it once `apply_cmdline` has run.  Swap the call if
/// your getter has another name (or hardcode "prism" until uts grows
/// one).
#[cfg(target_arch = "x86_64")]
fn hostname() -> String {
    crate::lib::uts::nodename()
}

/// Yes/no helper for boot-time log lines.
#[cfg(target_arch = "x86_64")]
fn yn(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[panic_handler]
#[cfg(target_arch = "x86_64")]
fn panic(info: &PanicInfo) -> ! {
    arch::irq::disable();
    // A panic raised while printing would otherwise deadlock on PRINT_LOCK.
    // SAFETY: the panic handler never returns to the interrupted code.
    unsafe { crate::console::break_print_lock() };
    kprintln!("\npanic: {}", info);
    // A proper backtrace: the frame-pointer chain, symbolized through the
    // build-time kallsyms table (phase 1.5).
    crate::lib::kallsyms::backtrace();
    halt()
}

#[panic_handler]
#[cfg(target_arch = "aarch64")]
fn arm64_panic(_info: &core::panic::PanicInfo) -> ! {
    arch::irq::disable();
    for &b in b"\r\nPrismOS arm64: kernel panic\r\n" {
        arch::serial::write_byte(b);
    }
    arch::irq::halt_forever()
}

// ---------------------------------------------------------------------------
// Memory primitives.  compiler_builtins provides weak versions on some
// toolchain configurations only, so define them here (strong symbols win).
// ---------------------------------------------------------------------------

// memcpy / memmove / memset: the architecture's (arch/<arch>/string.rs).

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let (x, y) = (a.add(i).read_volatile(), b.add(i).read_volatile());
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    memcmp(a, b, n)
}
