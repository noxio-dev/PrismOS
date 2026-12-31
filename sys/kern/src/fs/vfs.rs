// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Virtual file system layer (phase 1.4).
//
//  * `FileSystem` is the trait a concrete file system (ext4.rs) implements.
//    It works on inode numbers: no paths, no mount points.
//  * `Vfs` owns the mount table and the open-file table, resolves paths
//    (mount point crossing, symlinks, `.`/`..`) and exposes a path-based API
//    plus a small descriptor API (open/read/write/seek/close) that the
//    syscall layer sits on (phase 2.6: user/fd.rs puts the per-process
//    descriptor tables in front of it).
//
//  * device nodes (phase 2.6): a `FileType::Dev(id)` entry is what devfs
//    (fs/devfs.rs) answers `stat` with.  `open_desc` maps one to
//    `Opened::Dev(id)` -- the caller (the descriptor layer) owns its I/O,
//    the VFS never reads or writes a device.
//
// Like blk.rs this file has no dependency on the rest of the kernel (only on
// `alloc` and `core`), so it is built and tested on the host as well.  The
// one hook towards the kernel is the wall clock, see `set_clock`.

#![allow(dead_code)]

use crate::hw::blk::BlkError;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

// ------------------------------------------------------------------ errors

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    NotFound,
    Exists,
    NotDir,
    IsDir,
    NotEmpty,
    NoSpace,
    Io,
    ReadOnly,
    Invalid,
    NameTooLong,
    Unsupported,
    Corrupt,
    Busy,
    TooManyLinks,
    Loop,
    BadFd,
    CrossDevice,
    TooBig,
    /// EACCES: the mode bits deny the access (phase 3.5.4).
    Access,
    /// EPERM: the operation needs ownership or root (chmod, chown...).
    NotPermitted,
}

impl FsError {
    pub fn as_str(self) -> &'static str {
        match self {
            FsError::NotFound => "no such file or directory",
            FsError::Exists => "file exists",
            FsError::NotDir => "not a directory",
            FsError::IsDir => "is a directory",
            FsError::NotEmpty => "directory not empty",
            FsError::NoSpace => "no space left on device",
            FsError::Io => "input/output error",
            FsError::ReadOnly => "read-only file system",
            FsError::Invalid => "invalid argument",
            FsError::NameTooLong => "file name too long",
            FsError::Unsupported => "operation not supported",
            FsError::Corrupt => "file system is corrupted",
            FsError::Busy => "device or resource busy",
            FsError::TooManyLinks => "too many links",
            FsError::Loop => "too many levels of symbolic links",
            FsError::BadFd => "bad file descriptor",
            FsError::CrossDevice => "cross-device link",
            FsError::TooBig => "file too large",
            FsError::Access => "permission denied",
            FsError::NotPermitted => "operation not permitted",
        }
    }
}

impl From<BlkError> for FsError {
    fn from(e: BlkError) -> FsError {
        match e {
            BlkError::ReadOnly => FsError::ReadOnly,
            _ => FsError::Io,
        }
    }
}

pub type FsResult<T> = Result<T, FsError>;

// ------------------------------------------------- credentials (phase 3.5.4)

/// Who is asking: the identity the permission checks run against.  The
/// process layer installs a hook that answers for the current process; with
/// no hook (early boot, kernel threads) every caller is root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cred {
    /// Real ids (access(2) checks against these) and effective ids (everything else).
    pub uid: u32,
    pub euid: u32,
    pub gid: u32,
    pub egid: u32,
    pub groups: [u32; MAX_GROUPS],
    pub ngroups: u8,
}

pub const MAX_GROUPS: usize = 16;

impl Cred {
    pub const ROOT: Cred = Cred { uid: 0, euid: 0, gid: 0, egid: 0, groups: [0; MAX_GROUPS], ngroups: 0 };

    pub fn in_group(&self, g: u32) -> bool {
        g == self.egid || self.groups[..self.ngroups as usize].contains(&g)
    }
}

static CRED_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Install the "who is the current process" source (user/process.rs).
pub fn set_cred_hook(f: fn() -> Cred) {
    CRED_HOOK.store(f as usize, Ordering::Relaxed);
}

static ROOT_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Install the "what is the current process's chroot" source.
pub fn set_root_hook(f: fn() -> Option<String>) {
    ROOT_HOOK.store(f as usize, Ordering::Relaxed);
}

fn proc_root() -> Option<String> {
    let p = ROOT_HOOK.load(Ordering::Relaxed);
    if p == 0 {
        return None;
    }
    // SAFETY: only `set_root_hook` writes this, always with a valid `fn() -> Option<String>`.
    let f: fn() -> Option<String> = unsafe { core::mem::transmute::<usize, fn() -> Option<String>>(p) };
    f()
}

/// The caller's credentials.
pub fn cred() -> Cred {
    let p = CRED_HOOK.load(Ordering::Relaxed);
    if p == 0 {
        return Cred::ROOT;
    }
    // SAFETY: only `set_cred_hook` writes this, always with a valid `fn() -> Cred`.
    let f: fn() -> Cred = unsafe { core::mem::transmute::<usize, fn() -> Cred>(p) };
    f()
}

// ------------------------------------------------------------ page frames
//
// A tmpfs keeps its file data in whole 4 KiB frames (so a file page can be
// mapped MAP_SHARED into several address spaces).  The VFS knows nothing of
// the kernel's allocator: the kernel installs the three operations below at
// boot (`fsys::init`), and the host tests (which build this file and
// tmpfs.rs unchanged) fall back to leaked heap pages.  A frame is an opaque
// non-zero id: the physical address in the kernel, the pointer on the host.

pub const FRAME_SIZE: usize = 4096;

#[derive(Clone, Copy)]
pub struct PageOps {
    /// A zeroed frame, None when memory is out.
    pub alloc: fn() -> Option<u64>,
    /// The file lets go of a frame (a mapping may still hold it).
    pub free: fn(u64),
    /// The kernel-visible address of a frame's bytes.
    pub ptr: fn(u64) -> *mut u8,
}

static PAGE_ALLOC: AtomicUsize = AtomicUsize::new(0);
static PAGE_FREE: AtomicUsize = AtomicUsize::new(0);
static PAGE_PTR: AtomicUsize = AtomicUsize::new(0);

/// Install the frame source (kernel boot).
pub fn set_page_ops(ops: PageOps) {
    PAGE_ALLOC.store(ops.alloc as usize, Ordering::Relaxed);
    PAGE_FREE.store(ops.free as usize, Ordering::Relaxed);
    PAGE_PTR.store(ops.ptr as usize, Ordering::Relaxed);
}

#[repr(C, align(4096))]
struct HostPage([u8; FRAME_SIZE]);

/// A zeroed frame for file data.
pub fn page_alloc() -> Option<u64> {
    let p = PAGE_ALLOC.load(Ordering::Relaxed);
    if p == 0 {
        let b = Box::new(HostPage([0; FRAME_SIZE]));
        return Some(Box::into_raw(b) as u64);
    }
    // SAFETY: only `set_page_ops` writes this, always with a valid `fn() -> Option<u64>`.
    let f: fn() -> Option<u64> = unsafe { core::mem::transmute::<usize, fn() -> Option<u64>>(p) };
    f()
}

/// Give a frame back (the mapping holders, if any, keep it alive).
pub fn page_free(id: u64) {
    let p = PAGE_FREE.load(Ordering::Relaxed);
    if p == 0 {
        // SAFETY: host fallback: `id` came from `page_alloc`'s Box::into_raw.
        drop(unsafe { Box::from_raw(id as *mut HostPage) });
        return;
    }
    // SAFETY: only `set_page_ops` writes this, always with a valid `fn(u64)`.
    let f: fn(u64) = unsafe { core::mem::transmute::<usize, fn(u64)>(p) };
    f(id)
}

/// The bytes of a frame.
pub fn page_ptr(id: u64) -> *mut u8 {
    let p = PAGE_PTR.load(Ordering::Relaxed);
    if p == 0 {
        return id as *mut u8;
    }
    // SAFETY: only `set_page_ops` writes this, always with a valid `fn(u64) -> *mut u8`.
    let f: fn(u64) -> *mut u8 = unsafe { core::mem::transmute::<usize, fn(u64) -> *mut u8>(p) };
    f(id)
}

pub const R_OK: u8 = 4;
pub const W_OK: u8 = 2;
pub const X_OK: u8 = 1;

/// May `c` do `want` (a mask of R_OK / W_OK / X_OK) to the file `st`?  The
/// owner class, else the group class, else "other" -- the first that
/// matches decides, even when a later class would allow more.  Root passes
/// everything except execute on a file with no execute bit at all.
/// `real` selects the real ids (access(2)) instead of the effective ones.
pub fn permits(st: &Stat, c: &Cred, want: u8, real: bool) -> bool {
    let (uid, gid_ok) = if real {
        (c.uid, st.gid == c.gid || c.groups[..c.ngroups as usize].contains(&st.gid))
    } else {
        (c.euid, c.in_group(st.gid))
    };
    if uid == 0 {
        if want & X_OK != 0 && st.ftype != FileType::Dir && st.mode & 0o111 == 0 {
            return false;
        }
        return true;
    }
    let bits = if st.uid == uid {
        (st.mode >> 6) & 7
    } else if gid_ok {
        (st.mode >> 3) & 7
    } else {
        st.mode & 7
    } as u8;
    bits & want == want
}

// ------------------------------------------------------------------- clock

static CLOCK: AtomicUsize = AtomicUsize::new(0);

/// Install the wall-clock source (seconds since the Unix epoch).  Used for
/// the timestamps written to inodes; without it they are all 0.
pub fn set_clock(f: fn() -> u32) {
    CLOCK.store(f as usize, Ordering::Relaxed);
}

pub fn now() -> u32 {
    let p = CLOCK.load(Ordering::Relaxed);
    if p == 0 {
        return 0;
    }
    // SAFETY: only `set_clock` writes this, always with a valid `fn() -> u32`.
    let f: fn() -> u32 = unsafe { core::mem::transmute::<usize, fn() -> u32>(p) };
    f()
}

// ----------------------------------------------------- change notification

const IN_ACCESS: u32 = 0x1;
const IN_MODIFY: u32 = 0x2;
const IN_ATTRIB: u32 = 0x4;
const IN_CLOSE_WRITE: u32 = 0x8;
const IN_CLOSE_NOWRITE: u32 = 0x10;
const IN_OPEN: u32 = 0x20;
const IN_MOVED_FROM: u32 = 0x40;
const IN_MOVED_TO: u32 = 0x80;
const IN_CREATE: u32 = 0x100;
const IN_DELETE: u32 = 0x200;
const IN_DELETE_SELF: u32 = 0x400;
const IN_MOVE_SELF: u32 = 0x800;
const IN_UNMOUNT: u32 = 0x2000;
const IN_ISDIR: u32 = 0x4000_0000;

/// utimensat tells which of the two times it set.
fn times_mask(atime: Option<u64>, mtime: Option<u64>) -> u32 {
    match (atime, mtime) {
        (Some(_), None) => IN_ACCESS,
        (None, Some(_)) => IN_MODIFY,
        _ => IN_ATTRIB,
    }
}

/// What inotify hears of (user/fd/inotify.rs): something happened to the
/// inode `key`, or to its entry `name` when it is a directory and `name` is
/// not empty.
pub struct Change<'a> {
    pub key: (u32, u64),
    pub mask: u32,
    pub cookie: u32,
    pub name: &'a str,
}

static CHANGE_HOOK: AtomicUsize = AtomicUsize::new(0);
static COOKIE: AtomicUsize = AtomicUsize::new(0);

/// Install the listener, or take it away: without one nothing is computed.
/// It runs in the middle of a VFS call and must not call back into the VFS.
pub fn set_change_hook(f: Option<fn(&Change)>) {
    CHANGE_HOOK.store(f.map_or(0, |f| f as usize), Ordering::Relaxed);
}

fn watched() -> bool {
    CHANGE_HOOK.load(Ordering::Relaxed) != 0
}

fn announce(key: (u32, u64), mask: u32, cookie: u32, name: &str) {
    let p = CHANGE_HOOK.load(Ordering::Relaxed);
    if p != 0 {
        // SAFETY: only `set_change_hook` writes this, always with a valid `fn(&Change)`.
        let f: fn(&Change) = unsafe { core::mem::transmute::<usize, fn(&Change)>(p) };
        f(&Change { key, mask, cookie, name });
    }
}

/// Where a file was found: its directory's inode and its name there.  None
/// for the root of a mount.
type Entry = Option<(u64, String)>;

// ------------------------------------------------------------------- types

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileType {
    Regular,
    Dir,
    Symlink,
    /// A device node (phase 2.6): the number is the device id (1 = console,
    /// 2 = null, 3 = zero, see fs/devfs.rs).  Only devfs produces these.
    Dev(u32),
    /// A named pipe.
    Fifo,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Stat {
    /// The mounted file system (st_dev): `Vfs` fills it in, a driver leaves 0.
    /// Inode numbers alone repeat, the root of every ext4 is inode 2.
    pub dev: u32,
    pub ino: u64,
    pub ftype: FileType,
    /// Permission bits (the low 12 bits of the mode).
    pub mode: u16,
    pub size: u64,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub atime: u32,
    pub mtime: u32,
    pub ctime: u32,
    /// Size on disk in 512-byte units.
    pub blocks: u64,
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub ino: u64,
    pub ftype: FileType,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StatFs {
    pub block_size: u32,
    pub blocks: u64,
    pub free_blocks: u64,
    pub files: u64,
    pub free_files: u64,
    pub name_max: u32,
}

/// What a concrete file system provides.  All operations address inodes;
/// the mutating ones default to `ReadOnly` so a read-only driver only has to
/// implement the first half.
pub trait FileSystem {
    fn fs_name(&self) -> &'static str;
    fn root(&self) -> u64;
    fn read_only(&self) -> bool;
    /// May the kernel keep this file system's file pages in RAM
    /// (mem/filemap.rs)?  Only when every change to them goes through `Vfs`.
    fn cacheable(&self) -> bool {
        false
    }
    fn statfs(&mut self) -> FsResult<StatFs>;

    fn stat(&mut self, ino: u64) -> FsResult<Stat>;
    fn lookup(&mut self, dir: u64, name: &str) -> FsResult<u64>;
    fn readdir(&mut self, dir: u64) -> FsResult<Vec<DirEntry>>;
    fn read(&mut self, ino: u64, off: u64, buf: &mut [u8]) -> FsResult<usize>;
    fn readlink(&mut self, ino: u64) -> FsResult<String>;

    fn write(&mut self, _ino: u64, _off: u64, _data: &[u8]) -> FsResult<usize> {
        Err(FsError::ReadOnly)
    }
    fn truncate(&mut self, _ino: u64, _size: u64) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    fn create(&mut self, _dir: u64, _name: &str, _mode: u16) -> FsResult<u64> {
        Err(FsError::ReadOnly)
    }
    /// Make a named pipe: a node without data (its type is `Fifo`).
    fn mkfifo(&mut self, _dir: u64, _name: &str, _mode: u16) -> FsResult<u64> {
        Err(FsError::Unsupported)
    }
    fn mkdir(&mut self, _dir: u64, _name: &str, _mode: u16) -> FsResult<u64> {
        Err(FsError::ReadOnly)
    }
    fn symlink(&mut self, _dir: u64, _name: &str, _target: &str) -> FsResult<u64> {
        Err(FsError::ReadOnly)
    }
    fn link(&mut self, _dir: u64, _name: &str, _ino: u64) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    fn unlink(&mut self, _dir: u64, _name: &str) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    fn rmdir(&mut self, _dir: u64, _name: &str) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    fn rename(&mut self, _odir: u64, _oname: &str, _ndir: u64, _nname: &str) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    fn chmod(&mut self, _ino: u64, _mode: u16) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    /// chown's payload (phase 3.5.3): set the owner and / or the group
    /// (`None` keeps the field).
    fn chown(&mut self, _ino: u64, _uid: Option<u32>, _gid: Option<u32>) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    /// utimensat's payload (phase 3.4): set atime / mtime.  `None` keeps
    /// the time (UTIME_OMIT), `Some(t)` sets it to that second -- the inode
    /// times are second-granular, a nanosecond tail is not stored.  The
    /// sentinel resolution (UTIME_NOW / UTIME_OMIT, a NULL `times`) is the
    /// syscall layer's, before the walk.
    fn utimens(&mut self, _ino: u64, _atime: Option<u64>, _mtime: Option<u64>) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    /// fallocate-style preallocation: allocate unwritten blocks for
    /// [start, start+len) without writing data; the file size grows past
    /// EOF unless `keep_size` (phase 1.5).
    fn fallocate(&mut self, _ino: u64, _start: u64, _len: u64, _keep_size: bool) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }
    /// `write` whose commit may wait for `commit_pending` (or for the next
    /// operation that commits): a crash in between loses it, never the
    /// consistency of the volume.
    fn write_behind(&mut self, ino: u64, off: u64, data: &[u8]) -> FsResult<usize> {
        self.write(ino, off, data)
    }
    /// Commit what `write_behind` left pending.
    fn commit_pending(&mut self) -> FsResult<()> {
        Ok(())
    }
    /// Push every pending change to the device.
    fn sync(&mut self) -> FsResult<()> {
        Ok(())
    }
    /// The VFS opened a descriptor on `ino` (phase 2.2 for Xorg): a file
    /// system that can keep an unlinked inode alive (tmpfs, ext4) counts them.
    fn open_ref(&mut self, _ino: u64) {}
    /// That descriptor is gone: the last one lets an unlinked inode die.
    fn close_ref(&mut self, _ino: u64) {}
    /// The frame holding page `index` of file `ino`, allocated (zeroed) if
    /// the page was a hole -- what a MAP_SHARED mapping maps.  Only a file
    /// system whose data lives in RAM frames can answer; the rest says
    /// `Unsupported` (no page cache to share through).
    fn page_frame(&mut self, _ino: u64, _index: u64) -> FsResult<u64> {
        Err(FsError::Unsupported)
    }
}

// -------------------------------------------------------------------- paths

pub const MAX_SYMLINKS: u32 = 8;
pub const NAME_MAX: usize = 255;
pub const PATH_MAX: usize = 4096;

/// Make `path` absolute (relative to `cwd`) and remove `.`, `..` and
/// repeated slashes.  `..` at the root stays at the root.
pub fn normalize(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let start: &str = if path.starts_with('/') { "" } else { cwd };
    for src in [start, path] {
        for c in src.split('/') {
            match c {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                _ => parts.push(c),
            }
        }
    }
    let mut out = String::new();
    for c in &parts {
        out.push('/');
        out.push_str(c);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

/// `normalize` for a process whose "/" is the directory `root` (chroot): an
/// absolute path starts at `root`, and `..` never climbs above it.  A `cwd`
/// outside of `root` resolves in the real tree, as on Linux.
pub fn normalize_in(root: &str, cwd: &str, path: &str) -> String {
    let below = match cwd.strip_prefix(root) {
        Some(r) if r.is_empty() || r.starts_with('/') => r,
        _ if path.starts_with('/') => "",
        _ => return normalize(cwd, path),
    };
    let inner = normalize(below, path);
    let mut out = String::from(root);
    if inner != "/" {
        out.push_str(&inner);
    }
    out
}

/// Split a normalized absolute path into (parent, leaf).  The root has no
/// leaf.
pub fn split_parent(path: &str) -> Option<(&str, &str)> {
    if path == "/" {
        return None;
    }
    let i = path.rfind('/')?;
    let parent = if i == 0 { "/" } else { &path[..i] };
    Some((parent, &path[i + 1..]))
}

fn join(base: &str, name: &str) -> String {
    let mut s = String::from(base);
    if !s.ends_with('/') {
        s.push('/');
    }
    s.push_str(name);
    s
}

// ---------------------------------------------------------------- open files

pub const O_READ: u32 = 1;
pub const O_WRITE: u32 = 2;
pub const O_CREATE: u32 = 4;
pub const O_TRUNC: u32 = 8;
pub const O_APPEND: u32 = 16;
pub const O_EXCL: u32 = 32;
/// Non-blocking I/O on the description (phase 3.1): a pipe / console read
/// with nothing pending answers -EAGAIN at once instead of parking, a full
/// pipe write ditto.  Description-level (shared by dup / fork).
pub const O_NONBLOCK: u32 = 64;
/// Close-on-exec (phase 3.1): an fd-*number* property (kept by the
/// descriptor layer's table, never here) -- `execve` closes the marked
/// numbers, dup / dup2 clear it on their new number.
pub const O_CLOEXEC: u32 = 128;
/// O_DIRECTORY, at the value this port's abi-bits/fcntl.h has always spelled
/// it (0x2000, so mlibc passes it straight through): the open fails with
/// ENOTDIR unless the path is a directory.  A request-time check -- never
/// stored on the description.
pub const O_DIRECTORY: u32 = 0x2000;
/// O_NOFOLLOW (0x4000, abi-bits/fcntl.h's value): a final symlink is not
/// followed -- ELOOP (phase 4.4; gnulib's `fts` opens directories with it).
/// A request-time check, never stored on the VFS description.
pub const O_NOFOLLOW: u32 = 0x4000;
/// O_PATH (0x10000, abi-bits/fcntl.h's; O_SEARCH and O_EXEC are the same
/// bit): a path-only description.  Like Linux every other flag but
/// O_DIRECTORY / O_NOFOLLOW is ignored and no permission on the file itself
/// is checked (only search permission on the way there).  Deviation: the VFS
/// slot is stored read-only, so it is the descriptor layer (no O_READ on its
/// description) that turns read / write into EBADF.
pub const O_PATH: u32 = 0x10000;

#[derive(Clone, Copy, Debug)]
pub enum Whence {
    Set(u64),
    Cur(i64),
    End(i64),
}

/// What `open_desc` hands back (phase 2.6): a slot in the open-file table,
/// or a device node the caller serves itself (its I/O never goes through
/// this table -- see fs/devfs.rs and user/fd.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    File(usize),
    Dev(u32),
    /// A named pipe: the mount id and inode that identify it.
    Fifo(u32, u64),
}

struct OpenFile {
    mount: u32,
    ino: u64,
    off: u64,
    flags: u32,
    is_dir: bool,
    path_only: bool,
    /// For the watches on its directory; None once it is unlinked.
    entry: Entry,
    /// Its last name is gone: the inode goes with the last close.
    orphan: bool,
    /// A directory's entries as they were when it was read from the start: a
    /// program may delete what it reads, and no other entry must be skipped.
    entries: Option<Rc<Vec<DirEntry>>>,
}

struct Mount {
    id: u32,
    path: String,
    fs: Box<dyn FileSystem>,
}

#[derive(Clone, Debug)]
pub struct MountInfo {
    pub path: String,
    pub fs_name: &'static str,
    pub read_only: bool,
}

/// A resolved file (mount + inode) that survives across calls; see `Vfs::file_ref`.
#[derive(Clone, Copy)]
pub struct FileRef {
    mount: u32,
    ino: u64,
}

impl FileRef {
    /// What identifies the file: mount id and inode.
    pub fn key(&self) -> (u32, u64) {
        (self.mount, self.ino)
    }
}

pub struct Vfs {
    mounts: Vec<Mount>,
    files: Vec<Option<OpenFile>>,
    next_id: u32,
    /// Mode a file created by `open(O_CREATE)` gets (the syscall carries no
    /// mode: the process layer sets 0o666 & !umask before the call).
    pub create_mode: u16,
}

impl Vfs {
    pub const fn new() -> Vfs {
        Vfs { mounts: Vec::new(), files: Vec::new(), next_id: 1, create_mode: 0o644 }
    }

    // ------------------------------------------------------------- mounts

    pub fn mounts(&self) -> Vec<MountInfo> {
        self.mounts
            .iter()
            .map(|m| MountInfo { path: m.path.clone(), fs_name: m.fs.fs_name(), read_only: m.fs.read_only() })
            .collect()
    }

    /// The mount `path` sits on (its name / read-only state) -- what a
    /// `statfs` of the path reports (phase 3.3).
    pub fn mount_of(&self, path: &str) -> Option<MountInfo> {
        self.mount_for(path).map(|i| MountInfo {
            path: self.mounts[i].path.clone(),
            fs_name: self.mounts[i].fs.fs_name(),
            read_only: self.mounts[i].fs.read_only(),
        })
    }

    pub fn is_mounted(&self) -> bool {
        !self.mounts.is_empty()
    }

    fn mount_for(&self, path: &str) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, m) in self.mounts.iter().enumerate() {
            let p = m.path.as_str();
            let hit = p == "/" || path == p || (path.starts_with(p) && path.as_bytes().get(p.len()) == Some(&b'/'));
            if hit && best.map_or(true, |b| self.mounts[b].path.len() < p.len()) {
                best = Some(i);
            }
        }
        best
    }

    fn is_mountpoint(&self, abs: &str) -> bool {
        self.mounts.iter().any(|m| m.path == abs)
    }

    /// Mount `fs` at `path`.  The first mount must be "/"; later ones need
    /// an existing directory that is not already a mount point.
    pub fn mount(&mut self, path: &str, fs: Box<dyn FileSystem>) -> FsResult<()> {
        let path = normalize("/", path);
        if self.mounts.is_empty() {
            if path != "/" {
                return Err(FsError::NotFound);
            }
        } else {
            if self.is_mountpoint(&path) {
                return Err(FsError::Busy);
            }
            let st = self.stat(&path)?;
            if st.ftype != FileType::Dir {
                return Err(FsError::NotDir);
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.mounts.push(Mount { id, path, fs });
        Ok(())
    }

    /// Flush and detach the file system mounted at `path`.
    pub fn umount(&mut self, path: &str) -> FsResult<()> {
        let path = normalize("/", path);
        let Some(i) = self.mounts.iter().position(|m| m.path == path) else {
            return Err(FsError::Invalid);
        };
        let id = self.mounts[i].id;
        if self.files.iter().flatten().any(|f| f.mount == id) {
            return Err(FsError::Busy);
        }
        // Nothing else may be mounted below it.
        let below = |p: &str| p != path && (path == "/" || (p.starts_with(path.as_str()) && p.as_bytes().get(path.len()) == Some(&b'/')));
        if self.mounts.iter().any(|m| below(&m.path)) {
            return Err(FsError::Busy);
        }
        self.mounts[i].fs.sync()?;
        self.mounts.remove(i);
        crate::mem::filemap::invalidate_mount(id);
        announce((id, 0), IN_UNMOUNT, 0, ""); // every inode of it
        Ok(())
    }

    pub fn sync_all(&mut self) -> FsResult<()> {
        let mut res = Ok(());
        for m in self.mounts.iter_mut() {
            if let Err(e) = m.fs.sync() {
                res = Err(e);
            }
        }
        res
    }

    // ------------------------------------------------------- resolution

    /// Resolve an absolute normalized path to (mount index, inode).
    fn walk(&mut self, path: &str, follow_last: bool) -> FsResult<(usize, u64)> {
        self.walk_full(path, follow_last).map(|(mi, ino, _, _)| (mi, ino))
    }

    /// The path of `path` with every symlink resolved.
    pub fn real_path(&mut self, path: &str) -> FsResult<String> {
        self.walk_full(path, true).map(|(_, _, p, _)| p)
    }

    /// `walk`, plus the entry it ended on.
    fn walk_entry(&mut self, path: &str, follow_last: bool) -> FsResult<(usize, u64, Entry)> {
        self.walk_full(path, follow_last).map(|(mi, ino, p, dir)| {
            let entry = dir.and_then(|d| split_parent(&p).map(|(_, leaf)| (d, String::from(leaf))));
            (mi, ino, entry)
        })
    }

    /// `walk`, plus the resolved path itself and the directory it is in
    /// (None for the root of a mount).
    fn walk_full(&mut self, path: &str, follow_last: bool) -> FsResult<(usize, u64, String, Option<u64>)> {
        let mut path = String::from(path);
        let mut depth = 0u32;
        let who = cred();
        let root = who.euid == 0;
        'restart: loop {
            let mi = self.mount_for(&path).ok_or(FsError::NotFound)?;
            let mp = self.mounts[mi].path.clone();
            let rest = if mp == "/" { &path[1..] } else { &path[mp.len()..] };
            let comps: Vec<String> = rest.split('/').filter(|s| !s.is_empty()).map(String::from).collect();
            let mut ino = self.mounts[mi].fs.root();
            let mut consumed = mp;
            let mut dir = None;
            for (i, c) in comps.iter().enumerate() {
                if c.len() > NAME_MAX {
                    return Err(FsError::NameTooLong);
                }
                let last = i + 1 == comps.len();
                let fs = &mut self.mounts[mi].fs;
                if !root {
                    // Search permission on every directory we pass through.
                    let ds = fs.stat(ino)?;
                    if ds.ftype == FileType::Dir && !permits(&ds, &who, X_OK, false) {
                        return Err(FsError::Access);
                    }
                }
                let child = fs.lookup(ino, c)?;
                let st = fs.stat(child)?;
                if st.ftype == FileType::Symlink && (!last || follow_last) {
                    depth += 1;
                    if depth > MAX_SYMLINKS {
                        return Err(FsError::Loop);
                    }
                    let target = fs.readlink(child)?;
                    let mut np = target;
                    for r in &comps[i + 1..] {
                        np = join(&np, r);
                    }
                    path = match proc_root() {
                        Some(jail) => normalize_in(&jail, &consumed, &np),
                        None => normalize(&consumed, &np),
                    };
                    continue 'restart;
                }
                consumed = join(&consumed, c);
                dir = Some(ino);
                ino = child;
            }
            return Ok((mi, ino, consumed, dir));
        }
    }

    /// Resolve the parent directory of `abs` (following symlinks) and return
    /// (mount index, directory inode, leaf name).
    fn walk_parent(&mut self, abs: &str) -> FsResult<(usize, u64, String)> {
        let (parent, leaf) = split_parent(abs).ok_or(FsError::Invalid)?;
        if leaf.len() > NAME_MAX {
            return Err(FsError::NameTooLong);
        }
        let leaf = String::from(leaf);
        let (mi, dir) = self.walk(parent, true)?;
        let st = self.mounts[mi].fs.stat(dir)?;
        if st.ftype != FileType::Dir {
            return Err(FsError::NotDir);
        }
        Ok((mi, dir, leaf))
    }

    /// Announce `mask` for an inode: to the watches on its directory, which
    /// get its name, then to its own.
    fn changed(&mut self, mi: usize, ino: u64, entry: &Entry, mask: u32) {
        if !watched() {
            return;
        }
        let id = self.mounts[mi].id;
        let dir = self.mounts[mi].fs.stat(ino).is_ok_and(|st| st.ftype == FileType::Dir);
        let mask = if dir { mask | IN_ISDIR } else { mask };
        if let Some((parent, name)) = entry {
            announce((id, *parent), mask, 0, name);
        }
        announce((id, ino), mask, 0, "");
    }

    /// `changed`, for an open file.
    fn changed_fd(&mut self, fd: usize, mask: u32) {
        if !watched() {
            return;
        }
        let Some(Some(f)) = self.files.get(fd) else { return };
        if f.path_only {
            return;
        }
        let mask = if f.is_dir { mask | IN_ISDIR } else { mask };
        if let Some((parent, name)) = &f.entry {
            announce((f.mount, *parent), mask, 0, name);
        }
        announce((f.mount, f.ino), mask, 0, "");
    }

    /// Something appeared in directory `dir`.
    fn appeared(&self, mi: usize, dir: u64, leaf: &str, is_dir: bool) {
        announce((self.mounts[mi].id, dir), IN_CREATE | if is_dir { IN_ISDIR } else { 0 }, 0, leaf);
    }

    /// The inode behind an entry about to lose it, and whether that is its
    /// last name.
    fn doomed(&mut self, mi: usize, dir: u64, leaf: &str) -> Option<(u64, bool, bool)> {
        let fs = &mut self.mounts[mi].fs;
        let ino = fs.lookup(dir, leaf).ok()?;
        let st = fs.stat(ino).ok()?;
        let is_dir = st.ftype == FileType::Dir;
        Some((ino, is_dir, is_dir || st.nlink <= 1))
    }

    /// The entry (`dir`, `leaf`) of a `doomed` inode is gone.
    fn unlinked(&mut self, mi: usize, dir: u64, leaf: &str, (ino, is_dir, last): (u64, bool, bool)) {
        let id = self.mounts[mi].id;
        let mut open = false;
        for f in self.files.iter_mut().flatten().filter(|f| f.mount == id && f.ino == ino) {
            if f.entry.as_ref().is_some_and(|(d, n)| *d == dir && n == leaf) {
                f.entry = None;
            }
            f.orphan |= last;
            open = true;
        }
        if !is_dir {
            announce((id, ino), IN_ATTRIB, 0, "");
        }
        if last && !open {
            announce((id, ino), IN_DELETE_SELF, 0, "");
        }
    }

    /// After an unlink or an rmdir.
    fn forget(&mut self, mi: usize, dir: u64, leaf: &str, gone: Option<(u64, bool, bool)>) {
        if let Some(g) = gone {
            self.unlinked(mi, dir, leaf, g);
            let mask = IN_DELETE | if g.1 { IN_ISDIR } else { 0 };
            announce((self.mounts[mi].id, dir), mask, 0, leaf);
        }
    }

    /// What inotify_add_watch watches: a file the caller may read.
    pub fn watch_key(&mut self, path: &str, follow: bool, only_dir: bool) -> FsResult<(u32, u64)> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, follow)?;
        let st = self.mounts[mi].fs.stat(ino)?;
        if only_dir && st.ftype != FileType::Dir {
            return Err(FsError::NotDir);
        }
        if !permits(&st, &cred(), R_OK, false) {
            return Err(FsError::Access);
        }
        Ok((self.mounts[mi].id, ino))
    }

    /// Write + search permission on directory `dir` (what creating or
    /// removing an entry needs).
    fn check_dir_write(&mut self, mi: usize, dir: u64) -> FsResult<()> {
        let who = cred();
        if who.euid == 0 {
            return Ok(());
        }
        let st = self.mounts[mi].fs.stat(dir)?;
        if permits(&st, &who, W_OK | X_OK, false) {
            Ok(())
        } else {
            Err(FsError::Access)
        }
    }

    /// The sticky-directory rule: in a directory with the sticky bit only
    /// the directory's owner, the entry's owner or root may remove / rename
    /// the entry.
    fn check_sticky(&mut self, mi: usize, dir: u64, leaf: &str) -> FsResult<()> {
        let who = cred();
        if who.euid == 0 {
            return Ok(());
        }
        let ds = self.mounts[mi].fs.stat(dir)?;
        if ds.mode & 0o1000 == 0 || ds.uid == who.euid {
            return Ok(());
        }
        let child = self.mounts[mi].fs.lookup(dir, leaf)?;
        let cs = self.mounts[mi].fs.stat(child)?;
        if cs.uid == who.euid {
            Ok(())
        } else {
            Err(FsError::NotPermitted) // EPERM, like Linux
        }
    }

    /// A freshly created object belongs to its creator (effective uid / gid).
    fn own_new(&mut self, mi: usize, ino: u64) {
        let who = cred();
        if who.euid != 0 || who.egid != 0 {
            let _ = self.mounts[mi].fs.chown(ino, Some(who.euid), Some(who.egid));
        }
    }

    fn check_len(path: &str) -> FsResult<()> {
        if path.len() > PATH_MAX {
            Err(FsError::NameTooLong)
        } else {
            Ok(())
        }
    }

    // ------------------------------------------------------ path-based API

    fn stat_on(&mut self, mi: usize, ino: u64) -> FsResult<Stat> {
        let m = &mut self.mounts[mi];
        Ok(Stat { dev: m.id + 1, ..m.fs.stat(ino)? })
    }

    pub fn stat(&mut self, path: &str) -> FsResult<Stat> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, true)?;
        self.stat_on(mi, ino)
    }

    /// Like `stat` but does not follow a final symlink.
    pub fn lstat(&mut self, path: &str) -> FsResult<Stat> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, false)?;
        self.stat_on(mi, ino)
    }

    pub fn exists(&mut self, path: &str) -> bool {
        self.lstat(path).is_ok()
    }

    pub fn statfs(&mut self, path: &str) -> FsResult<StatFs> {
        let p = normalize("/", path);
        let (mi, _) = self.walk(&p, true)?;
        self.mounts[mi].fs.statfs()
    }

    pub fn readdir(&mut self, path: &str) -> FsResult<Vec<DirEntry>> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, true)?;
        let who = cred();
        if who.euid != 0 {
            let st = self.mounts[mi].fs.stat(ino)?;
            if !permits(&st, &who, R_OK, false) {
                return Err(FsError::Access);
            }
        }
        let mut v = self.mounts[mi].fs.readdir(ino)?;
        // A mount point always lists as a directory (what is mounted on it).
        for e in v.iter_mut() {
            let child = join(&p, &e.name);
            if e.name != "." && e.name != ".." && self.is_mountpoint(&child) {
                e.ftype = FileType::Dir;
            }
        }
        Ok(v)
    }

    pub fn readlink(&mut self, path: &str) -> FsResult<String> {
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, false)?;
        self.mounts[mi].fs.readlink(ino)
    }

    /// Read at most `max` bytes of a whole file.
    pub fn read_file(&mut self, path: &str, max: usize) -> FsResult<Vec<u8>> {
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, true)?;
        let fs = &mut self.mounts[mi].fs;
        let st = fs.stat(ino)?;
        match st.ftype {
            FileType::Dir => return Err(FsError::IsDir),
            FileType::Regular => {}
            // A device node has no file data; whole-file helpers refuse it.
            FileType::Dev(_) => return Err(FsError::Unsupported),
            _ => return Err(FsError::Invalid),
        }
        if st.size as usize > max {
            return Err(FsError::TooBig);
        }
        let mut buf = Vec::new();
        buf.resize(st.size as usize, 0u8);
        let mut done = 0usize;
        while done < buf.len() {
            let n = fs.read(ino, done as u64, &mut buf[done..])?;
            if n == 0 {
                break;
            }
            done += n;
        }
        buf.truncate(done);
        Ok(buf)
    }

    /// A file resolved once and read many times (the ELF loader streams a
    /// program's segments through it instead of reading the whole file).
    /// Like `read_file` it checks no permissions: the caller did
    /// (`exec_check`).  Any file type resolves; the caller inspects the stat.
    pub fn file_ref(&mut self, path: &str) -> FsResult<(FileRef, Stat)> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, true)?;
        let st = self.mounts[mi].fs.stat(ino)?;
        Ok((FileRef { mount: self.mounts[mi].id, ino }, st))
    }

    /// The file behind an open descriptor's slot.
    pub fn file_ref_fd(&self, fd: usize) -> FsResult<FileRef> {
        self.file(fd).map(|f| FileRef { mount: f.mount, ino: f.ino })
    }

    /// May the pages of this file be kept in the file cache?
    pub fn cacheable(&self, r: &FileRef) -> bool {
        self.mount_index(r.mount).is_ok_and(|mi| self.mounts[mi].fs.cacheable())
    }

    /// The bytes of a file changed (or the inode is a new file's).
    fn data_changed(&self, mi: usize, ino: u64) {
        if self.mounts[mi].fs.cacheable() {
            crate::mem::filemap::invalidate(self.mounts[mi].id, ino);
        }
    }

    /// Positional read through a `FileRef` (short reads possible, 0 at EOF).
    pub fn read_ref(&mut self, r: &FileRef, off: u64, buf: &mut [u8]) -> FsResult<usize> {
        let mi = self.mount_index(r.mount)?;
        self.mounts[mi].fs.read(r.ino, off, buf)
    }

    /// Create or truncate `path` and write `data`.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> FsResult<()> {
        self.put_file(path, data, false)
    }

    pub fn append_file(&mut self, path: &str, data: &[u8]) -> FsResult<()> {
        self.put_file(path, data, true)
    }

    fn put_file(&mut self, path: &str, data: &[u8], append: bool) -> FsResult<()> {
        let flags = O_WRITE | O_CREATE | if append { O_APPEND } else { O_TRUNC };
        let fd = self.open(path, flags)?;
        let mut res = Ok(());
        let mut done = 0;
        while done < data.len() {
            match self.write(fd, &data[done..]) {
                Ok(0) => {
                    res = Err(FsError::NoSpace);
                    break;
                }
                Ok(n) => done += n,
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
        let _ = self.close(fd);
        res
    }

    pub fn mkfifo(&mut self, path: &str, mode: u16) -> FsResult<()> {
        let p = normalize("/", path);
        if self.is_mountpoint(&p) {
            return Err(FsError::Exists);
        }
        let (mi, dir, leaf) = self.walk_parent(&p)?;
        self.check_dir_write(mi, dir)?;
        let ino = self.mounts[mi].fs.mkfifo(dir, &leaf, mode)?;
        self.own_new(mi, ino);
        self.appeared(mi, dir, &leaf, false);
        Ok(())
    }

    /// Keep an inode alive while something other than a table slot uses it
    /// (an open FIFO), and let go of it.
    pub fn hold(&mut self, key: (u32, u64)) {
        if let Ok(mi) = self.mount_index(key.0) {
            self.mounts[mi].fs.open_ref(key.1);
        }
    }

    pub fn unhold(&mut self, key: (u32, u64)) {
        if let Ok(mi) = self.mount_index(key.0) {
            self.mounts[mi].fs.close_ref(key.1);
        }
    }

    pub fn create(&mut self, path: &str, mode: u16) -> FsResult<()> {
        let p = normalize("/", path);
        if self.is_mountpoint(&p) {
            return Err(FsError::Exists);
        }
        let (mi, dir, leaf) = self.walk_parent(&p)?;
        self.check_dir_write(mi, dir)?;
        let ino = self.mounts[mi].fs.create(dir, &leaf, mode)?;
        self.data_changed(mi, ino);
        self.own_new(mi, ino);
        self.appeared(mi, dir, &leaf, false);
        Ok(())
    }

    pub fn mkdir(&mut self, path: &str, mode: u16) -> FsResult<()> {
        let p = normalize("/", path);
        if self.is_mountpoint(&p) {
            return Err(FsError::Exists);
        }
        let (mi, dir, leaf) = self.walk_parent(&p)?;
        self.check_dir_write(mi, dir)?;
        let ino = self.mounts[mi].fs.mkdir(dir, &leaf, mode)?;
        self.own_new(mi, ino);
        self.appeared(mi, dir, &leaf, true);
        Ok(())
    }

    /// `mkdir -p`: create every missing component.
    pub fn mkdir_p(&mut self, path: &str, mode: u16) -> FsResult<()> {
        let p = normalize("/", path);
        let mut cur = String::new();
        for c in p.split('/').filter(|s| !s.is_empty()) {
            cur.push('/');
            cur.push_str(c);
            match self.stat(&cur) {
                Ok(st) if st.ftype == FileType::Dir => {}
                Ok(_) => return Err(FsError::NotDir),
                Err(FsError::NotFound) => self.mkdir(&cur, mode)?,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn symlink(&mut self, target: &str, path: &str) -> FsResult<()> {
        let p = normalize("/", path);
        if self.is_mountpoint(&p) {
            return Err(FsError::Exists);
        }
        let (mi, dir, leaf) = self.walk_parent(&p)?;
        self.check_dir_write(mi, dir)?;
        let ino = self.mounts[mi].fs.symlink(dir, &leaf, target)?;
        self.own_new(mi, ino);
        self.appeared(mi, dir, &leaf, false);
        Ok(())
    }

    /// Hard link `new` to the existing file `old`.
    pub fn link(&mut self, old: &str, new: &str) -> FsResult<()> {
        let o = normalize("/", old);
        let n = normalize("/", new);
        let (omi, ino) = self.walk(&o, false)?;
        if self.mounts[omi].fs.stat(ino)?.ftype == FileType::Dir {
            return Err(FsError::IsDir);
        }
        if self.is_mountpoint(&n) {
            return Err(FsError::Exists);
        }
        let (nmi, dir, leaf) = self.walk_parent(&n)?;
        if nmi != omi {
            return Err(FsError::CrossDevice);
        }
        self.check_dir_write(nmi, dir)?;
        self.mounts[omi].fs.link(dir, &leaf, ino)?;
        announce((self.mounts[omi].id, ino), IN_ATTRIB, 0, "");
        self.appeared(nmi, dir, &leaf, false);
        Ok(())
    }

    pub fn unlink(&mut self, path: &str) -> FsResult<()> {
        let p = normalize("/", path);
        if self.is_mountpoint(&p) {
            return Err(FsError::Busy);
        }
        let (mi, dir, leaf) = self.walk_parent(&p)?;
        self.check_dir_write(mi, dir)?;
        self.check_sticky(mi, dir, &leaf)?;
        let gone = if watched() { self.doomed(mi, dir, &leaf) } else { None };
        self.mounts[mi].fs.unlink(dir, &leaf)?;
        self.forget(mi, dir, &leaf, gone);
        Ok(())
    }

    pub fn rmdir(&mut self, path: &str) -> FsResult<()> {
        let p = normalize("/", path);
        if self.is_mountpoint(&p) {
            return Err(FsError::Busy);
        }
        let (mi, dir, leaf) = self.walk_parent(&p)?;
        self.check_dir_write(mi, dir)?;
        self.check_sticky(mi, dir, &leaf)?;
        let gone = if watched() { self.doomed(mi, dir, &leaf) } else { None };
        self.mounts[mi].fs.rmdir(dir, &leaf)?;
        self.forget(mi, dir, &leaf, gone);
        Ok(())
    }

    pub fn rename(&mut self, old: &str, new: &str) -> FsResult<()> {
        let o = normalize("/", old);
        let n = normalize("/", new);
        if o == n {
            return Ok(());
        }
        if self.is_mountpoint(&o) || self.is_mountpoint(&n) {
            return Err(FsError::Busy);
        }
        // A directory cannot move below itself.
        if n.starts_with(o.as_str()) && n.as_bytes().get(o.len()) == Some(&b'/') {
            return Err(FsError::Invalid);
        }
        let (omi, odir, oleaf) = self.walk_parent(&o)?;
        let (nmi, ndir, nleaf) = self.walk_parent(&n)?;
        if omi != nmi {
            return Err(FsError::CrossDevice);
        }
        self.check_dir_write(omi, odir)?;
        self.check_dir_write(nmi, ndir)?;
        self.check_sticky(omi, odir, &oleaf)?;
        let (moved, replaced) = if watched() {
            (self.doomed(omi, odir, &oleaf), self.doomed(nmi, ndir, &nleaf))
        } else {
            (None, None)
        };
        self.mounts[omi].fs.rename(odir, &oleaf, ndir, &nleaf)?;
        let Some((ino, is_dir, _)) = moved else { return Ok(()) };
        if replaced.is_some_and(|r| r.0 == ino) {
            return Ok(()); // two names of one file: nothing moved
        }
        let id = self.mounts[omi].id;
        if let Some(r) = replaced {
            self.unlinked(nmi, ndir, &nleaf, r);
        }
        for f in self.files.iter_mut().flatten().filter(|f| f.mount == id && f.ino == ino) {
            if f.entry.as_ref().is_some_and(|(d, n)| *d == odir && *n == oleaf) {
                f.entry = Some((ndir, nleaf.clone()));
            }
        }
        let cookie = COOKIE.fetch_add(1, Ordering::Relaxed) as u32 + 1;
        let dir = if is_dir { IN_ISDIR } else { 0 };
        announce((id, odir), IN_MOVED_FROM | dir, cookie, &oleaf);
        announce((id, ndir), IN_MOVED_TO | dir, cookie, &nleaf);
        announce((id, ino), IN_MOVE_SELF, 0, "");
        Ok(())
    }

    pub fn truncate(&mut self, path: &str, size: u64) -> FsResult<()> {
        let p = normalize("/", path);
        let (mi, ino, entry) = self.walk_entry(&p, true)?;
        let who = cred();
        if who.euid != 0 {
            let st = self.mounts[mi].fs.stat(ino)?;
            if !permits(&st, &who, W_OK, false) {
                return Err(FsError::Access);
            }
        }
        self.mounts[mi].fs.truncate(ino, size)?;
        self.data_changed(mi, ino);
        self.changed(mi, ino, &entry, IN_MODIFY);
        Ok(())
    }

    /// Only the owner (or root) may change a file's mode; a non-root caller
    /// who is not in the file's group loses the setgid bit, like Linux.
    fn chmod_checked(&mut self, mi: usize, ino: u64, mode: u16) -> FsResult<()> {
        let who = cred();
        let mut mode = mode & 0o7777;
        if who.euid != 0 {
            let st = self.mounts[mi].fs.stat(ino)?;
            if st.uid != who.euid {
                return Err(FsError::NotPermitted);
            }
            if !who.in_group(st.gid) {
                mode &= !0o2000;
            }
        }
        self.mounts[mi].fs.chmod(ino, mode)
    }

    pub fn chmod(&mut self, path: &str, mode: u16) -> FsResult<()> {
        let p = normalize("/", path);
        let (mi, ino, entry) = self.walk_entry(&p, true)?;
        self.chmod_checked(mi, ino, mode)?;
        self.changed(mi, ino, &entry, IN_ATTRIB);
        Ok(())
    }

    /// chown's rules: root may do anything; anyone else must own the file,
    /// may not give it away (the uid stays or is their own), and may change
    /// the group only to one they belong to.  A non-root change clears
    /// setuid / setgid on a regular file.  `None` keeps the field (the
    /// syscall's -1).
    fn chown_checked(&mut self, mi: usize, ino: u64, uid: Option<u32>, gid: Option<u32>) -> FsResult<()> {
        let who = cred();
        let st = self.mounts[mi].fs.stat(ino)?;
        if who.euid != 0 {
            if st.uid != who.euid {
                return Err(FsError::NotPermitted);
            }
            if let Some(u) = uid {
                if u != st.uid {
                    return Err(FsError::NotPermitted);
                }
            }
            if let Some(g) = gid {
                if g != st.gid && !who.in_group(g) {
                    return Err(FsError::NotPermitted);
                }
            }
        }
        self.mounts[mi].fs.chown(ino, uid, gid)?;
        if who.euid != 0 && st.ftype == FileType::Regular && st.mode & 0o6000 != 0 {
            self.mounts[mi].fs.chmod(ino, st.mode & !0o6000)?;
        }
        Ok(())
    }

    /// chown(2) / lchown(2) by path (`follow` false = the link itself).
    pub fn chown(&mut self, path: &str, follow: bool, uid: Option<u32>, gid: Option<u32>) -> FsResult<()> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino, entry) = self.walk_entry(&p, follow)?;
        self.chown_checked(mi, ino, uid, gid)?;
        self.changed(mi, ino, &entry, IN_ATTRIB);
        Ok(())
    }

    /// access(2): may the *real* ids do `mode` (R_OK / W_OK / X_OK, 0 = exists)?
    pub fn access(&mut self, path: &str, mode: u8) -> FsResult<()> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, true)?;
        if mode == 0 {
            return Ok(());
        }
        let st = self.mounts[mi].fs.stat(ino)?;
        if mode & W_OK != 0
            && self.mounts[mi].fs.read_only()
            && matches!(st.ftype, FileType::Regular | FileType::Dir | FileType::Symlink)
        {
            return Err(FsError::ReadOnly);
        }
        if permits(&st, &cred(), mode, true) {
            Ok(())
        } else {
            Err(FsError::Access)
        }
    }

    /// execve's gate: a regular file the *effective* ids may execute.  The
    /// returned Stat carries the setuid / setgid bits and the owner for the
    /// caller to apply.
    pub fn exec_check(&mut self, path: &str) -> FsResult<Stat> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino) = self.walk(&p, true)?;
        let st = self.mounts[mi].fs.stat(ino)?;
        match st.ftype {
            FileType::Dir => return Err(FsError::Access),
            FileType::Regular => {}
            _ => return Err(FsError::Access),
        }
        if !permits(&st, &cred(), X_OK, false) {
            return Err(FsError::Access);
        }
        Ok(st)
    }

    /// Changing times needs ownership, or write access (the "set to now" case).
    fn check_owner_or_write(&mut self, mi: usize, ino: u64) -> FsResult<()> {
        let who = cred();
        if who.euid == 0 {
            return Ok(());
        }
        let st = self.mounts[mi].fs.stat(ino)?;
        if st.uid == who.euid || permits(&st, &who, W_OK, false) {
            Ok(())
        } else {
            Err(FsError::NotPermitted)
        }
    }

    /// utimensat(2) by path (phase 3.4): `follow` is the AT_SYMLINK_NOFOLLOW
    /// side (false = the link itself is the file whose times change).
    pub fn utimens(&mut self, path: &str, follow: bool, atime: Option<u64>, mtime: Option<u64>) -> FsResult<()> {
        Self::check_len(path)?;
        let p = normalize("/", path);
        let (mi, ino, entry) = self.walk_entry(&p, follow)?;
        self.check_owner_or_write(mi, ino)?;
        self.mounts[mi].fs.utimens(ino, atime, mtime)?;
        self.changed(mi, ino, &entry, times_mask(atime, mtime));
        Ok(())
    }

    /// Preallocate blocks for [start, start + len) of `path`.
    pub fn fallocate(&mut self, path: &str, start: u64, len: u64, keep_size: bool) -> FsResult<()> {
        let p = normalize("/", path);
        let (mi, ino, entry) = self.walk_entry(&p, true)?;
        self.mounts[mi].fs.fallocate(ino, start, len, keep_size)?;
        self.data_changed(mi, ino);
        self.changed(mi, ino, &entry, IN_MODIFY);
        Ok(())
    }

    // ------------------------------------------------------ descriptor API

    fn file(&self, fd: usize) -> FsResult<&OpenFile> {
        self.files.get(fd).and_then(|f| f.as_ref()).ok_or(FsError::BadFd)
    }

    fn mount_index(&self, id: u32) -> FsResult<usize> {
        self.mounts.iter().position(|m| m.id == id).ok_or(FsError::BadFd)
    }

    pub fn open(&mut self, path: &str, flags: u32) -> FsResult<usize> {
        match self.open_desc(path, flags)? {
            // A regular file / directory: the table slot is the description.
            Opened::File(fd) => Ok(fd),
            // Devices go through the descriptor layer, never through the
            // plain table API (nothing here could serve their I/O).
            Opened::Dev(_) | Opened::Fifo(..) => Err(FsError::Unsupported),
        }
    }

    /// `open`, telling devices apart (phase 2.6).  Same rules as `open` for
    /// everything else (create on ENOENT, truncate, directory and read-only
    /// checks); a `Dev(id)` node resolves to its device id instead of a table
    /// slot.  `O_TRUNC` / `O_APPEND` on a device are ignored (a device has no
    /// offset) and its permissions are whatever was asked for.
    pub fn open_desc(&mut self, path: &str, flags: u32) -> FsResult<Opened> {
        Self::check_len(path)?;
        let path_only = flags & O_PATH != 0;
        if !path_only && flags & (O_READ | O_WRITE) == 0 {
            return Err(FsError::Invalid);
        }
        // O_PATH: everything but O_DIRECTORY / O_NOFOLLOW is ignored (Linux).
        let flags = if path_only { flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW) } else { flags };
        // Linux: O_DIRECTORY | O_CREAT is EINVAL.
        if flags & O_DIRECTORY != 0 && flags & O_CREATE != 0 {
            return Err(FsError::Invalid);
        }
        let want_dir = flags & O_DIRECTORY != 0;
        let nofollow = flags & O_NOFOLLOW != 0;
        // Request-time checks, not stored; an O_PATH slot is stored read-only.
        let flags = if path_only { O_READ } else { flags & !(O_DIRECTORY | O_NOFOLLOW) };
        let p = normalize("/", path);
        let mut created = false;
        let (mi, ino, entry) = match self.walk_entry(&p, !nofollow) {
            Ok(r) => {
                if flags & O_CREATE != 0 && flags & O_EXCL != 0 {
                    return Err(FsError::Exists);
                }
                r
            }
            Err(FsError::NotFound) if flags & O_CREATE != 0 => {
                let (mi, dir, leaf) = self.walk_parent(&p)?;
                self.check_dir_write(mi, dir)?;
                let ino = self.mounts[mi].fs.create(dir, &leaf, self.create_mode)?;
                self.data_changed(mi, ino);
                self.own_new(mi, ino);
                created = true;
                self.appeared(mi, dir, &leaf, false);
                (mi, ino, Some((dir, leaf)))
            }
            Err(e) => return Err(e),
        };
        let st = self.mounts[mi].fs.stat(ino)?;
        // O_DIRECTORY: anything that is not a directory (a device node
        // included) is refused before the permission check, ENOTDIR.
        if want_dir && st.ftype != FileType::Dir {
            return Err(FsError::NotDir);
        }
        // O_NOFOLLOW: a final symlink is ELOOP (after the O_DIRECTORY check,
        // which Linux answers ENOTDIR first).  With O_PATH the link itself
        // is what gets opened.
        if nofollow && !path_only && st.ftype == FileType::Symlink {
            return Err(FsError::Loop);
        }
        // The mode bits against the effective ids (a file we just created
        // is ours by construction, whatever its mode says).  O_PATH asks for
        // nothing of the file itself: only the walk's search permission.
        if !created && !path_only {
            let who = cred();
            if who.euid != 0 {
                let mut want = 0;
                if flags & O_READ != 0 {
                    want |= R_OK;
                }
                if flags & O_WRITE != 0 {
                    want |= W_OK;
                }
                if !permits(&st, &who, want, false) {
                    return Err(FsError::Access);
                }
            }
        }
        // A device node: no table slot, no I/O here -- the descriptor layer
        // turns the id into the device it serves.
        if let FileType::Dev(id) = st.ftype {
            return Ok(Opened::Dev(id));
        }
        if st.ftype == FileType::Fifo && !path_only {
            return Ok(Opened::Fifo(self.mounts[mi].id, ino));
        }
        let is_dir = st.ftype == FileType::Dir;
        if is_dir && flags & O_WRITE != 0 {
            return Err(FsError::IsDir);
        }
        if flags & O_WRITE != 0 && self.mounts[mi].fs.read_only() {
            return Err(FsError::ReadOnly);
        }
        if !is_dir && st.ftype != FileType::Regular && !(path_only && st.ftype == FileType::Symlink) {
            return Err(FsError::Invalid);
        }
        if flags & O_TRUNC != 0 && flags & O_WRITE != 0 && !is_dir {
            self.mounts[mi].fs.truncate(ino, 0)?;
            self.data_changed(mi, ino);
            if !created {
                self.changed(mi, ino, &entry, IN_MODIFY);
            }
        }
        let of = OpenFile { mount: self.mounts[mi].id, ino, off: 0, flags, is_dir, path_only, entry, orphan: false, entries: None };
        self.mounts[mi].fs.open_ref(ino);
        if let Some(i) = self.files.iter().position(|f| f.is_none()) {
            self.files[i] = Some(of);
            self.changed_fd(i, IN_OPEN);
            Ok(Opened::File(i))
        } else {
            self.files.push(Some(of));
            let i = self.files.len() - 1;
            self.changed_fd(i, IN_OPEN);
            Ok(Opened::File(i))
        }
    }

    pub fn close(&mut self, fd: usize) -> FsResult<()> {
        let writer = self.file(fd)?.flags & O_WRITE != 0;
        self.changed_fd(fd, if writer { IN_CLOSE_WRITE } else { IN_CLOSE_NOWRITE });
        match self.files.get_mut(fd) {
            Some(slot @ Some(_)) => {
                let of = slot.take();
                if let Some(of) = of {
                    if let Ok(mi) = self.mount_index(of.mount) {
                        self.mounts[mi].fs.close_ref(of.ino);
                        if of.orphan && !self.files.iter().flatten().any(|f| f.mount == of.mount && f.ino == of.ino) {
                            announce((of.mount, of.ino), IN_DELETE_SELF, 0, "");
                        }
                    }
                }
                Ok(())
            }
            _ => Err(FsError::BadFd),
        }
    }

    /// What identifies the file behind a slot: mount id and inode.
    pub fn file_key(&self, fd: usize) -> FsResult<(u32, u64)> {
        self.file(fd).map(|f| (f.mount, f.ino))
    }

    /// `file_key` by path (a last symlink is not followed).
    pub fn path_key(&mut self, path: &str) -> FsResult<(u32, u64)> {
        let (mi, ino) = self.walk(path, false)?;
        Ok((self.mounts[mi].id, ino))
    }

    /// `statfs` by descriptor: the numbers, the file system's name, read-only.
    pub fn statfs_fd(&mut self, fd: usize) -> FsResult<(StatFs, &'static str, bool)> {
        let mid = self.file(fd)?.mount;
        let mi = self.mount_index(mid)?;
        let fs = &mut self.mounts[mi].fs;
        Ok((fs.statfs()?, fs.fs_name(), fs.read_only()))
    }

    /// Positional `write_behind`: the description's offset does not move, and
    /// O_APPEND does not matter (POSIX).
    pub fn pwrite_behind(&mut self, fd: usize, off: u64, data: &[u8]) -> FsResult<usize> {
        let f = self.file(fd)?;
        if f.flags & O_WRITE == 0 {
            return Err(FsError::BadFd);
        }
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        let n = self.mounts[mi].fs.write_behind(ino, off, data);
        self.data_changed(mi, ino);
        let n = n?;
        if n > 0 {
            self.changed_fd(fd, IN_MODIFY);
        }
        Ok(n)
    }

    /// The frame behind page `index` of an open file (MAP_SHARED, phase 2.2).
    pub fn file_page(&mut self, fd: usize, index: u64) -> FsResult<u64> {
        let f = self.file(fd)?;
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        self.mounts[mi].fs.page_frame(ino, index)
    }

    /// fallocate(2) by descriptor: the open file must be writable.
    pub fn fallocate_fd(&mut self, fd: usize, start: u64, len: u64, keep_size: bool) -> FsResult<()> {
        let f = self.file(fd)?;
        if f.flags & O_WRITE == 0 {
            return Err(FsError::BadFd);
        }
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        self.mounts[mi].fs.fallocate(ino, start, len, keep_size)?;
        self.data_changed(mi, ino);
        self.changed_fd(fd, IN_MODIFY);
        Ok(())
    }

    pub fn read(&mut self, fd: usize, buf: &mut [u8]) -> FsResult<usize> {
        let f = self.file(fd)?;
        if f.is_dir {
            return Err(FsError::IsDir);
        }
        if f.flags & O_READ == 0 {
            return Err(FsError::BadFd);
        }
        let (mid, ino, off) = (f.mount, f.ino, f.off);
        let mi = self.mount_index(mid)?;
        let n = self.mounts[mi].fs.read(ino, off, buf)?;
        if let Some(Some(f)) = self.files.get_mut(fd) {
            f.off += n as u64;
        }
        if n > 0 {
            self.changed_fd(fd, IN_ACCESS);
        }
        Ok(n)
    }

    pub fn write(&mut self, fd: usize, data: &[u8]) -> FsResult<usize> {
        self.write_with(fd, data, false)
    }

    /// `write`, durable only after `commit_pending`, a sync, or the next
    /// metadata operation on the volume.
    pub fn write_behind(&mut self, fd: usize, data: &[u8]) -> FsResult<usize> {
        self.write_with(fd, data, true)
    }

    /// Commit what `write_behind` left pending on every mount.
    pub fn commit_pending(&mut self) -> FsResult<()> {
        let mut res = Ok(());
        for m in self.mounts.iter_mut() {
            if let Err(e) = m.fs.commit_pending() {
                res = Err(e);
            }
        }
        res
    }

    fn write_with(&mut self, fd: usize, data: &[u8], behind: bool) -> FsResult<usize> {
        let f = self.file(fd)?;
        if f.flags & O_WRITE == 0 {
            return Err(FsError::BadFd);
        }
        let (mid, ino, mut off, append) = (f.mount, f.ino, f.off, f.flags & O_APPEND != 0);
        let mi = self.mount_index(mid)?;
        if append {
            off = self.mounts[mi].fs.stat(ino)?.size;
        }
        let fs = &mut self.mounts[mi].fs;
        let n = if behind { fs.write_behind(ino, off, data) } else { fs.write(ino, off, data) };
        self.data_changed(mi, ino); // even a write that failed halfway
        let n = n?;
        if let Some(Some(f)) = self.files.get_mut(fd) {
            f.off = off + n as u64;
        }
        if n > 0 {
            self.changed_fd(fd, IN_MODIFY);
        }
        Ok(n)
    }

    pub fn seek(&mut self, fd: usize, whence: Whence) -> FsResult<u64> {
        let f = self.file(fd)?;
        let (mid, ino, cur) = (f.mount, f.ino, f.off);
        let mi = self.mount_index(mid)?;
        let base = match whence {
            Whence::Set(o) => o as i128,
            Whence::Cur(d) => cur as i128 + d as i128,
            Whence::End(d) => self.mounts[mi].fs.stat(ino)?.size as i128 + d as i128,
        };
        if base < 0 {
            return Err(FsError::Invalid);
        }
        let new = base as u64;
        if let Some(Some(f)) = self.files.get_mut(fd) {
            f.off = new;
        }
        Ok(new)
    }

    pub fn fstat(&mut self, fd: usize) -> FsResult<Stat> {
        let f = self.file(fd)?;
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        self.stat_on(mi, ino)
    }

    /// Positional read that does not touch the description's offset (phase
    /// 3.1: `mmap` fills a private file mapping through it, and a shared
    /// offset would surprise whoever holds the fd).
    pub fn pread(&mut self, fd: usize, off: u64, buf: &mut [u8]) -> FsResult<usize> {
        let f = self.file(fd)?;
        if f.is_dir {
            return Err(FsError::IsDir);
        }
        if f.flags & O_READ == 0 {
            return Err(FsError::BadFd);
        }
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        let n = self.mounts[mi].fs.read(ino, off, buf)?;
        if n > 0 {
            self.changed_fd(fd, IN_ACCESS);
        }
        Ok(n)
    }

    /// Read the directory open as `fd`, one entry at a time, from its
    /// current offset (which doubles as the entry index -- `lseek(fd, 0,
    /// SET)` rewinds, getdents-style).  `fill` returns false when its
    /// buffer is full; the walk stops there and the returned offset is what
    /// the next call resumes from.  Returns the new offset, or the number
    /// of entries handed out so far when `fill` refused one.  A non-directory
    /// fd is NotDir (phase 3.1: the getdents half of opendir/readdir).
    /// The entries are listed once, at offset 0, and handed out from that list.
    pub fn getdents_fd(&mut self, fd: usize, fill: &mut dyn FnMut(&DirEntry) -> bool) -> FsResult<u64> {
        let f = self.file(fd)?;
        if !f.is_dir {
            return Err(FsError::NotDir);
        }
        let (mid, ino, off) = (f.mount, f.ino, f.off);
        let entries = match f.entries.clone().filter(|_| off != 0) {
            Some(e) => e,
            None => {
                let mi = self.mount_index(mid)?;
                Rc::new(self.mounts[mi].fs.readdir(ino)?)
            }
        };
        let mut i = (off as usize).min(entries.len());
        while i < entries.len() {
            if !fill(&entries[i]) {
                break;
            }
            i += 1;
        }
        if let Some(Some(f)) = self.files.get_mut(fd) {
            f.off = i as u64;
            f.entries = Some(entries);
        }
        self.changed_fd(fd, IN_ACCESS);
        Ok(i as u64)
    }

    pub fn ftruncate(&mut self, fd: usize, size: u64) -> FsResult<()> {
        let f = self.file(fd)?;
        if f.flags & O_WRITE == 0 {
            return Err(FsError::BadFd);
        }
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        self.mounts[mi].fs.truncate(ino, size)?;
        self.data_changed(mi, ino);
        self.changed_fd(fd, IN_MODIFY);
        Ok(())
    }

    /// fchmod(2) by descriptor (phase 3.4): the open file's own inode --
    /// the fd bridge to the same call `chmod` makes by path.
    pub fn chmod_fd(&mut self, fd: usize, mode: u16) -> FsResult<()> {
        let f = self.file(fd)?;
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        self.chmod_checked(mi, ino, mode)?;
        self.changed_fd(fd, IN_ATTRIB);
        Ok(())
    }

    /// fchown(2): the open file's own inode, the same rules as `chown`.
    pub fn chown_fd(&mut self, fd: usize, uid: Option<u32>, gid: Option<u32>) -> FsResult<()> {
        let f = self.file(fd)?;
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        self.chown_checked(mi, ino, uid, gid)?;
        self.changed_fd(fd, IN_ATTRIB);
        Ok(())
    }

    /// utimensat / futimens by descriptor (phase 3.4): the open file's
    /// inode takes the pair.
    pub fn utimens_fd(&mut self, fd: usize, atime: Option<u64>, mtime: Option<u64>) -> FsResult<()> {
        let f = self.file(fd)?;
        let (mid, ino) = (f.mount, f.ino);
        let mi = self.mount_index(mid)?;
        self.check_owner_or_write(mi, ino)?;
        self.mounts[mi].fs.utimens(ino, atime, mtime)?;
        self.changed_fd(fd, times_mask(atime, mtime));
        Ok(())
    }

    /// fsync(2) by descriptor (phase 3.4): push the open file's dirty
    /// state to the device.  The block cache is mount-wide (write-back,
    /// phase 1.5), so the flush is the mount's -- the honest answer for a
    /// file sync on a system whose dirty data lives in one page cache.
    pub fn fsync_fd(&mut self, fd: usize) -> FsResult<()> {
        let f = self.file(fd)?;
        let mid = f.mount;
        let mi = self.mount_index(mid)?;
        self.mounts[mi].fs.sync()
    }

    /// Number of descriptors currently open.
    pub fn open_count(&self) -> usize {
        self.files.iter().flatten().count()
    }
}
