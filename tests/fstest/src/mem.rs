// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The kernel's file page cache (mem/filemap.rs) has no pages here: the VFS
// only tells it what changed.
pub mod filemap {
    pub fn invalidate(_mount: u32, _ino: u64) {}
    pub fn invalidate_mount(_mount: u32) {}
}
