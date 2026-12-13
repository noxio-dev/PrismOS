// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// What Linux keeps under fs/ that PrismOS needs: the executable formats
// (binfmt_*) and the namespace that puts the Linux system's file tree
// under one directory of the VFS.

pub mod binfmt_elf;
pub mod path;
