// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Restart and power-off.  Every port provides this module with the same
// names (see arch/README.md):
//
//   restart() -> !          reset the machine by the most reliable route
//                           (the shell's `reboot`)
//   restart_chipset() -> !  the `reboot(2)` syscall's route: chipset /
//                           emulator reset words; spins parked if nothing
//                           answers
//   power_off() -> !        remove power (or park when nothing answers)
//
// x86-64: the classic ISA routes -- the 8042 reset line, the 0x604 / 0xB004
// words the emulators watch, the CF9 reset register -- and, as the last
// word for `restart`, a triple fault.

use core::arch::asm;

use super::io::{inb, outb, outw};

/// Pulse the 8042 reset line, then triple-fault: with a zero-length IDT any
/// interrupt escalates to a triple fault, which resets the CPU.  No ACPI
/// needed.
pub fn restart() -> ! {
    const CTRL: u16 = 0x64;
    // SAFETY: pulse the reset line of the 8042 keyboard controller,
    // after a bounded wait for an empty input buffer.
    unsafe {
        let mut spins = 0u32;
        while inb(CTRL) & 0x02 != 0 && spins < 100_000 {
            spins += 1;
        }
        outb(CTRL, 0xFE);
    }
    // Give the controller a moment to act...
    for _ in 0..10_000_000 {
        core::hint::spin_loop();
    }
    // ...and if it never does, triple fault.
    triple_fault()
}

/// The `reboot(2)` route: the CF9 reset register, then the 8042 reset line
/// and a triple fault fallback.  (The 0x604 word is a power-off, not a
/// reset: writing it here made `reboot` shut QEMU down instead of restarting
/// it.)
pub fn restart_chipset() -> ! {
    // SAFETY: raw port writes, the last thing this kernel does.  SYS_RST
    // with RST_CPU makes the chipset reset the machine (QEMU / real ICH).
    unsafe { outb(0xCF9, 0x06) };
    for _ in 0..1_000_000 {
        core::hint::spin_loop();
    }
    restart()
}

/// The power-off attempt list, the same every hobby kernel walks: the
/// QEMU / Bochs words, then the ACPI PM1a control register of the usual
/// chipset.
pub fn power_off() -> ! {
    // SAFETY: raw port writes, the last thing this kernel does.
    unsafe {
        outw(0x604, 0x2000);
        outw(0xB004, 0x2000);
        outw(0x4004, 0x3400);
    }
    super::irq::park()
}

/// Load a null IDT descriptor and raise an interrupt.  Never returns.
#[cold]
fn triple_fault() -> ! {
    // limit = 0, base = 0: every interrupt vectors into nothing.
    let idtr: [u8; 10] = [0; 10];
    // SAFETY: that is the point -- the triple fault resets the machine.
    unsafe { asm!("cli\nlidt [{}]\nint3", in(reg) idtr.as_ptr(), options(noreturn)) }
}
