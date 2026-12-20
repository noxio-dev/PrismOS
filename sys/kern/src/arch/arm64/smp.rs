// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// PSCI CPU_ON for QEMU virt. Secondary CPUs get private bootstrap stacks,
// install the exception vector table, report online, then park. The shared
// scheduler is still boot-CPU only on ARM64.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

const MAX_CPUS: usize = 8;
const STACK_SIZE: usize = 64 * 1024;

#[no_mangle]
static mut ARM64_SECONDARY_STACKS: [u8; MAX_CPUS * STACK_SIZE] = [0; MAX_CPUS * STACK_SIZE];

static ONLINE: AtomicUsize = AtomicUsize::new(1);

global_asm!(r#"
    .section .text.arm64_secondary, "ax"
    .balign 16
    .global arm64_secondary_entry
arm64_secondary_entry:
    msr     daifset, #0xf
    mov     x19, x0
    ldr     x1, =ARM64_SECONDARY_STACKS
    add     x2, x19, #1
    lsl     x2, x2, #16
    add     sp, x1, x2
    mov     x0, x19
    bl      arm64_secondary_early
1:  wfe
    b       1b
"#);

unsafe extern "C" {
    static arm64_secondary_entry: u8;
    static arm64_vectors: u8;
}

pub fn current_cpu() -> usize {
    let id: u64;
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) id, options(nomem, nostack, preserves_flags)); }
    (id & 0xff) as usize
}

/// Start QEMU's secondary CPUs through the PSCI HVC conduit from its FDT.
pub fn init() -> usize {
    ONLINE.store(1, Ordering::Relaxed);
    let entry = core::ptr::addr_of!(arm64_secondary_entry) as u64;
    let count = super::boot::cpu_count().clamp(1, MAX_CPUS);
    for cpu in 1..count {
        let target = super::boot::cpu_id(cpu);
        let status: u64;
        unsafe {
            asm!("hvc #0",
                inout("x0") 0xC400_0003u64 => status,
                in("x1") target,
                in("x2") entry,
                in("x3") cpu as u64,
                options(nostack));
        }
        if status as i64 != 0 { continue; }
        let start = super::clock::counter_value();
        let timeout = super::clock::freq() / 2;
        while ONLINE.load(Ordering::Acquire) <= cpu
            && super::clock::counter_value().wrapping_sub(start) < timeout
        {
            core::hint::spin_loop();
        }
    }
    ONLINE.load(Ordering::Acquire)
}

#[no_mangle]
extern "C" fn arm64_secondary_early(cpu: usize) -> ! {
    let vbar = core::ptr::addr_of!(arm64_vectors) as u64;
    unsafe { asm!("msr vbar_el1, {v}", "isb", v = in(reg) vbar, options(nostack)); }
    // PSCI CPU ids on QEMU virt are contiguous and start at zero.
    while ONLINE.load(Ordering::Acquire) != cpu {
        core::hint::spin_loop();
    }
    ONLINE.store(cpu + 1, Ordering::Release);
    loop { unsafe { asm!("wfe", options(nomem, nostack, preserves_flags)); } }
}

#[derive(Clone, Copy, Default)]
pub struct CpuInfo {
    pub index: usize,
    pub lapic: u32,
    pub online: bool,
    pub ticks: u64,
    pub ipis: u64,
    pub idles: u64,
}

pub fn snapshot(out: &mut [CpuInfo]) -> usize {
    let n = ONLINE.load(Ordering::Acquire).min(out.len());
    for (i, info) in out.iter_mut().take(n).enumerate() {
        *info = CpuInfo { index: i, lapic: i as u32, online: true, ..CpuInfo::default() };
    }
    n
}

pub fn ipi_ping_all() -> (usize, usize) { (0, 0) }
