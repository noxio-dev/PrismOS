// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The Linux layer: the parts of Linux that PrismOS re-implements so that
// programs built for Linux can one day run here.
//
// Ground rules
//
//   * Same behaviour, our own code.  Everything below is written from the
//     System V / x86-64 ABI documents and from what Linux does as seen from
//     user space; no Linux source is copied (Linux is GPL-2.0-only, PrismOS
//     is GPL-3.0-or-later: the two cannot be mixed).
//   * The tree mirrors Linux's, so that a reader who knows one finds the
//     other:
//
//         linux/uapi/                include/uapi/linux/   what user space sees
//         linux/fs/binfmt_elf/       fs/binfmt_elf.c       the ELF loader
//         linux/fs/path.rs           fs/namespace.c        the path namespace
//
//     New subsystems get the directory their Linux counterpart has.
//   * The two environments keep separate file trees: the whole Linux
//     system lives under /usr/linux in PrismOS's VFS (linux/fs/path.rs's
//     ROOT), and that directory IS the root a Linux process means when it
//     says "/".  Paths cross the boundary only through the namespace's
//     two operations: a path the process hands the kernel resolves under
//     the Linux root (the loader's PT_INTERP today; every path-taking
//     syscall of the Linux table tomorrow), and what the layer shows the
//     process (AT_EXECFN today, getcwd tomorrow) drops the prefix again.
//     A Linux process's cwd stays inside the root (clamp_cwd), so its
//     relative paths resolve there too; ".." never climbs above it, like
//     a chroot(2).
//   * Numbers are Linux's: the errno values in uapi/errno.rs, the auxv keys
//     in uapi/elf.rs, the syscall table in syscall.rs.  PrismOS's own
//     system calls keep their own numbering.
//   * Each ABI keeps its own pair of loader + dispatcher + syscall
//     implementations (user/elf.rs + user/syscall.rs on the PrismOS
//     side).  They never call each other; what the two worlds share are
//     the kernel's base primitives -- the VFS, the memory manager, the
//     process table -- never another ABI's syscall layer.
//   * Pure logic (parsing, layout, byte images, path arithmetic) lives in
//     files that need nothing from the rest of the kernel, so the host
//     tests include them as they are (tests/linux_elf_host.rs).  Only the
//     glue that touches address spaces and the VFS is kernel-only.
//
// Status
//
//   The ELF loader is complete for what it covers (see fs/binfmt_elf/
//   mod.rs) and `execve` runs it: user/elf.rs picks the loader from the
//   ELF itself, a Linux program lands here (no compat handler, nothing
//   outside the kernel).  The namespace is in place (linux/fs/path.rs):
//   the Linux system lives under /usr/linux, PT_INTERP and AT_EXECFN
//   cross it, and a Linux process's cwd is clamped inside at exec.  The
//   syscall side serves the plan's first numbers -- write, and the two
//   exits -- through the dispatcher below.  A number outside the table
//   announces itself ("Syscall introuvable") and ends the program that
//   made it.

#![allow(dead_code)]

pub mod fs;
pub mod syscall;
pub mod uapi;
pub mod user;
