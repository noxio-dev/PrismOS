// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Port-specific shell commands, arm64: none yet.  (The x86 port has `cpu`,
// `regs`, I/O ports, ACPI...; arm64 candidates are `cpu` from MIDR_EL1 and a
// system-register dump.)  The shell appends this table to its own.

use crate::shell::Cmd;

pub const COMMANDS: &[Cmd] = &[];
