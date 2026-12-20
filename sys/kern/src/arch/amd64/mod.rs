// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The x86-64 port.  Everything that is specific to x86-64 -- CPU
// identification, descriptor tables, interrupt entry, port I/O and control
// registers -- lives under this directory.

pub mod acpi;
pub mod apic;
pub mod clock;
pub mod context;
pub mod cpu;
pub mod entropy;
pub mod fpu;
pub mod gdt;
pub mod idt;
pub mod intr;
pub mod hpet;
pub mod io;
pub mod irq;
pub mod ktest;
pub mod mmu;
pub mod pci;
pub mod pic;
pub mod pit;
pub mod power;
pub mod regs;
pub mod rtc;
pub mod serial;
pub mod shell;
pub mod signal;
pub mod string;
pub mod smp;
pub mod tss;
pub mod usermode;
pub mod vga;
pub mod vm;

/// The saved register state of an interrupted context, as the portable
/// kernel names it.  (Its fields are still the x86-64 ones: see README.)
pub use intr::IsrFrame as TrapFrame;
