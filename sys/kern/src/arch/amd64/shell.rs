// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Shell commands that only make sense on an x86-64 PC: CPU identification,
// control registers, raw I/O ports, the i8042 keyboard controller, ACPI
// tables, the APIC / HPET clock, SMP state, and the exception self-tests.
// Every port provides `COMMANDS` (possibly empty): the shell appends it to
// its own table.

use core::arch::asm;

use super::io::{inb, outb};
use crate::shell::{bad_number, parse_u64, usage, yn, Args, Cmd};

pub const COMMANDS: &[Cmd] = &[
    Cmd { name: "clock", usage: "", desc: "system clock source, TSC and timer mode", run: cmd_clock },
    Cmd { name: "cpu", usage: "", desc: "show CPU / VM information", run: cmd_cpu },
    Cmd { name: "regs", usage: "", desc: "show CRs, flags and stack pointer", run: cmd_regs },
    Cmd { name: "in", usage: "<port>", desc: "read a byte from an I/O port", run: cmd_in },
    Cmd { name: "out", usage: "<port> <val>", desc: "write a byte to an I/O port", run: cmd_out },
    Cmd { name: "crash", usage: "<div|int|page>", desc: "raise an exception (recovered by the handlers)", run: cmd_crash },
    Cmd { name: "kbd", usage: "", desc: "keyboard / i8042 controller status", run: cmd_kbd },
    Cmd { name: "acpi", usage: "", desc: "ACPI tables, CPUs, IOAPICs, HPET, APIC timer", run: cmd_acpi },
    Cmd { name: "smp", usage: "", desc: "per-CPU state: online, LAPIC timer ticks, IPI round-trip (phase 1.5)", run: cmd_smp },
];

fn cmd_clock(_args: &mut Args) {
    use crate::arch::{apic, clock, hpet};
    crate::kprintln!("source   : {}", clock::source().name());
    if clock::is_tsc() {
        crate::kprintln!(
            "tsc      : {} Hz, measured on {}, {}{}",
            clock::tsc_hz(),
            clock::calibration_ref(),
            if clock::invariant() { "invariant" } else { "NOT invariant" },
            if clock::noisy() { ", noisy samples" } else { "" }
        );
    }
    if hpet::ready() {
        crate::kprintln!(
            "hpet     : {} Hz, {}-bit counter",
            hpet::freq_hz(),
            if hpet::is_wide() { 64 } else { 32 }
        );
    }
    crate::kprintln!("timer    : {}", if apic::oneshot() { "one-shot deadlines + 100 Hz tick" } else { "periodic 100 Hz" });
    let t = clock::now_ns();
    crate::kprintln!("now      : {}.{:09} s since boot", t / 1_000_000_000, t % 1_000_000_000);
}

fn cmd_cpu(_args: &mut Args) {
    let cpu = crate::arch::cpu::Cpu::detect();
    let brand = cpu.brand();
    crate::kprintln!("cpu      : {}", if brand.is_empty() { "unknown" } else { brand });
    crate::kprintln!(
        "vendor   : {}, family {} model {} stepping {}",
        cpu.vendor(),
        cpu.family(),
        cpu.model(),
        cpu.stepping()
    );
    let mut feats = [0u8; 256];
    crate::kprintln!("features : {}", cpu.features_into(&mut feats));
    match crate::arch::vm::detect() {
        Some(v) => crate::kprintln!(
            "machine  : {} (sig \"{}\", hv max leaf {:#x})",
            v.name(),
            v.signature_str(),
            v.max_leaf
        ),
        None => crate::kprintln!("machine  : bare metal"),
    }
}

fn cmd_regs(_args: &mut Args) {
    use crate::arch::regs;
    let (cr0, cr2, cr3, cr4) = (regs::read_cr0(), regs::read_cr2(), regs::read_cr3(), regs::read_cr4());
    let (flags, rsp) = (regs::read_rflags(), regs::read_rsp());
    crate::kprintln!("cr0     {:#018x}", cr0);
    crate::kprintln!("cr2     {:#018x}", cr2);
    crate::kprintln!("cr3     {:#018x}", cr3);
    crate::kprintln!("cr4     {:#018x}", cr4);
    crate::kprintln!("rflags  {:#018x}", flags);
    crate::kprintln!("rsp     {:#018x}", rsp);
    if crate::arch::apic::enabled() {
        crate::kprintln!("lapic id {} (version {:#x}, {})", crate::arch::apic::lapic_id(),
            crate::arch::apic::lapic_version(), if crate::arch::apic::is_x2apic() { "x2APIC" } else { "xAPIC" });
    } else {
        crate::kprintln!("lapic    : not in use (8259 mode)");
    }
}

fn cmd_in(args: &mut Args) {
    let Some(tok) = args.next() else { usage("in"); return };
    let Some(port) = parse_u64(tok) else { bad_number("in", tok); return };
    if port > 0xffff {
        crate::kprintln!("in: port {:#x} out of range (0..=0xffff)", port);
        return;
    }
    // SAFETY: raw port read, asked for explicitly by the user.
    let v = unsafe { inb(port as u16) };
    crate::kprintln!("in  {:#x} -> {:#04x} ({})", port, v, v);
}

fn cmd_out(args: &mut Args) {
    let Some(ptok) = args.next() else { usage("out"); return };
    let Some(port) = parse_u64(ptok) else { bad_number("out", ptok); return };
    let Some(vtok) = args.next() else { usage("out"); return };
    let Some(val) = parse_u64(vtok) else { bad_number("out", vtok); return };
    if port > 0xffff {
        crate::kprintln!("out: port {:#x} out of range (0..=0xffff)", port);
        return;
    }
    if val > 0xff {
        crate::kprintln!("out: {:#x} truncated to 8 bits", val);
    }
    // SAFETY: raw port write, asked for explicitly by the user.
    unsafe { outb(port as u16, val as u8) };
    crate::kprintln!("out {:#x} <- {:#04x}", port, val as u8);
}

fn cmd_crash(args: &mut Args) {
    let Some(mode) = args.next() else { usage("crash"); return };
    match mode {
        "div" => {
            crate::kprintln!("crash: divide by zero (recovered by the #DE handler)");
            // SAFETY: deliberate divide-by-zero; the handler zeroes rax:rdx
            // and skips the 3-byte `div rax` (48 f7 f0).
            unsafe { asm!("xor rax, rax\ndiv rax", out("rax") _, out("rdx") _) }
        }
        "int" => {
            crate::kprintln!("crash: int3 (recovered by the #BP handler)");
            // SAFETY: deliberate breakpoint trap; the handler advances RIP.
            unsafe { asm!("int3") }
        }
        "page" => {
            crate::kprintln!("crash: page fault (recovered by the #PF handler)");
            // SAFETY: deliberate read of the magic test page; the handler
            // maps it and the instruction re-executes.
            let v = unsafe { (crate::mem::vmm::CRASH_TEST_ADDR as *const u64).read_volatile() };
            crate::kprintln!("crash: survived, the page reads {:#x}", v);
        }
        _ => {
            crate::kprintln!("crash: unknown mode '{}' (use div, int or page)", mode);
            return;
        }
    }
    crate::kprintln!("crash: survived -- the handler returned cleanly");
}

fn cmd_kbd(_args: &mut Args) {
    let (shift, ctrl, alt, altgr, caps) = crate::hw::kbd::modifiers();
    let st = crate::arch::irq::IrqGuard::new();
    let _ = st;
    crate::kprintln!("keyboard : {}", crate::hw::kbd::layout_name());
    crate::kprintln!("modifiers: shift={} ctrl={} alt={} altgr={} caps={}",
        yn(shift), yn(ctrl), yn(alt), yn(altgr), yn(caps));
    let leds = crate::hw::kbd::leds();
    crate::kprintln!("locks    : num={} caps={} scroll={}",
        yn(leds & 2 != 0), yn(leds & 4 != 0), yn(leds & 1 != 0));
    // SAFETY: raw status port read.
    let status = unsafe { crate::arch::io::inb(0x64) };
    crate::kprintln!("i8042    : status {:#04x} (obf={} ibf={} aux={} sys={})",
        status, yn(status & 1 != 0), yn(status & 2 != 0), yn(status & 0x20 != 0), yn(status & 4 != 0));
    let counts = [
        crate::arch::intr::IRQ_COUNTS[0].load(core::sync::atomic::Ordering::Relaxed),
        crate::arch::intr::IRQ_COUNTS[1].load(core::sync::atomic::Ordering::Relaxed),
        crate::arch::intr::IRQ_COUNTS[4].load(core::sync::atomic::Ordering::Relaxed),
    ];
    crate::kprintln!("irqs     : timer={} kbd={} com1={} (masked: {:#04x})",
        counts[0], counts[1], counts[2], crate::arch::pic::mask_state());
    crate::kprintln!("timer    : {} ticks, source {}", crate::hw::tick::ticks(),
        if crate::arch::apic::enabled() { "LAPIC" } else { "PIT" });
    crate::kprintln!("tip      : 'layout fr' if your keyboard is AZERTY");
}

fn cmd_acpi(_args: &mut Args) {
    let Some(a) = crate::arch::acpi::info() else {
        crate::kprintln!("acpi     : no tables");
        return;
    };
    crate::kprintln!("rsdp     : revision {}, oem \"{}\", root {}", a.rsdp_rev,
        core::str::from_utf8(&a.oem).unwrap_or("?").trim(), if a.xsdt { "XSDT" } else { "RSDT" });
    crate::kprint!("tables   :");
    for t in &a.tables[..a.n_tables] {
        crate::kprint!(" {}", core::str::from_utf8(t).unwrap_or("????"));
    }
    crate::kprintln!();
    crate::kprintln!("madt     : lapic at {:#x}, pcat_compat={}", a.lapic_addr, yn(a.pcat_compat));
    for c in &a.cpus[..a.n_cpus] {
        crate::kprintln!("  cpu    : acpi id {} apic id {} {}", c.acpi_id, c.apic_id,
            if c.enabled { "enabled" } else { "disabled" });
    }
    for io in &a.ioapics[..a.n_ioapics] {
        crate::kprintln!("  ioapic : id {} at {:#x}, gsi base {}", io.id, io.addr, io.gsi_base);
    }
    for o in &a.overrides[..a.n_overrides] {
        crate::kprintln!("  irq    : ISA {} -> GSI {} (flags {:#x})", o.irq, o.gsi, o.flags);
    }
    if a.fadt {
        crate::kprintln!("fadt     : sci irq {}, pm timer port {:#x}, flags {:#x}", a.sci_irq, a.pm_timer_port, a.fadt_flags);
    }
    if a.hpet {
        crate::kprintln!("hpet     : at {:#x}, min tick {}", a.hpet_addr, a.hpet_min_tick);
    }
    if crate::arch::apic::enabled() {
        crate::kprintln!("apic     : id {}, {} counts/ms (calibrated on {}), tick {} Hz",
            crate::arch::apic::lapic_id(), crate::arch::apic::timer_per_ms(), crate::arch::apic::calibration_source(), crate::hw::tick::HZ);
    }
}

/// `smp`: per-CPU snapshot, then an IPI round-trip to prove the APs are
/// alive and taking interrupts (phase 1.5).
fn cmd_smp(_args: &mut Args) {
    use crate::arch::smp;
    const ZERO: smp::CpuInfo = smp::CpuInfo {
        index: 0,
        lapic: 0,
        online: false,
        ticks: 0,
        ipis: 0,
        idles: 0,
    };
    let mut info = [ZERO; crate::arch::acpi::MAX_CPUS];
    let n = smp::snapshot(&mut info);
    if n == 0 {
        crate::kprintln!("smp      : not initialized");
        return;
    }
    crate::kprintln!("cpu  lapic  state   ticks      ipis   idle-halts");
    for c in &info[..n] {
        crate::kprintln!(
            "{:>3}  {:>5}  {:<6}  {:>9}  {:>6}  {:>10}",
            c.index,
            c.lapic,
            if c.online { "online" } else { "down" },
            c.ticks,
            c.ipis,
            c.idles
        );
    }
    let (answered, aps) = smp::ipi_ping_all();
    if aps == 0 {
        crate::kprintln!("ipi      : no AP to ping (single cpu system)");
    } else {
        crate::kprintln!("ipi      : {}/{} AP(s) answered the round-trip", answered, aps);
        if answered == aps {
            crate::kprintln!("ipi      : ok");
        }
    }
}
