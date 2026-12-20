// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// AArch64 bring-up port for QEMU virt: common kernel boot, PMM/heap,
// DTB-configured PL011, GIC/timer and PSCI secondary CPU startup.
// User page tables/EL0, dynamic DTB discovery, ECAM and secondary CPUs are
// still unimplemented, so the shell is fully usable without attempting ELF
// execution or PC-only hardware discovery.

pub mod boot;
pub mod clock;
pub mod cpu;
pub mod context;
pub mod entropy;
pub mod frame;
pub mod fpu;
pub mod io;
pub mod irq;
pub mod ktest;
pub mod mmu;
pub mod pci;
pub mod power;
pub mod rtc;
pub mod serial;
pub mod shell;
pub mod signal;
pub mod smp;
pub mod string;
pub mod usermode;
pub mod vga;

pub use frame::Arm64Frame as TrapFrame;
