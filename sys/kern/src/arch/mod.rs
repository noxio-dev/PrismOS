// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Architecture layer.
//
// Everything that depends on the CPU architecture or on the machine's
// platform (interrupt controller, timers, firmware conventions, boot
// console...) lives in one subdirectory per architecture:
//
//     arch/amd64/   x86-64 PC (the reference port)
//     arch/arm64/   (to be written -- see arch/README.md)
//
// This file only selects the port and re-exports it, so the portable part of
// the kernel names things `crate::arch::<module>::<item>` without ever
// spelling the architecture.  The list of what a port must provide is in
// arch/README.md; the short version is the set of modules below.
//
//   irq        interrupt masking:  IrqGuard, save_disable, restore, enable,
//              disable, enabled, wait (enable + sleep until an interrupt),
//              halt
//   cpu        CPU identification (`Cpu`), `relax` spin hint
//   trap       `TrapFrame` (the saved register state of an interrupted
//              context) and the IRQ/exception dispatch
//   mmu        page-table entry format and the root-pointer / TLB operations
//   ...        see arch/README.md for the complete contract
//
// A port is selected by the compilation target (`target_arch`), which Cargo
// sets from `build.target` (.cargo/config.toml) or `--target`.

#[cfg(target_arch = "x86_64")]
mod amd64;
#[cfg(target_arch = "x86_64")]
pub use amd64::*;

// The arm64 port goes in arch/arm64/mod.rs.  Until it exists, building for
// aarch64 stops here with "file not found for module `arm64`", which is the
// signal that the port is what is missing.
#[cfg(target_arch = "aarch64")]
mod arm64;
#[cfg(target_arch = "aarch64")]
pub use arm64::*;

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("PrismOS: unsupported target_arch (add a port under sys/kern/src/arch/)");
