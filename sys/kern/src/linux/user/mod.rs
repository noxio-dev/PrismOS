// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The system call implementations of the Linux layer, grouped the way
// Linux groups them (fs/read_write.c, kernel/exit.c, ...): fd.rs carries
// the descriptor family.  The plan's first batch is under way -- write
// today, read is the next number.  A new syscall joins the file its
// Linux counterpart lives in; never one file per number.

pub mod fd;
