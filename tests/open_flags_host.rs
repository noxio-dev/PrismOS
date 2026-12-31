// SPDX-License-Identifier: GPL-3.0-or-later
//
// Host-side tests of the two POSIX open(2) flags gnulib's `fts` (so GNU
// `find`, `du`, `chmod -R`, ...) opens every directory with and that the
// kernel used to refuse with EINVAL (phase 4.4): O_PATH (= O_SEARCH in the
// port's abi-bits/fcntl.h) and O_NOFOLLOW, run against the real VFS on a
// real tmpfs.  The descriptor layer's side (the bits it lets through) is
// pinned by `intake_*` in the same file.
//
//   rustc --edition 2021 --test tests/open_flags_host.rs -o /tmp/open_flags_host \
//     && /tmp/open_flags_host --test-threads=1

#![allow(dead_code, unused_imports)]
extern crate alloc;

mod mem {
    pub mod filemap {
        // no file is mapped here
        pub fn invalidate_mount(_: u32) {}
        pub fn invalidate(_: u32, _: u64) {}
    }
}
mod hw {
    pub mod blk {
        #[derive(Debug)]
        pub enum BlkError {
            ReadOnly,
            Other,
        }
    }
}
#[path = "../sys/kern/src/fs/vfs.rs"]
pub mod vfs_impl;
#[path = "../sys/kern/src/fs/tmpfs.rs"]
pub mod tmpfs_impl;
#[path = "../sys/kern/src/user/open_flags_core.rs"]
mod open_flags;
mod fs {
    pub use super::tmpfs_impl as tmpfs;
    pub use super::vfs_impl as vfs;
}

use fs::vfs::*;
use std::cell::Cell;

thread_local! { static WHO: Cell<Cred> = Cell::new(Cred::ROOT); }
fn hook() -> Cred {
    WHO.with(|w| w.get())
}
fn as_user(uid: u32, gid: u32) {
    WHO.with(|w| w.set(Cred { uid, euid: uid, gid, egid: gid, groups: [0; MAX_GROUPS], ngroups: 0 }));
}
fn as_root() {
    WHO.with(|w| w.set(Cred::ROOT));
}

fn fresh() -> Vfs {
    set_cred_hook(hook);
    as_root();
    let mut v = Vfs::new();
    v.mount("/", Box::new(fs::tmpfs::TmpFs::new())).unwrap();
    v
}

fn open_close(v: &mut Vfs, path: &str, flags: u32) -> FsResult<()> {
    match v.open_desc(path, flags)? {
        Opened::File(fd) => v.close(fd).map(|_| ()),
        Opened::Dev(_) | Opened::Fifo(..) => Ok(()),
    }
}

// ------------------------------------------------------------- O_PATH

#[test]
fn o_path_needs_no_access_mode() {
    // O_SEARCH is O_PATH alone: access bits 0, which the VFS used to call invalid.
    let mut v = fresh();
    v.mkdir("/d", 0o755).unwrap();
    assert_eq!(open_close(&mut v, "/d", O_DIRECTORY), Err(FsError::Invalid), "no mode, no O_PATH: still invalid");
    assert_eq!(open_close(&mut v, "/d", O_PATH | O_DIRECTORY), Ok(()));
}

#[test]
fn o_path_directory_opens_with_search_only() {
    // The gnulib `fts` case: a directory we may search (x) but not read (r).
    let mut v = fresh();
    v.mkdir("/d", 0o711).unwrap();
    v.chown("/d", true, Some(1000), Some(1000)).unwrap();
    as_user(2000, 2000);
    assert_eq!(open_close(&mut v, "/d", O_READ | O_DIRECTORY), Err(FsError::Access), "a read open needs r");
    assert_eq!(open_close(&mut v, "/d", O_PATH | O_DIRECTORY), Ok(()), "O_PATH needs no r");
}

#[test]
fn o_path_still_walks_through_directories_it_may_not_search() {
    let mut v = fresh();
    v.mkdir("/d", 0o700).unwrap();
    v.mkdir("/d/e", 0o755).unwrap();
    v.chown("/d", true, Some(1000), Some(1000)).unwrap();
    as_user(2000, 2000);
    assert_eq!(open_close(&mut v, "/d/e", O_PATH | O_DIRECTORY), Err(FsError::Access));
}

#[test]
fn o_path_ignores_the_other_access_flags() {
    // Linux: with O_PATH everything but O_CLOEXEC / O_DIRECTORY / O_NOFOLLOW is ignored.
    let mut v = fresh();
    v.mkdir("/d", 0o755).unwrap();
    assert_eq!(open_close(&mut v, "/d", O_PATH | O_WRITE | O_TRUNC | O_CREATE | O_DIRECTORY), Ok(()));
    assert_eq!(open_close(&mut v, "/nope", O_PATH | O_CREATE), Err(FsError::NotFound), "no create through O_PATH");
}

#[test]
fn o_path_with_o_directory_on_a_file_is_enotdir() {
    let mut v = fresh();
    v.write_file("/f", b"x").unwrap();
    assert_eq!(open_close(&mut v, "/f", O_PATH | O_DIRECTORY), Err(FsError::NotDir));
    assert_eq!(open_close(&mut v, "/f", O_PATH), Ok(()), "a plain file is fine without O_DIRECTORY");
}

#[test]
fn o_path_description_does_not_open_for_write() {
    let mut v = fresh();
    v.write_file("/f", b"x").unwrap();
    let Opened::File(fd) = v.open_desc("/f", O_PATH | O_WRITE).unwrap() else { panic!("not a file") };
    assert_eq!(v.write(fd, b"y"), Err(FsError::BadFd), "an O_PATH description is never writable");
    v.close(fd).unwrap();
}

// ---------------------------------------------------------- O_NOFOLLOW

#[test]
fn o_nofollow_refuses_a_final_symlink() {
    let mut v = fresh();
    v.write_file("/f", b"x").unwrap();
    v.symlink("/f", "/l").unwrap();
    assert_eq!(open_close(&mut v, "/l", O_READ), Ok(()), "followed by default");
    assert_eq!(open_close(&mut v, "/l", O_READ | O_NOFOLLOW), Err(FsError::Loop), "ELOOP, like Linux");
}

#[test]
fn o_nofollow_only_looks_at_the_last_component() {
    let mut v = fresh();
    v.mkdir("/real", 0o755).unwrap();
    v.write_file("/real/f", b"x").unwrap();
    v.symlink("/real", "/link").unwrap();
    assert_eq!(open_close(&mut v, "/link/f", O_READ | O_NOFOLLOW), Ok(()), "a symlinked directory on the way is followed");
}

#[test]
fn o_nofollow_on_a_directory_symlink_with_o_directory_is_enotdir() {
    // Linux: O_DIRECTORY | O_NOFOLLOW on a symlink answers ENOTDIR, not ELOOP.
    let mut v = fresh();
    v.mkdir("/real", 0o755).unwrap();
    v.symlink("/real", "/link").unwrap();
    assert_eq!(open_close(&mut v, "/link", O_READ | O_DIRECTORY | O_NOFOLLOW), Err(FsError::NotDir));
    assert_eq!(open_close(&mut v, "/real", O_READ | O_DIRECTORY | O_NOFOLLOW), Ok(()));
}

#[test]
fn o_nofollow_with_o_path_on_a_symlink_opens_the_link_itself() {
    // Linux: O_PATH | O_NOFOLLOW yields a descriptor for the link, no ELOOP.
    let mut v = fresh();
    v.write_file("/f", b"x").unwrap();
    v.symlink("/f", "/l").unwrap();
    assert_eq!(open_close(&mut v, "/l", O_PATH | O_NOFOLLOW), Ok(()));
}

// ------------------------------------------- the descriptor layer's intake

use open_flags::{intake, Intake};

const KERNEL_BITS: u32 = O_READ | O_WRITE | O_CREATE | O_TRUNC | O_APPEND | O_EXCL | O_NONBLOCK | O_CLOEXEC | O_DIRECTORY;

#[test]
fn intake_passes_the_kernels_own_bits_untouched() {
    assert_eq!(intake(KERNEL_BITS as u64, KERNEL_BITS), Ok(Intake { bits: KERNEL_BITS }));
    assert_eq!(intake(0, KERNEL_BITS), Ok(Intake { bits: 0 }));
}

#[test]
fn intake_accepts_what_gnulib_fts_opens_directories_with() {
    // diropen(): O_SEARCH | O_CLOEXEC | O_DIRECTORY | O_NOCTTY | O_NONBLOCK, then O_NOFOLLOW.
    let fts = (O_PATH | O_CLOEXEC | O_DIRECTORY | open_flags::O_NOCTTY | O_NONBLOCK | O_NOFOLLOW) as u64;
    let known = KERNEL_BITS | O_NOFOLLOW | O_PATH;
    let got = intake(fts, known).expect("the fts open must not be refused");
    assert_eq!(got.bits, O_PATH | O_CLOEXEC | O_DIRECTORY | O_NONBLOCK | O_NOFOLLOW, "O_NOCTTY is a no-op, dropped");
}

#[test]
fn intake_drops_the_harmless_no_ops() {
    let known = KERNEL_BITS | O_NOFOLLOW | O_PATH;
    let noise = (open_flags::O_NOCTTY | open_flags::O_LARGEFILE | open_flags::O_NOATIME) as u64;
    assert_eq!(intake(noise | O_READ as u64, known), Ok(Intake { bits: O_READ }));
}

#[test]
fn intake_still_refuses_what_it_cannot_honour() {
    let known = KERNEL_BITS | O_NOFOLLOW | O_PATH;
    for bit in [0x200u64 /* O_SYNC */, 0x800 /* O_DIRECT */, 0x20000 /* O_TMPFILE */, 0x40000 /* O_DSYNC */, 1 << 40] {
        assert_eq!(intake(bit | O_READ as u64, known), Err(-open_flags::EINVAL), "bit {bit:#x}");
    }
}
