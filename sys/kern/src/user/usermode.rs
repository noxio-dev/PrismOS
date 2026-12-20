// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// User programs, the portable half: the errno values the early syscalls
// share, `Outcome` / `Expect` / `Prog` (what a program is and how it ended),
// and the address space of a flat program image.  Ring 3 entry and exit --
// the `syscall` instruction setup, the per-CPU block, the first drop into
// user mode, the user TLS registers and the machine code of the self-test
// programs -- is the architecture's: arch/<arch>/usermode.rs, re-exported
// below so the rest of the kernel names it `usermode::*` as before.
//
// user/process.rs owns the PCB / kernel stacks / context switch and
// user/syscall.rs the dispatch.

use crate::mem::vmm::{AddressSpace, PAGE, USER_CODE_BASE, USER_STACK_TOP};

pub use crate::arch::usermode::{
    init, iretq_to_user, ready, set_fs_base, set_gs_for_cpu, set_kstack_top,
    set_user_gs_base, set_user_thread, user_frame, PROGRAMS,
};

/// User stack: 16 KiB below USER_STACK_TOP (the page under it stays unmapped
/// as a guard).
pub const USER_STACK_SIZE: u64 = 4 * PAGE;
/// Default watchdog: 3 s of CPU time (300 ticks at 100 Hz, charged only while running).
pub const DEFAULT_TIMEOUT_TICKS: u64 = 300;

pub const ENOSYS: i64 = 38;
pub const EBADF: i64 = 9;
pub const EFAULT: i64 = 14;
pub const EPERM: i64 = 1;
pub const EINVAL: i64 = 22;

// ------------------------------------------------------------------ state

/// What happened to a user program when it ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    None,
    Exited(u64),
    Fault { vector: u64, err: u64, rip: u64, cr2: u64 },
    Timeout,
    /// Killed by the shell (`kill` command).
    Killed,
    /// Terminated by a signal (phase 2.5): `sys_kill`, or the shell's kill
    /// command, ended it.  The number is the signal (9 for SIGKILL ...).
    Signaled(u64),
}

/// Map a flat program image and its stack into a fresh address space.
/// The image is copied to USER_CODE_BASE (mapped r-x) and entered at its
/// first byte; the stack is a private rw- NX region ending at
/// USER_STACK_TOP with an unmapped guard page below.  The signal-return
/// trampoline page (phase 2.5) is mapped too, so every process can take
/// deliveries even if it never installs a handler.
pub fn build_aspace(image: &[u8]) -> Result<AddressSpace, &'static str> {
    if !ready() {
        return Err("usermode not initialised");
    }
    if image.is_empty() || image.len() as u64 > 64 * PAGE {
        return Err("bad program size");
    }
    let mut aspace = AddressSpace::new().ok_or("out of memory (page tables)")?;
    if !aspace.alloc_map(USER_CODE_BASE, image.len() as u64, false, true)
        || !aspace.write(USER_CODE_BASE, image, true)
    {
        return Err("cannot map the program image");
    }
    if !aspace.alloc_map(USER_STACK_TOP - USER_STACK_SIZE, USER_STACK_SIZE, true, false) {
        return Err("cannot map the user stack");
    }
    // Phase 6: the stack is an anonymous region with a VMA -- reclaim may
    // evict its pages under pressure, and the demand service needs the VMA
    // (its permissions) to fault them back in from swap.
    aspace.vm_insert(crate::mem::vma::Vma {
        start: USER_STACK_TOP - USER_STACK_SIZE,
        end: USER_STACK_TOP,
        w: true,
        x: false,
        locked: false,
        kind: crate::mem::vma::VmaKind::Anon,
    });
    if !aspace.map_sigcode() {
        return Err("cannot map the signal trampoline");
    }
    Ok(aspace)
}

/// What a test program is expected to end with.
#[derive(Clone, Copy)]
pub enum Expect {
    Exit(u64),
    /// Fault vector, bits that must be set / clear in the error code.
    Fault { vector: u64, set: u64, clear: u64 },
    Timeout,
}

pub struct Prog {
    pub name: &'static str,
    pub desc: &'static str,
    start: *const u8,
    end: *const u8,
    pub expect: Expect,
    /// Watchdog budget in ticks (0 = default).
    pub timeout: u64,
}

// SAFETY: the pointers refer to read-only data in the kernel image.
unsafe impl Sync for Prog {}

impl Prog {
    /// A program image between two linker/assembler symbols (the port's
    /// `PROGRAMS` table is built with this).
    pub const fn new(
        name: &'static str,
        desc: &'static str,
        start: *const u8,
        end: *const u8,
        expect: Expect,
        timeout: u64,
    ) -> Prog {
        Prog { name, desc, start, end, expect, timeout }
    }
}

impl Prog {
    pub fn image(&self) -> &'static [u8] {
        // SAFETY: start/end delimit a byte range in the kernel image.
        unsafe { core::slice::from_raw_parts(self.start, self.end as usize - self.start as usize) }
    }

    pub fn check(&self, o: Outcome) -> bool {
        match (self.expect, o) {
            (Expect::Exit(a), Outcome::Exited(b)) => a == b,
            (Expect::Timeout, Outcome::Timeout) => true,
            (Expect::Fault { vector, set, clear }, Outcome::Fault { vector: v, err, .. }) => {
                v == vector && err & set == set && err & clear == 0
            }
            _ => false,
        }
    }
}

pub fn find(name: &str) -> Option<&'static Prog> {
    PROGRAMS.iter().find(|p| p.name == name)
}

pub fn describe(o: Outcome) {
    match o {
        Outcome::None => crate::kprintln!("no outcome"),
        Outcome::Exited(c) => crate::kprintln!("exited with status {}", c),
        Outcome::Timeout => crate::kprintln!("killed by the watchdog (time-out)"),
        Outcome::Killed => crate::kprintln!("killed by the shell"),
        Outcome::Signaled(s) => crate::kprintln!("killed by signal {}", s),
        Outcome::Fault { vector, err, rip, cr2 } => crate::kprintln!(
            "killed by exception {} at rip {:#x} (errcode {:#x}, cr2 {:#x})",
            vector, rip, err, cr2
        ),
    }
}