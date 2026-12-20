// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Restart and power-off, arm64: PSCI (SYSTEM_RESET / SYSTEM_OFF).  The
// conduit is HVC on QEMU `virt` by default and SMC when the machine is
// started with `virtualization=on` (the guest then boots at EL2): the device
// tree's /psci `method` says which, `set_conduit_smc` is for the code that
// parses it.  All three entry points end the same way; if the firmware
// returns anyway, the CPU parks.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;

static USE_SMC: AtomicBool = AtomicBool::new(false);

/// Select the PSCI conduit (the /psci node's `method`: "smc" or "hvc").
pub fn set_conduit_smc(smc: bool) {
    USE_SMC.store(smc, Ordering::Relaxed);
}

fn psci(function: u64) {
    // SAFETY: PSCI call; SMCCC lets the callee clobber x1-x3.
    unsafe {
        if USE_SMC.load(Ordering::Relaxed) {
            asm!("smc #0", inout("x0") function => _, out("x1") _, out("x2") _, out("x3") _,
                 options(nomem, nostack));
        } else {
            asm!("hvc #0", inout("x0") function => _, out("x1") _, out("x2") _, out("x3") _,
                 options(nomem, nostack));
        }
    }
}

/// Reset the machine (the shell's `reboot`).
pub fn restart() -> ! {
    psci(PSCI_SYSTEM_RESET);
    super::irq::halt_forever()
}

/// The `reboot(2)` route: same PSCI reset on arm64; parks if nothing answers.
pub fn restart_chipset() -> ! {
    restart()
}

/// Remove power (or park when nothing answers).
pub fn power_off() -> ! {
    psci(PSCI_SYSTEM_OFF);
    super::irq::halt_forever()
}
