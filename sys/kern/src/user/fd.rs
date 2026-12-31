// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Per-process file descriptors (phase 2.6, extended in 3.1), on top of the VFS.
//
// The Unix split, kept honest:
//
//   * an *open file description* (`FileDesc`) is what one `open` produced:
//     what it is connected to (a VFS slot, a device, one end of a pipe) plus
//     the flags it was opened with.  It is `Rc`-shared, so a `fork` hands the
//     child the *same* descriptions (not copies: the file offset of a VFS
//     slot is shared, exactly like after a real fork), and `dup` / `dup2`
//     add a second fd number for the same one.  The flags are a `Cell`:
//     `fcntl(F_SETFL)` mutates the description every number shares (POSIX);
//   * a *fd table* (`FdTable`) is the per-process array fd -> description.
//     Every process starts with 0/1/2 on the console (three separate
//     descriptions, like any unix boot), `fork` copies the table (Rc bumps),
//     `execve` keeps it minus the O_CLOEXEC numbers (3.1), and death
//     releases it: dropping the last clone of a description is what closes
//     the underlying thing.  The FD_CLOEXEC bit (3.1) lives on the *number*,
//     in this table -- a dup of the number does not inherit it.
//
// What a description can be connected to:
//
//   * `Vfs(slot)`   a slot of the global open-file table (fs/vfs.rs): regular
//                   files and directories; the offset, flags and permission
//                   checks live there;
//   * `Console`     /dev/console (and its /dev/tty, /dev/tty0 aliases):
//                   reads go through the terminal's line discipline
//                   (user/tty.rs, phase 3.3 -- canonical lines, echo, ^C),
//                   writes through the sanitising console path (the same
//                   one fd 1 / fd 2 use);
//   * `DevNull`     /dev/null: reads are an immediate EOF, writes swallowed;
//   * `DevZero`     /dev/zero: reads produce zeroes, writes swallowed;
//   * `DevFull`     /dev/full (phase 3.3): reads produce zeroes, writes
//                   answer -ENOSPC -- the "disk full" probe every unix
//                   keeps in /dev;
//   * `PipeRead/Write` the two ends of an anonymous pipe: one ring buffer
//                   shared by both ends, plus the count of live descriptions
//                   per end, so a reader can tell EOF (`writers == 0`) from
//                   would-block and a writer meets the POSIX SIGPIPE rule
//                   (`readers == 0`: terminate by default, -EPIPE when the
//                   signal is ignored or caught -- phase 3.1).
//
// Syscalls (the ABI grows Linux-style; see syscall.rs):
//    13 read(fd, buf, len)     14 open(path, flags)    15 close(fd)
//    16 lseek(fd, off, whence) 17 dup(fd)              18 pipe(int *fds)
//   and `write` (1) routes through the table too.  Phase 3.1 adds the
//   descriptor-half of the newlib set: 20 fstat, 26 dup2, 27 fcntl,
//   28 getdents, 29 ioctl, 30 unlink, 31 mkdir, 32 rmdir, 33 rename,
//   34 link (19 stat lives in user/sysc.rs, next to brk / mmap), and
//   phase 3.3 adds 48 statfs -- the mount a path sits on.
//
// Blocking: a pipe read on an empty buffer (writers alive), a pipe write on
// a full one and a console read with no completed line park the process,
// re-checked on every wake, until there is something to do.  The other end
// of a pipe wakes them at once (unix::notify); a read returns what is there.
// O_NONBLOCK (3.1) turns both would-block paths into an
// immediate -EAGAIN, and a full pipe write ditto.  Phase 3.3 makes every
// one of those waits *interruptible*: a deliverable signal pending after
// a park answers -EINTR (a partial count still goes home first), so a
// ^C breaks a blocked read exactly like on every unix.
//
// Paths resolve against the *calling process's* cwd (phase 3.1; before
// that they went to the shell's).  Phase 3.2 adds the multiplex pair on
// top of the table: poll / select watch the descriptors through a
// readiness probe (files always ready, console input when a byte is
// pending, pipes by their buffer state), parking the bounded way.  Still
// not here: O_NONBLOCK on the console *output* (writes never block
// anyway), and anything about permissions (single user, ring 0 -- see the
// README).

use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::fs::devfs::{
    DEV_CONSOLE, DEV_DRI_CARD0, DEV_EVENT0, DEV_FULL, DEV_NULL, DEV_PTMX, DEV_PTS_BASE, DEV_RANDOM, DEV_TTY,
    DEV_TTY0, DEV_TTY1, DEV_TTYS0, DEV_URANDOM, DEV_ZERO, MAX_PTYS, N_EVENT_NODES, N_VT_NODES,
};
use crate::fs::vfs::{
    DirEntry, FsError, FileType, O_APPEND, O_CLOEXEC, O_CREATE, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_NONBLOCK,
    O_PATH, O_READ, O_TRUNC, O_WRITE, Opened, Whence,
};
use crate::mem::vmm::AddressSpace;
use crate::user::open_flags_core;
use crate::user::winsize_core;
use crate::user::process;
use crate::user::signal;
use crate::user::tty;
use crate::user::usermode::{EBADF, EFAULT, EINVAL};

/// AF_UNIX stream sockets (the syscall half; user/unix_core.rs is the state machine).
pub(crate) mod unix;
/// AF_INET sockets: TCP, UDP and ICMP ping sockets (the syscall half; net/ is the stack).
pub(crate) mod inet;
/// epoll (the syscall half; user/epoll_core.rs is the interest list).
pub(crate) mod epoll;
/// eventfd (the syscall half; user/eventfd_core.rs is the counter).
pub(crate) mod eventfd;
/// timerfd (the syscall half; user/timerfd_core.rs is the timer state machine).
pub(crate) mod timerfd;
/// signalfd (the syscall half; user/signalfd_core.rs holds the mask and record rules).
pub(crate) mod signalfd;
/// inotify (the syscall half; user/inotify_core.rs holds watches and queue).
pub(crate) mod inotify;
/// SIGIO: F_SETOWN / F_SETSIG / O_ASYNC (the rules are user/sigio_core.rs).
pub(crate) mod sigio;
/// The *at() family (openat, fstatat, mkdirat, ...).
pub(crate) mod at;
/// pread / pwrite / fstatfs / flock.
pub(crate) mod pos;
#[path = "fd/reclock.rs"]
mod reclock;
#[path = "fd/reclock_core.rs"]
mod reclock_core;
/// Named pipes (mknodat and the open side).
pub(crate) mod fifo;

// ------------------------------------------------------------- limits

/// Descriptors per process; one more open is -EMFILE.  1024 is what select's
/// fd_set and MAX_POLLFDS hold; the table itself grows with its use.
pub const MAX_FDS: usize = 1024;
/// Most one read/write/getdents call moves: the rest needs another call.
const MAX_RW: usize = 4096;
/// Most one read or write of a regular file moves: Linux's MAX_RW_COUNT.  A
/// short count is legal, but gcc's read_specs or mke2fs (1 MiB of journal in
/// one write) take it for an error, and so does bash for a pipe, where a blocking
/// write is never short.  Reads of a pipe, ttys and devices keep MAX_RW.
const MAX_RW_FILE: usize = 0x7fff_f000;
/// A long file read or write gives the CPU away this often: the kernel is not
/// preemptible.
const BREATHE: usize = 256 * 1024;
/// Upper half of open()'s mode argument ("MODE"): the call had no mode for a
/// long time, and a program that does not pass one leaves garbage there.
const OPEN_MODE_TAG: u64 = 0x4D4F_4445;
/// Kernel scratch per chunk (a syscall must not eat the 16 KiB stack).
/// Shared with the Linux layer's write (linux/user/fd.rs), which uses the
/// same scratch size for its own paths.
pub(crate) const CHUNK: usize = 256;
/// Heap scratch for the bulk paths (file writes, the fill of a file
/// mapping): every trip through the file system has a fixed cost.
pub(crate) const BULK: usize = 64 * 1024;
/// Pipe buffer size (classic 16 KiB, a quarter of Linux's 64 KiB).
const PIPE_CAPACITY: usize = 16 * 1024;
/// Longest a blocking read parks before -EAGAIN (see the header).
const WAIT_MAX_MS: u64 = 10_000;
/// Park granularity: ~2 ticks (the one in flight plus the next).
const PARK_MS: u64 = 10;

// ------------------------------------------------------------- errno
//
// Local ones (the shared set lives in usermode.rs); FsError -> errno below.

const ENOENT: i64 = 2;
const EIO: i64 = 5;
const EINTR: i64 = 4; // the interruptible-wait answer (phase 3.3)
const EAGAIN: i64 = 11;
const EEXIST: i64 = 17;
const EXDEV: i64 = 18;
const ENODEV: i64 = 19;
const ENXIO: i64 = 6; // no controlling terminal (/dev/tty without a claim)
const EPERM: i64 = 1;
const EACCES: i64 = 13;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const EMFILE: i64 = 24;
const ENOTTY: i64 = 25;
const EFBIG: i64 = 27;
const ESPIPE: i64 = 29;
const ENOSPC: i64 = 28;
const ENAMETOOLONG: i64 = 36;
const ENOSYS: i64 = 38;
const ENOTEMPTY: i64 = 39;
const EMLINK: i64 = 31;

/// Linux-style errno for a VFS error (mirrors the map elf.rs uses; the
/// phase 3.1 entries -- ENOTDIR, ENOTEMPTY, EMLINK -- make the new syscalls
/// answer what a POSIX program expects).
pub(crate) fn fs_errno(e: FsError) -> i64 {
    match e {
        FsError::NotFound => ENOENT,
        FsError::NotDir => ENOTDIR,
        FsError::Exists => EEXIST,
        FsError::IsDir => EISDIR,
        FsError::NotEmpty => ENOTEMPTY,
        FsError::NameTooLong | FsError::Loop => ENAMETOOLONG,
        FsError::TooBig => EFBIG,
        FsError::NoSpace => 28,  // ENOSPC
        FsError::ReadOnly => 30, // EROFS
        FsError::Busy => 16,     // EBUSY
        FsError::BadFd => EBADF,
        FsError::CrossDevice => EXDEV,
        FsError::TooManyLinks => EMLINK,
        FsError::Invalid => EINVAL,
        FsError::Access => 13,       // EACCES
        FsError::NotPermitted => 1,  // EPERM
        FsError::Unsupported => ENOSYS, // no better code for "not here"
        _ => EIO,
    }
}

// ------------------------------------------------------- open file tables

/// What one description is connected to (see the header).
pub(crate) enum Kind {
    Vfs(usize),
    /// /dev/console: the kernel console -- writes mirror to the text
    /// screen *and* the serial line, like the kernel's own messages.
    Console,
    /// /dev/tty0 (and a claimed /dev/tty): the console terminal -- same
    /// line discipline as Console, but writes stay on the text screen (the
    /// serial line carries the serial session of phase 3.3.5).
    VgaTty,
    /// /dev/ttyS0: the serial terminal -- COM1's own receive queue in,
    /// COM1 out (the queue of its own that 3.3.5 promised).
    Serial,
    /// /dev/ptmx: the master end of pseudoterminal `usize`.
    PtyMaster(usize),
    /// /dev/pts/<n> (or /dev/tty of a session whose ctty is that pty):
    /// the slave end of pseudoterminal `usize`.
    PtySlave(usize),
    DevNull,
    DevZero,
    DevFull,
    /// /dev/random (true: waits for the CSPRNG to be seeded) and /dev/urandom
    /// (false: never waits) -- random.rs.
    DevRandom(bool),
    /// /dev/dri/card0: one open of the DRM device (drm/mod.rs).
    Drm(Rc<crate::drm::DrmFile>),
    /// /dev/ttyN (N = 1..6): a virtual terminal -- the console line
    /// discipline plus the VT_* / KD ioctls of user/vt.rs, per VT.
    Vt(Rc<crate::user::vt::VtHandle>),
    /// /dev/input/eventN: one open of an evdev node (input/mod.rs).
    Evdev(Rc<crate::input::EvFile>),
    PipeRead(Rc<RefCell<Pipe>>),
    PipeWrite(Rc<RefCell<Pipe>>),
    /// A FIFO opened O_RDWR: both ends in one description.
    Fifo(Rc<RefCell<Pipe>>),
    /// An AF_UNIX stream socket (user/fd/unix.rs).
    Unix(Rc<RefCell<unix::UnixSock>>),
    /// An AF_INET socket (user/fd/inet.rs).
    Inet(Rc<RefCell<inet::InetSock>>),
    /// An epoll instance (user/fd/epoll.rs).
    Epoll(Rc<RefCell<epoll::Set>>),
    /// An eventfd: a 64-bit counter (`eventfd2`, syscall 124).
    EventFd(eventfd::Counter),
    /// A timerfd: a deadline on a clock (`timerfd_create`, syscall 126).
    TimerFd(timerfd::Timer),
    /// A signalfd: the mask of the signals it reads (`signalfd4`, syscall 129).
    SignalFd(signalfd::Mask),
    /// An inotify instance (`inotify_init1`, syscall 167).
    Inotify(inotify::Instance),
}

/// Which terminal a descriptor talks to, if it is a terminal at all.
fn term_of(kind: &Kind) -> Option<tty::Term> {
    match kind {
        Kind::Console | Kind::VgaTty | Kind::Vt(_) => Some(tty::Term::Console),
        Kind::Serial => Some(tty::Term::Serial),
        Kind::PtyMaster(n) | Kind::PtySlave(n) => Some(tty::Term::Pty(*n)),
        _ => None,
    }
}

/// One open file description: Rc-shared by the fd tables that reference it.
pub struct FileDesc {
    /// What the description is connected to.  Read by both ABIs' syscall
    /// implementations (this module for PrismOS, linux/user/fd.rs for
    /// Linux) to dispatch on the connection.
    pub(crate) kind: Kind,
    /// The flags `open` got (O_READ / O_WRITE / O_APPEND / O_NONBLOCK):
    /// readable and writable are checked here, uniformly for every kind.
    /// A `Cell` because fcntl(F_SETFL) rewrites what every sharer sees.
    flags: Cell<u32>,
    /// The path a VFS description was opened from (phase 3.3.6): the
    /// string /proc/<pid>/fd/N points at.  Devices and pipes describe
    /// themselves through their Kind; nothing else stores one.
    path: Option<String>,
    /// SIGIO state (F_SETOWN / F_SETSIG / O_ASYNC), shared by every dup.
    aio: sigio::Aio,
    /// Edge bookkeeping for EPOLLET watchers, shared by every dup.
    edge: epoll::Edge,
}

impl FileDesc {
    fn new(kind: Kind, flags: u32) -> FileDesc {
        FileDesc { kind, flags: Cell::new(flags), path: None, aio: sigio::Aio::new(), edge: Default::default() }
    }

    /// A VFS description with its open path recorded (phase 3.3.6): the
    /// string /proc/<pid>/fd/N points at.
    fn with_path(kind: Kind, flags: u32, path: String) -> FileDesc {
        FileDesc { kind, flags: Cell::new(flags), path: Some(path), aio: sigio::Aio::new(), edge: Default::default() }
    }

    pub(crate) fn flags(&self) -> u32 {
        self.flags.get()
    }
}

/// The VFS open-file slot behind a description, when it is a file (the
/// mmap of user/sysc.rs needs it to fill a private mapping through
/// `pread`); devices and pipes answer None.
pub fn vfs_slot_of(desc: &FileDesc) -> Option<usize> {
    match &desc.kind {
        Kind::Vfs(slot) => Some(*slot),
        _ => None,
    }
}

/// The description behind `fd`, if the slot is occupied (sysc.rs's mmap
/// checks its readability itself).
pub fn desc_of(fd: usize) -> Option<Rc<FileDesc>> {
    process::current().and_then(|cur| cur.fds.get(fd))
}

impl Drop for FileDesc {
    fn drop(&mut self) {
        pos::release_owner(self);
        // The last clone is gone: release what the description held.  A VFS
        // slot close is in-memory only (no disk I/O), so this is safe from
        // the exit paths too.  Pipe ends just keep the peer counts honest.
        match &self.kind {
            Kind::Vfs(slot) => {
                let _ = crate::fs::fsys::vfs().close(*slot);
            }
            // The peer may be parked: it has an EOF or an EPIPE to see.
            Kind::PipeRead(p) => {
                p.borrow_mut().readers -= 1;
                unix::notify();
            }
            Kind::PipeWrite(p) => {
                p.borrow_mut().writers -= 1;
                unix::notify();
            }
            Kind::Fifo(p) => {
                {
                    let mut p = p.borrow_mut();
                    p.readers -= 1;
                    p.writers -= 1;
                }
                unix::notify();
            }
            Kind::PtyMaster(n) => tty::pty_close_master(*n),
            Kind::PtySlave(n) => tty::pty_close_slave(*n),
            _ => {}
        }
    }
}

/// The shared state of one pipe: the ring buffer plus how many descriptions
/// are alive on each end (a `dup` / a fork clone shares a description, so
/// it does not count twice).  Visible to the crate so both ABIs' write
/// implementations can carry the `Kind::Pipe*` payload around; the fields
/// stay inside this module.
pub(crate) struct Pipe {
    buf: VecDeque<u8>,
    readers: u32,
    writers: u32,
    /// Opens so far of each end: how a FIFO's open() sees a peer that came
    /// and went while it was parked.
    r_opens: u32,
    w_opens: u32,
    /// The FIFO node (mount, inode) behind it, None for pipe().
    node: Option<(u32, u64)>,
    /// The inode number: the node's, or one of its own.
    id: u64,
}

impl Pipe {
    fn new(node: Option<(u32, u64)>) -> Pipe {
        static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
        let id = node.map_or_else(|| NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed), |n| n.1);
        Pipe { buf: VecDeque::new(), readers: 0, writers: 0, r_opens: 0, w_opens: 0, node, id }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if let Some(key) = self.node {
            fifo::gone(key);
        }
    }
}

/// One slot of the per-process table: the shared description plus the one
/// property that belongs to the *number* -- FD_CLOEXEC (phase 3.1).
struct Slot {
    desc: Rc<FileDesc>,
    cloexec: bool,
}

/// The table proper: fd numbers are indices, 0/1/2 = stdio.  A process
/// reaches it through the `FdTable` handle below.
pub struct FdInner {
    slots: Vec<Option<Slot>>,
}

/// The per-process fd table (phase 4.2: a handle).  A plain process owns its
/// table alone; the threads of a group (CLONE_FILES) hold several handles on
/// ONE table, so an open() in one thread is visible in the others.  The
/// handle dereferences to the table, which keeps every `cur.fds.xxx()` call
/// site as it was.  The kernel is not preemptible and runs on one CPU, and
/// no table method parks while it holds the borrow (descriptions are cloned
/// out first), so the unchecked interior access is sound -- the same rule
/// the shared `Rc<FileDesc>` themselves rely on.
pub struct FdTable {
    inner: Rc<core::cell::UnsafeCell<FdInner>>,
}

impl core::ops::Deref for FdTable {
    type Target = FdInner;
    fn deref(&self) -> &FdInner {
        // SAFETY: see the type's comment.
        unsafe { &*self.inner.get() }
    }
}

impl core::ops::DerefMut for FdTable {
    fn deref_mut(&mut self) -> &mut FdInner {
        // SAFETY: see the type's comment.
        unsafe { &mut *self.inner.get() }
    }
}

impl FdTable {
    fn wrap(t: FdInner) -> FdTable {
        FdTable { inner: Rc::new(core::cell::UnsafeCell::new(t)) }
    }

    /// A fresh table with stdin/stdout/stderr on the console -- three
    /// separate descriptions, like any unix boot (a dup of one of them
    /// would share the flags; here stdout and stderr stay independent).
    pub fn with_stdio() -> FdTable {
        FdTable::wrap(FdInner::with_stdio())
    }

    /// What `fork` hands the child: the same descriptions (Rc bumps), so
    /// the child and the parent share file offsets and pipe ends -- and the
    /// same FD_CLOEXEC marks on the numbers (POSIX keeps them).  A separate
    /// table: closing a number in one leaves the other alone.
    pub fn fork_copy(&self) -> FdTable {
        FdTable::wrap(FdInner::fork_copy(self))
    }

    /// Another handle on the SAME table (CLONE_FILES, a new thread).
    pub fn share(&self) -> FdTable {
        FdTable { inner: self.inner.clone() }
    }

    /// Death closes the descriptors -- but only the last handle of a shared
    /// table may: a thread's end must not close what its siblings still
    /// use.  A non-last handle just lets go of the table.
    pub fn release(&mut self) {
        if Rc::strong_count(&self.inner) > 1 {
            self.inner = Rc::new(core::cell::UnsafeCell::new(FdInner { slots: Vec::new() }));
        } else {
            // SAFETY: see the type's comment (sole handle, one CPU).
            unsafe { (*self.inner.get()).release_all() };
        }
    }
}

impl FdInner {
    fn with_stdio() -> FdInner {
        let mk = |f| Some(Slot { desc: Rc::new(FileDesc::new(Kind::Console, f)), cloexec: false });
        FdInner { slots: alloc::vec![mk(O_READ), mk(O_WRITE), mk(O_WRITE)] }
    }

    fn fork_copy(&self) -> FdInner {
        FdInner {
            slots: self
                .slots
                .iter()
                .map(|s| s.as_ref().map(|x| Slot { desc: x.desc.clone(), cloexec: x.cloexec }))
                .collect(),
        }
    }

    /// The description behind `fd`, if the slot is occupied.
    fn get(&self, fd: usize) -> Option<Rc<FileDesc>> {
        self.slots.get(fd).and_then(|s| s.as_ref().map(|x| x.desc.clone()))
    }

    /// (number, what it is) for every occupied slot (phase 3.3.6): the
    /// /proc/<pid>/fd listing and its fd/N symlinks.  A file answers the
    /// path it was opened from, a device its node, a pipe end "pipe".
    fn snapshot_names(&self) -> Vec<(usize, String)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let s = s.as_ref()?;
                let name = match &s.desc.kind {
                    Kind::Vfs(_) => {
                        s.desc.path.clone().unwrap_or_else(|| String::from("?"))
                    }
                    Kind::Console => String::from("/dev/console"),
                    Kind::VgaTty => String::from("/dev/tty0"),
                    Kind::Serial => String::from("/dev/ttyS0"),
                    Kind::PtyMaster(_) => String::from("/dev/ptmx"),
                    Kind::PtySlave(n) => alloc::format!("/dev/pts/{}", n),
                    Kind::DevNull => String::from("/dev/null"),
                    Kind::DevZero => String::from("/dev/zero"),
                    Kind::DevFull => String::from("/dev/full"),
                    Kind::DevRandom(true) => String::from("/dev/random"),
                    Kind::DevRandom(false) => String::from("/dev/urandom"),
                    Kind::Drm(_) => String::from("/dev/dri/card0"),
                    Kind::Vt(h) => alloc::format!("/dev/tty{}", h.num()),
                    Kind::Evdev(e) => alloc::format!("/dev/input/event{}", e.dev()),
                    Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::Fifo(_) => String::from("pipe"),
                    Kind::Unix(_) => unix::proc_name(),
                    Kind::Inet(_) => inet::proc_name(),
                    Kind::Epoll(_) => String::from("anon_inode:[eventpoll]"),
                    Kind::EventFd(_) => String::from("anon_inode:[eventfd]"),
                    Kind::TimerFd(_) => String::from("anon_inode:[timerfd]"),
                    Kind::SignalFd(_) => String::from("anon_inode:[signalfd]"),
                    Kind::Inotify(_) => String::from("anon_inode:inotify"),
                };
                Some((i, name))
            })
            .collect()
    }

    /// Install at the lowest free number (like every unix); -EMFILE's worth
    /// of a full table is the caller's problem.
    fn install(&mut self, d: Rc<FileDesc>, cloexec: bool) -> Option<usize> {
        if let Some(i) = self.slots.iter().position(|s| s.is_none()) {
            self.slots[i] = Some(Slot { desc: d, cloexec });
            return Some(i);
        }
        if self.slots.len() >= MAX_FDS {
            return None;
        }
        self.slots.push(Some(Slot { desc: d, cloexec }));
        Some(self.slots.len() - 1)
    }

    /// Install `d` at exactly `new` (the dup2 / F_DUPFD contract): the
    /// table grows with empty slots when needed, an occupied target is
    /// *replaced* (its old description drops a reference).  False past
    /// MAX_FDS.  The new number starts without FD_CLOEXEC (POSIX).
    fn install_at(&mut self, new: usize, d: Rc<FileDesc>) -> bool {
        if new >= MAX_FDS {
            return false;
        }
        while self.slots.len() <= new {
            self.slots.push(None);
        }
        if let Some(old) = self.slots[new].replace(Slot { desc: d, cloexec: false }) {
            reclock::closed(self, &old.desc);
        }
        true
    }

    /// Release `fd`'s slot; false (and untouched) when it was not open.
    fn close(&mut self, fd: usize) -> bool {
        match self.slots.get_mut(fd) {
            Some(slot @ Some(_)) => {
                let old = slot.take();
                if let Some(old) = old {
                    reclock::closed(self, &old.desc);
                }
                true
            }
            _ => false,
        }
    }

    /// The FD_CLOEXEC mark of `fd` (fcntl F_GETFD).
    fn cloexec_of(&self, fd: usize) -> Option<bool> {
        self.slots.get(fd).and_then(|s| s.as_ref().map(|x| x.cloexec))
    }

    /// Set / clear it (fcntl F_SETFD).
    fn set_cloexec(&mut self, fd: usize, on: bool) -> bool {
        match self.slots.get_mut(fd) {
            Some(Some(s)) => {
                s.cloexec = on;
                true
            }
            _ => false,
        }
    }

    /// `execve` (phase 3.1): close every number marked FD_CLOEXEC, keep the
    /// rest as POSIX says.  Returns how many were closed.
    pub fn close_exec(&mut self) -> usize {
        let mut n = 0;
        for i in 0..self.slots.len() {
            if matches!(&self.slots[i], Some(x) if x.cloexec) {
                self.close(i);
                n += 1;
            }
        }
        n
    }

    /// Drop every description the table holds (death closes all
    /// descriptors: the last clone of each is what closes the file / pipe
    /// end).  Leaves the table empty; a zombie holds nothing open.
    fn release_all(&mut self) {
        reclock::table_gone(self);
        self.slots.clear();
    }
}

/// A table dropped without `release`: a new one may get its address.
impl Drop for FdInner {
    fn drop(&mut self) {
        reclock::table_gone(self);
    }
}

// ---------------------------------------------------- user memory helpers

/// Copy `data` to user memory at `buf + done` (the read() direction):
/// copy-on-write pages are resolved first, then the plain write.
pub(crate) fn copy_out(buf: u64, done: usize, data: &[u8]) -> bool {
    let Some(cur) = process::current() else { return false };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return false };
    let at = buf + done as u64;
    aspace.write(at, data, false)
}

/// Copy `n` bytes from user memory at `buf + done` into `into` (the write()
/// direction).  Returns false when the page is not readable.
pub(crate) fn copy_in(buf: u64, done: usize, into: &mut [u8]) -> bool {
    let Some(cur) = process::current() else { return false };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return false };
    aspace.read(buf + done as u64, into)
}

/// A zeroed heap buffer of `len` bytes, at most `BULK`; None when the
/// kernel heap is exhausted.
pub(crate) fn bulk_buf(len: usize) -> Option<Vec<u8>> {
    let n = len.min(BULK);
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, 0);
    Some(v)
}

/// Between two chunks of a file read or write, `done` bytes in: let the others
/// run now and then.  True when the process has been killed meanwhile, and the
/// call should end with what it did.
pub(crate) fn breathe(done: usize) -> bool {
    if done == 0 || done % BREATHE != 0 {
        return false;
    }
    process::yield_current();
    crate::user::signal::dying()
}

/// The evdev open behind descriptor `fd` of the current process, if it is one.
pub fn evdev_file_of(fd: usize) -> Option<Rc<crate::input::EvFile>> {
    let d = process::current()?.fds.get(fd)?;
    match &d.kind {
        Kind::Evdev(f) => Some(f.clone()),
        _ => None,
    }
}

/// The DRM open behind descriptor `fd` of the current process, if it is one.
pub fn drm_file_of(fd: usize) -> Option<Rc<crate::drm::DrmFile>> {
    let d = process::current()?.fds.get(fd)?;
    match &d.kind {
        Kind::Drm(f) => Some(f.clone()),
        _ => None,
    }
}

/// Read the NUL-terminated string at user address `ptr` and make it the
/// absolute path the *process* sees (its own cwd, phase 3.1).  Shared by
/// every path-taking syscall of this file.
pub(crate) fn user_path(ptr: u64) -> Result<String, i64> {
    let got: Result<String, i64> = {
        let Some(cur) = process::current() else { return Err(-EFAULT) };
        let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return Err(-EFAULT) };
        match crate::user::syscall::read_user_cstr(aspace, ptr, 255) {
            Ok(v) => match String::from_utf8(v) {
                Ok(s) => Ok(s),
                Err(_) => Err(-ENOENT), // like execve: a non-utf8 path is a no-such-file
            },
            Err(-7) => Err(-ENAMETOOLONG), // E2BIG from the reader = path too long
            Err(e) => Err(e),
        }
    };
    let path = match got {
        Ok(p) => p,
        Err(e) => return Err(e),
    };
    if path.is_empty() {
        return Err(-ENOENT);
    }
    Ok(process::abs_current(&path))
}

/// Read the NUL-terminated string at user address `ptr` *verbatim* -- no
/// cwd join, no normalization.  The symlink target is the one path-shaped
/// argument that must reach the file system exactly as the caller wrote
/// it (a relative target stays relative).
fn user_string(ptr: u64) -> Result<String, i64> {
    let Some(cur) = process::current() else { return Err(-EFAULT) };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return Err(-EFAULT) };
    match crate::user::syscall::read_user_cstr(aspace, ptr, 255) {
        Ok(v) => match String::from_utf8(v) {
            Ok(s) => Ok(s),
            Err(_) => Err(-EINVAL), // like user_path: a non-utf8 string is not a path
        },
        Err(-7) => Err(-ENAMETOOLONG),
        Err(e) => Err(e),
    }
}

fn uptime_ms() -> u64 {
    crate::hw::tick::uptime_ms()
}

/// Park ~20 ms (see the header): refs into the process table must be gone
/// before the call -- the switch may move the table (another process fork).
fn park_once() {
    // Registered while parked so a socket event can wake us at once
    // (unix::notify) instead of at the next quantum.
    let pid = process::getpid();
    unix::parked_enter(pid);
    // A packet wakes those who looked at a network socket.
    let net = inet::LOOKED.swap(false, core::sync::atomic::Ordering::Relaxed);
    if net {
        crate::net::wait_begin(pid);
    }
    process::sleep_current(PARK_MS);
    if net {
        crate::net::wait_end(pid);
    }
    unix::parked_leave(pid);
    // Input that arrived while we slept may owe a SIGIO to somebody.
    sigio::scan();
}

// -------------------------------------------------------------- read

/// `read(fd, buf, len)` (syscall 13): up to 4096 bytes per call, chunked
/// through a kernel scratch buffer.  A short count is returned as is; 0 on
/// a VFS EOF or the /dev/null EOF; -EAGAIN after 10 s of nothing to read,
/// or at once with O_NONBLOCK.
pub fn sys_read(fd: u64, buf: u64, len: u64) -> i64 {
    let want = len.min(MAX_RW_FILE as u64) as usize;
    let desc = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(d) = cur.fds.get(fd as usize) else { return -EBADF };
        d
    };
    if desc.flags() & O_READ == 0 {
        return -EBADF; // opened write-only: not a descriptor to read from
    }
    let len = if matches!(&desc.kind, Kind::Vfs(_)) { want } else { want.min(MAX_RW) };
    if len == 0 {
        return 0;
    }
    match &desc.kind {
        Kind::Vfs(slot) => read_vfs(*slot, buf, len),
        Kind::Console | Kind::VgaTty | Kind::Vt(_) => read_tty(tty::Term::Console, &desc, buf, len),
        Kind::Serial => read_tty(tty::Term::Serial, &desc, buf, len),
        Kind::PtySlave(n) => read_pty_slave(*n, &desc, buf, len),
        Kind::PtyMaster(n) => read_pty_master(*n, &desc, buf, len),
        Kind::DevNull => 0, // EOF: the buffer is not even looked at
        Kind::DevZero | Kind::DevFull => read_zero(buf, len),
        Kind::DevRandom(blocking) => read_random(*blocking, desc.flags() & O_NONBLOCK != 0, buf, len),
        Kind::Drm(f) => crate::drm::read(f, buf, len, desc.flags() & O_NONBLOCK != 0),
        Kind::Evdev(f) => crate::input::read(f, buf, len, desc.flags() & O_NONBLOCK != 0),
        Kind::PipeRead(p) | Kind::Fifo(p) => read_pipe(p, &desc, buf, len),
        Kind::PipeWrite(_) => -EBADF,
        Kind::Unix(s) => unix::read(s, &desc, buf, len),
        Kind::Inet(s) => inet::read(s, &desc, buf, len),
        Kind::Epoll(_) => -EINVAL,
        Kind::EventFd(c) => eventfd::read(c, &desc, buf, len),
        Kind::TimerFd(t) => timerfd::read(t, &desc, buf, len),
        Kind::SignalFd(m) => signalfd::read(m, &desc, buf, len),
        Kind::Inotify(g) => inotify::read(g, &desc, buf, len),
    }
}

fn read_vfs(slot: usize, buf: u64, len: usize) -> i64 {
    let Some(mut chunk) = bulk_buf(len) else { return -12 }; // -ENOMEM
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(chunk.len());
        let got = match crate::fs::fsys::vfs().read(slot, &mut chunk[..n]) {
            Ok(0) => break, // EOF
            Ok(k) => k,
            Err(e) => return if done > 0 { done as i64 } else { -fs_errno(e) },
        };
        if !copy_out(buf, done, &chunk[..got]) {
            // Nothing of this chunk is reported: its bytes stay unread.
            let _ = crate::fs::fsys::vfs().seek(slot, Whence::Cur(-(got as i64)));
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        done += got;
        if breathe(done) {
            break;
        }
    }
    done as i64
}

/// Wait until the CSPRNG is seeded (what getrandom(2) and /dev/random do
/// before the first 128 bits of entropy).  0 once seeded, -EAGAIN for a
/// non-blocking caller, -EINTR on a signal.
fn wait_seeded(nonblock: bool) -> i64 {
    while !crate::random::is_seeded() {
        if nonblock {
            return -EAGAIN;
        }
        if crate::user::signal::interrupt_pending() {
            return -EINTR;
        }
        crate::user::process::sleep_current(10);
    }
    0
}

/// Fill the caller's buffer from the CSPRNG, in bounded chunks.
fn fill_random(buf: u64, len: usize) -> i64 {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(CHUNK);
        crate::random::fill(&mut chunk[..n]);
        if !copy_out(buf, done, &chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        done += n;
    }
    for b in chunk.iter_mut() {
        // SAFETY: wipe the scratch copy of the random bytes.
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    done as i64
}

fn read_random(blocking: bool, nonblock: bool, buf: u64, len: usize) -> i64 {
    if blocking {
        let r = wait_seeded(nonblock);
        if r < 0 {
            return r;
        }
    }
    fill_random(buf, len)
}

/// A write to /dev/random stirs the bytes into the pool (no credit).
pub(crate) fn write_random(buf: u64, len: usize) -> i64 {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(CHUNK);
        if !copy_in(buf, done, &mut chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        crate::random::add_bytes(&chunk[..n]);
        done += n;
    }
    done as i64
}

/// `getrandom(buf, len, flags)` (syscall 73): Linux's flags -- GRND_NONBLOCK
/// (1), GRND_RANDOM (2, same pool here), GRND_INSECURE (4: do not wait for
/// the seed).  Blocks until the generator is seeded unless told not to;
/// returns the bytes written (at most 256 per call, like a /dev/random read
/// on Linux, for GRND_RANDOM; 32 MiB otherwise).
pub fn sys_getrandom(buf: u64, len: u64, flags: u64) -> i64 {
    use crate::random::{GRND_INSECURE, GRND_NONBLOCK, GRND_RANDOM};
    if flags & !(GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE) != 0 {
        return -EINVAL;
    }
    // INSECURE and RANDOM contradict each other.
    if flags & GRND_INSECURE != 0 && flags & GRND_RANDOM != 0 {
        return -EINVAL;
    }
    let cap: u64 = if flags & GRND_RANDOM != 0 { 256 } else { 32 << 20 };
    let n = len.min(cap) as usize;
    if n == 0 {
        return 0;
    }
    if flags & GRND_INSECURE == 0 {
        let r = wait_seeded(flags & GRND_NONBLOCK != 0);
        if r < 0 {
            return r;
        }
    }
    fill_random(buf, n)
}

fn read_zero(buf: u64, len: usize) -> i64 {
    let zeros = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(CHUNK);
        if !copy_out(buf, done, &zeros[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        done += n;
    }
    done as i64
}

/// Deliver a completed console read to user memory.
fn console_deliver(buf: u64, chunk: &[u8], got: usize) -> i64 {
    // TEMP instrumentation: locate the burst-typing stall.
    // crate::kprintln!("[dlv] t={} buf={:#x} got={}", uptime_ms(), buf, got);
    let r = if copy_out(buf, 0, &chunk[..got]) { got as i64 } else { -EFAULT };
    // crate::kprintln!("[dlv] -> {}", r);
    r
}

fn read_tty(which: tty::Term, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    let nonblock = desc.flags() & O_NONBLOCK != 0;
    let mut start = uptime_ms();
    let entered = start;
    let want = len.min(CHUNK);
    let mut chunk = [0u8; CHUNK];
    let wname = match which {
        tty::Term::Console => "console",
        tty::Term::Serial => "serial",
        tty::Term::Pty(_) => "pty",
    };
    // crate::kprintln!(
    //     "[tty] t={} read pid={} {} fd_nonblock={} len={}",
    //     uptime_ms(),
    //     process::getpid(),
    //     wname,
    //     nonblock,
    //     len
    // );
    // The tty's ^C fallback target while we are the parked reader.
    // The reader is named by its *process* (phase 4.2): the ^C fallback
    // sends it a kill(), whose target is a process id.
    tty::set_reader(which, process::tgid());
    let mut iters = 0u64;
    loop {
        // Trace the queue state on the first few iterations, then stale-loop
        // every 128TH so an unwrap stall is visible without flooding serial.
        iters += 1;
        if iters <= 3 || iters % 128 == 0 {
            let (raw, lines) = tty::queue_depths(which);
            // crate::kprintln!(
            //     "[ttyq] iter={} raw={} lines={} hw={}",
            //     iters, raw, lines, tty::hardware_pending(which)
            // );
        }
        // Drain what arrived (echo, line assembly, ISIG) and take one
        // completed piece: a canonical read answers a whole line, a raw
        // read whatever is queued (user/tty.rs, phase 3.3).
        tty::pump_term(which);
        // crate::kprintln!("[rd] t={} iters={} post-pump", uptime_ms(), iters); // TEMP
        if let Some(got) = tty::take(which, &mut chunk[..want]) {
            tty::set_reader(which, 0);
            // crate::kprintln!("[rd] post-take got={}", got); // TEMP
            if got == 0 {
                // crate::kprintln!(
                //     "[tty] eof pid={} {} (canon test: line completed empty)",
                //     process::getpid(),
                //     wname
                // );
            }
            return console_deliver(buf, &chunk, got); // got == 0: the ^D end of file
        }
        if let tty::Term::Pty(n) = which {
            if !tty::pty_master_alive(n) {
                tty::set_reader(which, 0);
                return -EIO;
            }
        }
        // VMIN = 0: a dry terminal answers 0, before O_NONBLOCK has its say
        // when there is nothing to wait for (Linux's n_tty_read order).
        let dry = tty::dry_wait(which);
        if dry.is_some_and(|t| t == 0 || (!nonblock && uptime_ms() - entered >= t)) {
            tty::set_reader(which, 0);
            return 0;
        }
        if !nonblock && signal::interrupt_pending() {
            // A deliverable signal came in: hand the wait back (the
            // dispatcher runs the handler right after this return).
            tty::set_reader(which, 0);
            return -EINTR;
        }
        if nonblock {
            tty::set_reader(which, 0);
            return -EAGAIN;
        }
        if uptime_ms() - start >= WAIT_MAX_MS {
            // A blocking tty read waits until data, a signal or ^D: an
            // -EAGAIN here is read as end of file by mlibc and kills every
            // idle login after ten seconds.  The house cap only bounds one
            // park at a time, so re-arm it (the same rule as poll/select).
            start = uptime_ms();
        }
        // crate::kprintln!("[rd] iters={} parking", iters); // TEMP
        park_once();
    }
}

/// Read from the slave end of pseudoterminal `n`: the ordinary line
/// discipline, with EIO once the master is gone (Linux's pty hangup).
fn read_pty_slave(n: usize, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    read_tty(tty::Term::Pty(n), desc, buf, len)
}

/// Read from the master end: bytes the slave wrote or echoed, EIO once no
/// slave is open (and nothing is left queued).
fn read_pty_master(n: usize, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    let nonblock = desc.flags() & O_NONBLOCK != 0;
    let want = len.min(CHUNK);
    let mut chunk = [0u8; CHUNK];
    let mut start = uptime_ms();
    loop {
        if let Some(got) = tty::pty_master_take(n, &mut chunk[..want]) {
            if got > 0 {
                return console_deliver(buf, &chunk, got);
            }
        }
        if !tty::pty_slave_alive(n) {
            return -EIO;
        }
        if !nonblock && signal::interrupt_pending() {
            return -EINTR;
        }
        if nonblock {
            return -EAGAIN;
        }
        if uptime_ms() - start >= WAIT_MAX_MS {
            // A blocking pty read waits until data, hangup or signal: the
            // house cap re-arms, like read_tty's loop.
            start = uptime_ms();
        }
        park_once();
    }
}

fn read_pipe(pipe: &Rc<RefCell<Pipe>>, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    let nonblock = desc.flags() & O_NONBLOCK != 0;
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    loop {
        // FIFO: bytes leave in the order they were written.  Take at most
        // one chunk out per pass, then deliver it to user memory.
        let buffered = pipe.borrow().buf.len();
        if buffered > 0 {
            let take = buffered.min(len - done).min(CHUNK);
            {
                let mut p = pipe.borrow_mut();
                for i in 0..take {
                    chunk[i] = p.buf.pop_front().unwrap_or(0);
                }
            }
            if !copy_out(buf, done, &chunk[..take]) {
                return if done > 0 { done as i64 } else { -EFAULT };
            }
            if buffered == PIPE_CAPACITY {
                unix::notify(); // a writer may be waiting for room
            }
            done += take;
            if done == len {
                return done as i64;
            }
            continue; // the buffer may hold more than a chunk
        }
        // Drained: whatever was there goes home now, short count or not.
        if done > 0 {
            return done as i64;
        }
        // Empty: EOF when no writer is left, otherwise wait for one.
        if pipe.borrow().writers == 0 {
            return 0;
        }
        if !nonblock && signal::interrupt_pending() {
            return -EINTR;
        }
        if nonblock {
            return -EAGAIN;
        }
        // For as long as it takes: a blocking read has no -EAGAIN to give,
        // the caller would take it for an error (`curl ... | sha256sum`).
        park_once();
    }
}

// -------------------------------------------------------------- write

/// `write(fd, buf, len)` (syscall 1): same shape as read.  Console writes
/// are sanitised (no terminal escapes from ring 3); /dev/null and /dev/zero
/// swallow after validating the buffer; a pipe write blocks when
/// the buffer is full, answers -EAGAIN at once with O_NONBLOCK, and meets
/// the SIGPIPE rule when no reader is left (phase 3.1: terminate by
/// default, -EPIPE with the signal ignored or caught).
pub fn sys_write(fd: u64, buf: u64, len: u64) -> i64 {
    let want = len.min(MAX_RW_FILE as u64) as usize;
    let desc = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(d) = cur.fds.get(fd as usize) else { return -EBADF };
        d
    };
    if desc.flags() & O_WRITE == 0 {
        return -EBADF;
    }
    let whole = matches!(&desc.kind, Kind::Vfs(_) | Kind::PipeWrite(_) | Kind::Fifo(_));
    let len = if whole { want } else { want.min(MAX_RW) };
    if len == 0 {
        return 0;
    }
    match &desc.kind {
        Kind::Vfs(slot) => write_vfs(*slot, buf, len),
        Kind::Console => write_console(buf, len),
        Kind::VgaTty | Kind::Vt(_) => write_vga(buf, len),
        Kind::Serial => write_serial(buf, len),
        Kind::PtyMaster(n) => write_pty_master(*n, buf, len),
        Kind::PtySlave(n) => write_pty_slave(*n, &desc, buf, len),
        // The sinks still validate the buffer (an unreadable pointer is
        // -EFAULT, like on any unix) before reporting success.
        Kind::DevNull | Kind::DevZero => write_sink(buf, len),
        Kind::DevRandom(_) => write_random(buf, len),
        // A DRM fd has no write(): commands go through ioctl (Linux: EINVAL).
        Kind::Drm(_) => -EINVAL,
        Kind::Evdev(f) => crate::input::write(f, buf, len),
        // /dev/full: the write no disk could make.
        Kind::DevFull => {
            let mut chunk = [0u8; CHUNK];
            if !copy_in(buf, 0, &mut chunk) {
                return -EFAULT;
            }
            -ENOSPC
        }
        Kind::PipeWrite(p) | Kind::Fifo(p) => write_pipe(p, &desc, buf, len),
        Kind::PipeRead(_) => -EBADF,
        Kind::Unix(s) => unix::write(s, &desc, buf, len),
        Kind::Inet(s) => inet::write(s, &desc, buf, len),
        Kind::Epoll(_) => -EINVAL,
        Kind::EventFd(c) => eventfd::write(c, &desc, buf, len),
        Kind::TimerFd(_) => -EINVAL, // a timerfd is read-only, like on Linux
        Kind::SignalFd(_) => -EINVAL, // so is a signalfd
        Kind::Inotify(_) => -EBADF, // open for reading only
    }
}

/// The VFS write primitive behind both ABIs' `write` (this file for
/// PrismOS, linux/user/fd.rs for Linux): chunk the buffer through user
/// memory onto the open VFS slot.
pub(crate) fn write_vfs(slot: usize, buf: u64, len: usize) -> i64 {
    let Some(mut chunk) = bulk_buf(len) else { return -12 }; // -ENOMEM
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(chunk.len());
        if !copy_in(buf, done, &mut chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        // O_APPEND: the VFS slot re-reads the size on every write.
        let put = match crate::fs::fsys::write_behind(slot, &chunk[..n]) {
            Ok(0) => return if done > 0 { done as i64 } else { -fs_errno(FsError::NoSpace) },
            Ok(k) => k,
            Err(e) => return if done > 0 { done as i64 } else { -fs_errno(e) },
        };
        done += put;
        if breathe(done) {
            break;
        }
    }
    done as i64
}

/// The console write primitive behind both ABIs' `write`.
pub(crate) fn write_console(buf: u64, len: usize) -> i64 {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(CHUNK);
        if !copy_in(buf, done, &mut chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        crate::console::write_bytes(&chunk[..n]);
        done += n;
    }
    done as i64
}

/// The console terminal's writes (phase 3.3.5): the text screen and
/// only it -- the sanitised write_bytes path minus its serial tee, which
/// is what keeps a console session's prompt off ttyS0 (the serial session
/// is busy answering the same keystrokes there itself).
pub(crate) fn write_vga(buf: u64, len: usize) -> i64 {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(CHUNK);
        if !copy_in(buf, done, &mut chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        crate::console::write_local(&chunk[..n]);
        done += n;
    }
    done as i64
}

/// The serial terminal's writes (phase 3.3.5): raw bytes to COM1 with
/// the one output translation a terminal needs -- OPOST / ONLCR, newline
/// as CR LF (what the line's own termios asks for).  No sanitiser: a real
/// terminal is exactly where a program may send its escapes.
pub(crate) fn write_serial(buf: u64, len: usize) -> i64 {
    let onlcr = {
        let mut t = [0u8; tty::TERMIOS_LEN];
        tty::get_termios(tty::Term::Serial, &mut t);
        let oflag = u32::from_le_bytes(t[4..8].try_into().unwrap());
        oflag & 0o1 != 0 && oflag & 0o4 != 0
    };
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(CHUNK);
        if !copy_in(buf, done, &mut chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        for &b in &chunk[..n] {
            if b == b'\n' && onlcr {
                crate::arch::serial::write_byte(b'\r');
            }
            crate::arch::serial::write_byte(b);
        }
        done += n;
    }
    done as i64
}

/// Write on the master end: the bytes are the slave's *input*, fed through
/// the line discipline (canonical assembly, echo, ISIG).
pub(crate) fn write_pty_master(n: usize, buf: u64, len: usize) -> i64 {
    if !tty::pty_slave_alive(n) {
        return -EIO;
    }
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let k = (len - done).min(CHUNK);
        if !copy_in(buf, done, &mut chunk[..k]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        tty::pty_input(n, &chunk[..k]);
        done += k;
    }
    done as i64
}

/// Write on the slave end: the terminal's own output, translated by OPOST /
/// ONLCR into the master's queue (a full queue parks, like a pipe).
pub(crate) fn write_pty_slave(n: usize, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    let nonblock = desc.flags() & O_NONBLOCK != 0;
    let start = uptime_ms();
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    loop {
        if !tty::pty_master_alive(n) {
            return if done > 0 { done as i64 } else { -EIO };
        }
        while done < len {
            let k = (len - done).min(CHUNK);
            if !copy_in(buf, done, &mut chunk[..k]) {
                return if done > 0 { done as i64 } else { -EFAULT };
            }
            let put = tty::pty_slave_write(n, &chunk[..k]);
            done += put;
            if put < k {
                break;
            }
        }
        if done == len {
            return done as i64;
        }
        if !nonblock && signal::interrupt_pending() {
            return if done > 0 { done as i64 } else { -EINTR };
        }
        if nonblock {
            return if done > 0 { done as i64 } else { -EAGAIN };
        }
        if uptime_ms() - start >= WAIT_MAX_MS {
            return if done > 0 { done as i64 } else { -EAGAIN };
        }
        park_once();
    }
}

/// /dev/null and /dev/zero: validate the whole buffer, report it written.
pub(crate) fn write_sink(buf: u64, len: usize) -> i64 {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(CHUNK);
        if !copy_in(buf, done, &mut chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        done += n;
    }
    done as i64
}

/// The pipe-write primitive behind both ABIs' `write` (blocking, interruptible,
/// the SIGPIPE rule inside).
pub(crate) fn write_pipe(pipe: &Rc<RefCell<Pipe>>, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    let nonblock = desc.flags() & O_NONBLOCK != 0;
    let mut chunk = [0u8; CHUNK];
    let mut done = 0usize;
    loop {
        // A readerless pipe refuses the write no matter the space (POSIX
        // EPIPE beats a wedged writer); checked before the space, or a
        // short buffer would swallow it.  Phase 3.1: the refusal is the
        // SIGPIPE rule -- a short count already delivered goes back first,
        // then the signal side (terminate / -EPIPE) plays out.
        if pipe.borrow().readers == 0 {
            return if done > 0 {
                done as i64
            } else {
                signal::pipe_sigpipe() // -EPIPE, or death by signal 13
            };
        }
        let space = PIPE_CAPACITY - pipe.borrow().buf.len();
        if space > 0 {
            let take = space.min(len - done).min(CHUNK);
            if !copy_in(buf, done, &mut chunk[..take]) {
                return if done > 0 { done as i64 } else { -EFAULT };
            }
            let was_empty = {
                let mut p = pipe.borrow_mut();
                let was_empty = p.buf.is_empty();
                p.buf.extend(&chunk[..take]);
                was_empty
            };
            if was_empty {
                unix::notify(); // a reader may be waiting
            }
            done += take;
            if done == len {
                return done as i64;
            }
            continue;
        }
        if nonblock {
            return if done > 0 { done as i64 } else { -EAGAIN };
        }
        if signal::interrupt_pending() {
            return if done > 0 { done as i64 } else { -EINTR };
        }
        park_once();
    }
}

// -------------------------------------------------------------- open/close

/// `open(path, flags, mode)` (syscall 14).  `mode` is read with its tag only,
/// see `OPEN_MODE_TAG`.  Flags are the kernel's own O_ values
/// (see fs/vfs.rs), now including O_NONBLOCK (kept on the description) and
/// O_CLOEXEC (phase 3.1, kept on the fd number).  Relative paths resolve
/// against the *process's* cwd.  Devices resolve through /dev (devfs): the
/// node gives the id, the id gives the descriptor.
pub fn sys_open(path_p: u64, flags: u64, mode: u64) -> i64 {
    sys_openat(at::AT_FDCWD as u64, path_p, flags, mode)
}

/// `openat(dirfd, path, flags, mode)` (syscall 130): `open` with a relative path
/// resolved against `dirfd` (see fd/at.rs).
pub fn sys_openat(dirfd: u64, path_p: u64, flags: u64, mode: u64) -> i64 {
    const KNOWN: u32 = O_READ
        | O_WRITE
        | O_CREATE
        | O_TRUNC
        | O_APPEND
        | O_EXCL
        | O_NONBLOCK
        | O_CLOEXEC
        | O_DIRECTORY
        | O_NOFOLLOW
        | O_PATH;
    // The no-op POSIX names (O_NOCTTY, O_LARGEFILE, O_NOATIME) are dropped,
    // unknown bits are refused rather than guessed (user/open_flags_core.rs).
    let asked = match open_flags_core::intake(flags, KNOWN) {
        Ok(i) => i.bits,
        Err(e) => return e,
    };
    let cloexec = asked & O_CLOEXEC != 0;
    // Description-level flags only.  An O_PATH description keeps no access
    // mode (Linux ignores it there), so read / write answer EBADF.
    let flagbits = if asked & O_PATH != 0 { asked & (O_PATH | O_DIRECTORY | O_NOFOLLOW) } else { asked & !O_CLOEXEC };
    let abs = match at::user_path_at(dirfd, path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if let Some(r) = open_own_fd(&abs, flagbits, cloexec) {
        return r;
    }
    let mask = process::current().map_or(0o022, |p| p.umask);
    let want = if mode >> 32 == OPEN_MODE_TAG { mode as u16 & 0o7777 } else { 0o666 };
    crate::fs::fsys::vfs().create_mode = want & !mask;
    let opened = match crate::fs::fsys::vfs().open_desc(&abs, flagbits) {
        Ok(o) => o,
        Err(e) => return -fs_errno(e),
    };
    let kind = match opened {
        Opened::File(slot) => Kind::Vfs(slot),
        Opened::Fifo(mount, ino) => {
            let desc = match fifo::open((mount, ino), flagbits) {
                Ok(d) => d,
                Err(e) => return e,
            };
            let Some(cur) = process::current() else { return -EFAULT };
            return cur.fds.install(desc, cloexec).map_or(-EMFILE, |fd| fd as i64);
        }
        Opened::Dev(id) => match id {
            // /dev/console: the kernel console, serial tee and all.
            DEV_CONSOLE => Kind::Console,
            // /dev/tty: the controlling terminal of the caller's session
            // (phase 3.3.4).  A session without one gets -ENXIO, POSIX's
            // answer -- the claim is TIOCSCTTY's to make.
            DEV_TTY => {
                let Some(cur) = process::current() else { return -EFAULT };
                // crate::kprintln!(
                //     "[ctty] open /dev/tty pid={} sid={} ctty={}",
                //     cur.pid, cur.sid, cur.ctty
                // );
                match cur.ctty {
                    0 => return -ENXIO,
                    1 => Kind::VgaTty,
                    2 => Kind::Serial,
                    v => {
                        let n = (v - 3) as usize;
                        if n < MAX_PTYS as usize && tty::pty_open_slave(n) {
                            Kind::PtySlave(n)
                        } else {
                            return -ENXIO;
                        }
                    }
                }
            }
            // /dev/ptmx: allocate a pseudoterminal master.
            DEV_PTMX => match tty::pty_alloc() {
                Some(n) => Kind::PtyMaster(n),
                None => return -ENXIO,
            },
            n if (DEV_PTS_BASE..DEV_PTS_BASE + MAX_PTYS).contains(&n) => {
                let pty = (n - DEV_PTS_BASE) as usize;
                if tty::pty_open_slave(pty) {
                    Kind::PtySlave(pty)
                } else {
                    return -ENXIO;
                }
            }
            // /dev/tty0: the console terminal itself (the serial line
            // carries its own session through ttyS0 now, phase 3.3.5).
            DEV_TTY0 => Kind::VgaTty,
            // /dev/ttyS0: the serial terminal, a line discipline of its
            // own on COM1's receive queue (phase 3.3.5).
            DEV_TTYS0 => Kind::Serial,
            // /dev/ttyN: virtual terminal N.
            n if (DEV_TTY1..DEV_TTY1 + N_VT_NODES).contains(&n) => match crate::user::vt::open((n - DEV_TTY1 + 1) as u8) {
                Some(h) => Kind::Vt(h),
                None => return -ENXIO,
            },
            // /dev/input/eventN: evdev.
            n if (DEV_EVENT0..DEV_EVENT0 + N_EVENT_NODES).contains(&n) => {
                match crate::input::open((n - DEV_EVENT0) as usize) {
                    Ok(f) => Kind::Evdev(Rc::new(f)),
                    Err(e) => return e,
                }
            }
            DEV_NULL => Kind::DevNull,
            DEV_ZERO => Kind::DevZero,
            DEV_RANDOM => Kind::DevRandom(true),
            DEV_URANDOM => Kind::DevRandom(false),
            DEV_FULL => Kind::DevFull,
            // /dev/dri/card0: first opener becomes DRM master.
            DEV_DRI_CARD0 => match crate::drm::open() {
                Ok(f) => Kind::Drm(Rc::new(f)),
                Err(e) => return e,
            },
            _ => return -ENODEV, // a node without a device behind it
        },
    };
    let desc = match kind {
        Kind::Vfs(_) => Rc::new(FileDesc::with_path(kind, flagbits, abs)),
        _ => Rc::new(FileDesc::new(kind, flagbits)),
    };
    let Some(cur) = process::current() else { return -EFAULT };
    match cur.fds.install(desc, cloexec) {
        Some(fd) => fd as i64,
        None => -EMFILE,
    }
}

/// Opening /proc/self/fd/N where N is a pipe, a terminal or a socket: what the
/// link says there is no path.  A second number for the same description, as the
/// BSDs do (bash's `>(command)` opens its pipe so).  None: a file, or another path.
fn open_own_fd(path: &str, flags: u32, cloexec: bool) -> Option<i64> {
    let n = own_fd(path)?;
    if flags & (O_PATH | O_NOFOLLOW) != 0 {
        return None;
    }
    if flags & O_DIRECTORY != 0 {
        return Some(-ENOTDIR);
    }
    let cur = process::current()?;
    let desc = cur.fds.get(n)?;
    if flags & (O_READ | O_WRITE) & !desc.flags() != 0 {
        return Some(-EACCES);
    }
    Some(cur.fds.install(desc, cloexec).map_or(-EMFILE, |fd| fd as i64))
}

/// The N of such a path, when it is open here and not a file (which has a path:
/// the link does).  /dev/fd/N and /dev/stdin are no nodes: any N of those.
fn own_fd(path: &str) -> Option<usize> {
    let dev = match path {
        "/dev/stdin" => Some("0"),
        "/dev/stdout" => Some("1"),
        "/dev/stderr" => Some("2"),
        _ => path.strip_prefix("/dev/fd/"),
    };
    let n = match dev {
        Some(n) => n,
        None => {
            let (who, n) = path.strip_prefix("/proc/")?.split_once("/fd/")?;
            if who != "self" && who.parse() != Ok(process::tgid()) {
                return None;
            }
            n
        }
    };
    let n = n.parse().ok()?;
    let desc = process::current()?.fds.get(n)?;
    (dev.is_some() || !matches!(desc.kind, Kind::Vfs(_))).then_some(n)
}

/// `close(fd)` (syscall 15): free the number; when that was the last
/// reference, the description itself is what closes the file / pipe end.
pub fn sys_close(fd: u64) -> i64 {
    let Some(cur) = process::current() else { return -EFAULT };
    if cur.fds.close(fd as usize) {
        0
    } else {
        -EBADF
    }
}

// -------------------------------------------------------------- lseek / dup

/// `lseek(fd, off, whence)` (syscall 16): only a VFS description has an
/// offset to move; pipes and devices answer -ESPIPE.  On a directory the
/// offset is the getdents cursor, so `lseek(fd, 0, SET)` rewinds it (3.1).
pub fn sys_lseek(fd: u64, off: u64, whence: u64) -> i64 {
    let desc = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(d) = cur.fds.get(fd as usize) else { return -EBADF };
        d
    };
    let Kind::Vfs(slot) = &desc.kind else {
        return -ESPIPE;
    };
    // `off` arrives as raw bits: -4 comes through as 2^64-4, so the signed
    // view (CUR / END) is the one the arithmetic wants.  SET keeps it raw.
    let w = match whence {
        0 => Whence::Set(off),
        1 => Whence::Cur(off as i64),
        2 => Whence::End(off as i64),
        _ => return -EINVAL,
    };
    match crate::fs::fsys::vfs().seek(*slot, w) {
        Ok(pos) => pos as i64,
        Err(e) => -fs_errno(e),
    }
}

/// `dup(fd)` (syscall 17): a second number for the *same* description --
/// shared offset, shared flags, the close of one number leaves the other
/// working (that is what dup means on a unix).  The new number carries no
/// FD_CLOEXEC (POSIX; that mark belongs to a number, not a description).
pub fn sys_dup(fd: u64) -> i64 {
    let desc = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(d) = cur.fds.get(fd as usize) else { return -EBADF };
        d
    };
    let Some(cur) = process::current() else { return -EFAULT };
    match cur.fds.install(desc, false) {
        Some(nfd) => nfd as i64,
        None => -EMFILE,
    }
}

/// `dup2(old, new)` (syscall 26, phase 3.1): the description of `old`
/// lands on exactly `new`, whatever occupied it (closed first -- closing
/// 1 and dup2-ing a file onto it is the classic shell redirection trick).
/// `old == new` is a no-op that only checks the number.  The new number
/// starts without FD_CLOEXEC.
pub fn sys_dup2(old: u64, new: u64) -> i64 {
    if old >= MAX_FDS as u64 || new >= MAX_FDS as u64 {
        return -EBADF;
    }
    let Some(cur) = process::current() else { return -EFAULT };
    if old == new {
        return if cur.fds.get(old as usize).is_some() { new as i64 } else { -EBADF };
    }
    let desc = match cur.fds.get(old as usize) {
        Some(d) => d,
        None => return -EBADF,
    };
    let _ = cur.fds.close(new as usize); // an occupied target goes first
    if !cur.fds.install_at(new as usize, desc) {
        return -EBADF; // past MAX_FDS: guarded above, belt and braces
    }
    new as i64
}

// -------------------------------------------------------------- pipe

/// `pipe(int *fds)` (syscall 18): two descriptions on one buffer, installed
/// as `fds[0] = read end, fds[1] = write end` (the POSIX order).  On any
/// failure both are closed again, so the pair is all-or-nothing.
pub fn sys_pipe(ptr: u64) -> i64 {
    let pipe = Rc::new(RefCell::new(Pipe::new(None)));
    {
        let mut p = pipe.borrow_mut();
        (p.readers, p.writers) = (1, 1);
    }
    let r = Rc::new(FileDesc::new(Kind::PipeRead(pipe.clone()), O_READ));
    let w = Rc::new(FileDesc::new(Kind::PipeWrite(pipe), O_WRITE));
    let installed = {
        let Some(cur) = process::current() else { return -EFAULT };
        let rfd = match cur.fds.install(r, false) {
            Some(f) => f,
            None => return -EMFILE,
        };
        match cur.fds.install(w, false) {
            Some(f) => (rfd, f),
            None => {
                cur.fds.close(rfd); // releases the read end (readers -> 0)
                return -EMFILE;
            }
        }
    };
    let (rfd, wfd) = installed;
    let pair = [(rfd as i32).to_le_bytes(), (wfd as i32).to_le_bytes()];
    let ok = copy_out(ptr, 0, &pair[0]) && copy_out(ptr, 4, &pair[1]);
    if !ok {
        // Undo: both ends closed, the peer counts drop together.
        let Some(cur) = process::current() else { return -EFAULT };
        cur.fds.close(rfd);
        cur.fds.close(wfd);
        return -EFAULT;
    }
    0
}

// ------------------------------------------------- stat / fstat (phase 3.1)

/// The x86-64 Linux `struct stat` layout (144 bytes) -- the ABI the future
/// newlib port (phase 3.2) compiles against.  `dev` is 0 (no device
/// numbering yet), `rdev` carries the devfs id of a character device, and
/// the file type shows up in the mode's S_IFMT bits like everywhere.
pub const STAT_SIZE: usize = 144;

/// Serialize one VFS `Stat` (plus a device number for the pipe / device
/// fstat synthetics) into the user layout at `buf`.
fn put_stat(buf: u64, dev: u32, ino: u64, mode_perm: u16, owner: (u32, u32), ftype: &FileType, size: u64, nlink: u32, rdev: u64, blocks: u64, times: (u32, u32, u32)) -> bool {
    let ifmt: u32 = match ftype {
        FileType::Regular => 0o100000,
        FileType::Dir => 0o040000,
        FileType::Symlink => 0o120000,
        FileType::Dev(_) => 0o020000, // character device
        _ => 0o010000,                // fifo / other
    };
    put_stat_ifmt(buf, dev, ino, ifmt, mode_perm, owner, size, nlink, rdev, blocks, times)
}

/// `put_stat` with the file-type bits given outright (a socket has no
/// `FileType` of its own in the VFS).
fn put_stat_ifmt(buf: u64, dev: u32, ino: u64, ifmt: u32, mode_perm: u16, owner: (u32, u32), size: u64, nlink: u32, rdev: u64, blocks: u64, times: (u32, u32, u32)) -> bool {
    let mode = ifmt | (mode_perm as u32 & 0o7777);
    let mut w: Vec<u8> = Vec::with_capacity(STAT_SIZE);
    let mut push = |v: u64| w.extend_from_slice(&v.to_le_bytes());
    push(dev as u64);              // st_dev
    push(ino);                     // st_ino
    push(nlink as u64);            // st_nlink
    push(mode as u64 | ((owner.0 as u64) << 32)); // st_mode (u32) + st_uid (u32)
    push(owner.1 as u64);          // st_gid + __pad0
    push(rdev);                    // st_rdev
    push(size);                    // st_size
    push(4096);                    // st_blksize
    push(blocks);                  // st_blocks (512-byte units)
    // struct timespec = { tv_sec: i64, tv_nsec: i64 } for each of the three times.
    push(times.0 as u64);          // st_atim.tv_sec
    push(0);                       // st_atim.tv_nsec
    push(times.1 as u64);          // st_mtim.tv_sec
    push(0);                       // st_mtim.tv_nsec
    push(times.2 as u64);          // st_ctim.tv_sec
    push(0);                       // st_ctim.tv_nsec
    push(0);
    push(0);
    push(0);                       // __unused[3]
    debug_assert_eq!(w.len(), STAT_SIZE);
    copy_out(buf, 0, &w)
}

/// `stat(path, statbuf)` (syscall 19, phase 3.1 -- dispatched from
/// user/sysc.rs's table but living here with the rest of the fs syscalls).
pub fn sys_stat(path_p: u64, buf: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if let Some(n) = own_fd(&abs) {
        return sys_fstat(n as u64, buf);
    }
    match crate::fs::fsys::vfs().stat(&abs) {
        Ok(st) => {
            let times = (st.atime, st.mtime, st.ctime);
            if put_stat(buf, st.dev, st.ino, st.mode, (st.uid, st.gid), &st.ftype, st.size, st.nlink, dev_rdev(&st.ftype), st.blocks, times) {
                0
            } else {
                -EFAULT
            }
        }
        Err(e) => -fs_errno(e),
    }
}

/// `lstat(path, buf)` (syscall 58, phase 3.3.4): like `stat` but the
/// final symlink is answered as itself -- its own type, mode and length
/// (the target string's), what an `ls -l` needs to show a usr-merge
/// /bin -> usr/bin as the link it is.
pub fn sys_lstat(path_p: u64, buf: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match crate::fs::fsys::vfs().lstat(&abs) {
        Ok(st) => {
            let times = (st.atime, st.mtime, st.ctime);
            if put_stat(buf, st.dev, st.ino, st.mode, (st.uid, st.gid), &st.ftype, st.size, st.nlink, dev_rdev(&st.ftype), st.blocks, times) {
                0
            } else {
                -EFAULT
            }
        }
        Err(e) => -fs_errno(e),
    }
}

/// `rdev` of a devfs node (major 1, like Linux's mem devices: /dev/zero
/// and friends -- the id is the minor).
fn dev_rdev(ftype: &FileType) -> u64 {
    match ftype {
        FileType::Dev(id) => rdev_of_id(*id),
        _ => 0,
    }
}

/// st_rdev of device id `id`: the numbers Linux uses where a program looks
/// (DRM 226, tty 4:N, input 13:64+N; everything else keeps major 1).
fn rdev_of_id(id: u32) -> u64 {
    if id == DEV_DRI_CARD0 {
        crate::drm::DRM_MAJOR << 8
    } else if (DEV_TTY1..DEV_TTY1 + N_VT_NODES).contains(&id) {
        (4 << 8) | (id - DEV_TTY1 + 1) as u64
    } else if id == DEV_TTY0 {
        4 << 8
    } else if id == DEV_RANDOM {
        (1 << 8) | 8 // Linux: 1:8
    } else if id == DEV_URANDOM {
        (1 << 8) | 9 // Linux: 1:9
    } else if (DEV_EVENT0..DEV_EVENT0 + N_EVENT_NODES).contains(&id) {
        (13 << 8) | (64 + id - DEV_EVENT0) as u64
    } else if id == DEV_PTMX {
        (5 << 8) | 2 // Linux: 5:2
    } else if (DEV_PTS_BASE..DEV_PTS_BASE + MAX_PTYS).contains(&id) {
        (136 << 8) | (id - DEV_PTS_BASE) as u64 // Linux: 136:n
    } else {
        (1 << 8) | id as u64
    }
}

/// `fstat(fd, statbuf)` (syscall 20, phase 3.1): the description decides --
/// a VFS slot asks the file system, a device synthesizes its node's stat
/// (what /dev/<name> would answer), a pipe end answers a fifo.
pub fn sys_fstat(fd: u64, buf: u64) -> i64 {
    let desc = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(d) = cur.fds.get(fd as usize) else { return -EBADF };
        d
    };
    match &desc.kind {
        Kind::Vfs(slot) => match crate::fs::fsys::vfs().fstat(*slot) {
            Ok(st) => {
                let times = (st.atime, st.mtime, st.ctime);
                if put_stat(buf, st.dev, st.ino, st.mode, (st.uid, st.gid), &st.ftype, st.size, st.nlink, dev_rdev(&st.ftype), st.blocks, times) {
                    0
                } else {
                    -EFAULT
                }
            }
            Err(e) => -fs_errno(e),
        },
        Kind::Console => put_dev_stat(buf, DEV_CONSOLE, 0o620),
        Kind::VgaTty => put_dev_stat(buf, DEV_TTY0, 0o620),
        Kind::Serial => put_dev_stat(buf, DEV_TTYS0, 0o620),
        Kind::PtyMaster(_) => put_dev_stat(buf, DEV_PTMX, 0o666),
        Kind::PtySlave(n) => put_dev_stat(buf, DEV_PTS_BASE + *n as u32, 0o666),
        Kind::DevNull => put_dev_stat(buf, DEV_NULL, 0o666),
        Kind::DevZero => put_dev_stat(buf, DEV_ZERO, 0o666),
        Kind::DevFull => put_dev_stat(buf, DEV_FULL, 0o666),
        Kind::DevRandom(true) => put_dev_stat(buf, DEV_RANDOM, 0o666),
        Kind::DevRandom(false) => put_dev_stat(buf, DEV_URANDOM, 0o666),
        Kind::Drm(_) => put_dev_stat(buf, DEV_DRI_CARD0, 0o660),
        Kind::Vt(h) => put_dev_stat(buf, DEV_TTY1 + h.num() as u32 - 1, 0o620),
        Kind::Evdev(e) => put_dev_stat(buf, DEV_EVENT0 + e.dev() as u32, 0o660),
        // A pipe end fstats as a fifo: no size (the buffered
        // byte count is a snapshot nobody promises).
        Kind::Unix(_) | Kind::Inet(_) => {
            if put_stat_ifmt(buf, 0, 0, unix::S_IFSOCK, 0o777, (0, 0), 0, 1, 0, 0, (0, 0, 0)) {
                0
            } else {
                -EFAULT
            }
        }
        // (a number each: diff takes two files with the same one for one file)
        Kind::PipeRead(p) | Kind::PipeWrite(p) | Kind::Fifo(p) => {
            if put_stat(buf, 0, p.borrow().id, 0o600, (0, 0), &FileType::Other, 0, 1, 0, 0, (0, 0, 0)) {
                0
            } else {
                -EFAULT
            }
        }
        Kind::Epoll(_)
        | Kind::EventFd(_)
        | Kind::TimerFd(_)
        | Kind::SignalFd(_)
        | Kind::Inotify(_) => {
            if put_stat(buf, 0, 0, 0o600, (0, 0), &FileType::Other, 0, 1, 0, 0, (0, 0, 0)) {
                0
            } else {
                -EFAULT
            }
        }
    }
}

fn put_dev_stat(buf: u64, id: u32, mode: u16) -> i64 {
    let now = crate::fs::vfs::now();
    let ftype = FileType::Dev(id);
    let rdev = rdev_of_id(id);
    if put_stat(buf, 0, id as u64, mode, (0, 0), &ftype, 0, 1, rdev, 0, (now, now, now)) {
        0
    } else {
        -EFAULT
    }
}

// ------------------------------------------------- fcntl (phase 3.1)

/// `fcntl(fd, cmd, arg)` (syscall 27): F_DUPFD (dup at the lowest number
/// >= arg) and F_DUPFD_CLOEXEC (the same walk, but the new number arrives
/// FD_CLOEXEC-marked -- the Linux-specific command, `F_LINUX_SPECIFIC_BASE`
/// + 6: exactly the one busybox ash saves every fd through, `savefd` in
/// read_profile, `setjobctl` and the `dup_CLOEXEC` walkers), the FD_CLOEXEC
/// side of a number (F_GETFD / F_SETFD) and the O_NONBLOCK / O_APPEND side
/// of the *description* (F_GETFL / F_SETFL -- what every dup of the number
/// shares).  Anything else is -EINVAL.
pub fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    const F_DUPFD: u64 = 0;
    const F_GETFD: u64 = 1;
    const F_SETFD: u64 = 2;
    const F_GETFL: u64 = 3;
    const F_SETFL: u64 = 4;
    // The Linux-specific numbering (include/uapi/asm-generic/fcntl.h): one
    // past the five portable commands, F_LINUX_SPECIFIC_BASE = 1024 + 6.
    const F_DUPFD_CLOEXEC: u64 = 1030;
    const F_SETOWN: u64 = 8;
    const F_GETOWN: u64 = 9;
    const F_SETSIG: u64 = 10;
    const F_GETSIG: u64 = 11;
    const F_SETPIPE_SZ: u64 = 1031;
    const F_GETPIPE_SZ: u64 = 1032;
    let Some(cur) = process::current() else { return -EFAULT };
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            if arg >= MAX_FDS as u64 {
                return -EINVAL;
            }
            let desc = match cur.fds.get(fd as usize) {
                Some(d) => d,
                None => return -EBADF,
            };
            // Lowest free number at or past arg (POSIX wording).
            let mut n = arg as usize;
            while n < MAX_FDS && cur.fds.cloexec_of(n).is_some() {
                n += 1;
            }
            if n >= MAX_FDS {
                return -EMFILE;
            }
            if cur.fds.install_at(n, desc) {
                // The CLOEXEC half of the pair: F_DUPFD installs plain
                // (the new number starts without FD_CLOEXEC, POSIX), the
                // cloexec spelling marks it in the same breath.  The table
                // owns the mark; the description stays untouched.
                if cmd == F_DUPFD_CLOEXEC {
                    cur.fds.set_cloexec(n, true);
                }
                n as i64
            } else {
                -EMFILE
            }
        }
        F_GETFD => match cur.fds.cloexec_of(fd as usize) {
            Some(on) => on as i64, // the only fd flag there is
            None => -EBADF,
        },
        F_SETFD => {
            if cur.fds.set_cloexec(fd as usize, arg & 1 != 0) {
                0
            } else {
                -EBADF
            }
        }
        // Every pipe has the same size; asking for no more than that is granted.
        F_GETPIPE_SZ | F_SETPIPE_SZ => match cur.fds.get(fd as usize) {
            None => -EBADF,
            Some(d) if !matches!(&d.kind, Kind::PipeRead(_) | Kind::PipeWrite(_) | Kind::Fifo(_)) => -EBADF,
            Some(_) if cmd == F_SETPIPE_SZ && arg > PIPE_CAPACITY as u64 => -EPERM,
            Some(_) => PIPE_CAPACITY as i64,
        },
        F_GETFL => match cur.fds.get(fd as usize) {
            Some(d) => d.flags() as i64,
            None => -EBADF,
        },
        F_SETFL => {
            // Only O_NONBLOCK / O_APPEND may change after the open (the
            // access mode never does); the description is shared, so every
            // dup sees the new flags -- exactly POSIX.
            let desc = match cur.fds.get(fd as usize) {
                Some(d) => d,
                None => return -EBADF,
            };
            let mut f = desc.flags();
            f &= !(O_NONBLOCK | O_APPEND | sigio::O_ASYNC);
            f |= (arg as u32) & (O_NONBLOCK | O_APPEND);
            if sigio::wants_async(arg as u32) {
                f |= sigio::O_ASYNC;
            }
            desc.flags.set(f);
            sigio::flags_changed(&desc);
            0
        }
        F_SETOWN | F_GETOWN | F_SETSIG | F_GETSIG => {
            let desc = match cur.fds.get(fd as usize) {
                Some(d) => d,
                None => return -EBADF,
            };
            sigio::fcntl(&desc, cmd, arg)
        }
        reclock::F_GETLK | reclock::F_SETLK | reclock::F_SETLKW => {
            let desc = match cur.fds.get(fd as usize) {
                Some(d) => d,
                None => return -EBADF,
            };
            reclock::fcntl(&desc, cmd, arg)
        }
        _ => -EINVAL,
    }
}

// ------------------------------------------------- getdents (phase 3.1)

/// One `getdents` record: the x86-64 Linux `struct linux_dirent64` -- the
/// layout opendir/readdir wrappers (newlib, phase 3.2) walk.
///
///   u64 d_ino; s64 d_off; u16 d_reclen; u8 d_type; char d_name[];
///
/// `d_off` is the entry index + 1 (the VFS slot's offset doubles as the
/// cursor), `d_type` the DT_* code.
pub fn sys_getdents(fd: u64, buf: u64, len: u64) -> i64 {
    let len = len.min(MAX_RW as u64) as usize;
    if len < 20 {
        // Not even the shortest record (19 header bytes + 1 name char)
        // fits; -EINVAL is what Linux answers a too-small buffer.
        return -EINVAL;
    }
    let desc = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(d) = cur.fds.get(fd as usize) else { return -EBADF };
        d
    };
    let Kind::Vfs(slot) = &desc.kind else {
        return -ENOTDIR; // a pipe / device has no entries
    };
    let vfs = crate::fs::fsys::vfs();
    // Where the cursor starts, so an EFAULT can put it back.
    let start = match vfs.seek(*slot, Whence::Cur(0)) {
        Ok(o) => o,
        Err(e) => return -fs_errno(e),
    };
    let mut out: Vec<u8> = Vec::new();
    let mut accepted = 0usize; // records that made it into `out`
    let mut refused = false;   // an entry was skipped: the buffer is full
    let mut fill = |e: &DirEntry| -> bool {
        let dtype: u8 = match e.ftype {
            FileType::Regular => 8,  // DT_REG
            FileType::Dir => 4,      // DT_DIR
            FileType::Symlink => 10, // DT_LNK
            FileType::Fifo => 1, // DT_FIFO
            FileType::Dev(_) => 2,   // DT_CHR
            _ => 0,                  // DT_UNKNOWN
        };
        let namelen = e.name.len() + 1;
        let reclen = 19 + namelen;
        // Stop before overflowing the user's buffer: a record goes back
        // whole or not at all, and the cursor stays put for the next call.
        if out.len() + reclen > len {
            refused = true;
            return false;
        }
        out.extend_from_slice(&e.ino.to_le_bytes());
        out.extend_from_slice(&0i64.to_le_bytes()); // d_off: patched below
        out.extend_from_slice(&(reclen as u16).to_le_bytes());
        out.push(dtype);
        out.extend_from_slice(e.name.as_bytes());
        out.push(0);
        accepted += 1;
        true
    };
    let consumed = match vfs.getdents_fd(*slot, &mut fill) {
        Ok(c) => c,
        Err(e) => return -fs_errno(e),
    };
    if out.is_empty() {
        if refused {
            return -EINVAL; // the very first record did not fit
        }
        debug_assert_eq!(consumed, start);
        return 0; // the directory is exhausted: the EOF itself
    }
    // The accepted records cover entries [consumed - accepted, consumed):
    // give each its d_off (entry index + 1) so a caller can seek back.
    let base = (consumed as usize).saturating_sub(accepted);
    let mut off = 0usize;
    let mut k = 0usize;
    while off < out.len() {
        let reclen = u16::from_le_bytes([out[off + 16], out[off + 17]]) as usize;
        let d_off = (base + k + 1) as i64;
        out[off + 8..off + 16].copy_from_slice(&d_off.to_le_bytes());
        off += reclen;
        k += 1;
    }
    if !copy_out(buf, 0, &out) {
        // Put the cursor back so the caller can retry the same batch.
        let _ = vfs.seek(*slot, Whence::Set(start));
        return -EFAULT;
    }
    out.len() as i64
}

// ------------------------------------------------- ioctl (phase 3.1 + 3.3)

/// `ioctl(fd, req, arg)` (syscall 29): the tty side of the terminal
/// descriptors.  TCGETS / TCSETS read and install the termios state of
/// the descriptor's terminal (TCSETSW / TCSETSF agree with it -- the
/// output queue is never deep enough to drain), TIOCGWINSZ answers the
/// text grid's real geometry (zeros on the serial line, which has none),
/// and TIOCGPGRP / TIOCSPGRP exchange the foreground *process group* of
/// that terminal -- the number a ^C is delivered to as a group (phase
/// 3.3.4).  TIOCSCTTY is the claim: a session leader takes the terminal
/// as its controlling terminal, which is what /dev/tty resolves to
/// afterwards.  Everything else, and every non-terminal descriptor, is
/// -ENOTTY.
pub fn sys_ioctl(fd: u64, req: u64, arg: u64) -> i64 {
    const TCGETS: u64 = 0x5401;
    const TCSETS: u64 = 0x5402;
    const TCSETSW: u64 = 0x5403;
    const TCSETSF: u64 = 0x5404;
    const TIOCSCTTY: u64 = 0x540E;
    const TIOCGPGRP: u64 = 0x540F;
    const TIOCSPGRP: u64 = 0x5410;
    const TIOCGWINSZ: u64 = 0x5413;
    const TIOCSWINSZ: u64 = 0x5414;
    const TIOCGPTN: u64 = 0x80045430;
    const TIOCSPTLCK: u64 = 0x40045431;
    const TIOCPKT: u64 = 0x5420;
    const TIOCGPKT: u64 = 0x80045438;
    const FIONBIO: u64 = 0x5421;
    const FIONREAD: u64 = 0x541B;
    // FIONBIO is the ioctl spelling of O_NONBLOCK on the description:
    // xterm sets it on the pty master before its select loop, and every
    // descriptor type shares the flag fcntl(F_SETFL) edits.
    if req == FIONBIO {
        let Some(desc) = process::current().and_then(|c| c.fds.get(fd as usize)) else {
            return -EBADF;
        };
        let mut b = [0u8; 4];
        if !copy_in(arg, 0, &mut b) {
            return -EFAULT;
        }
        let f = desc.flags();
        desc.flags.set(if u32::from_le_bytes(b) != 0 {
            f | O_NONBLOCK
        } else {
            f & !O_NONBLOCK
        });
        return 0;
    }
    // A socket and a pipe answer FIONREAD (and FIONBIO, already handled above).
    if let Some(d) = process::current().and_then(|c| c.fds.get(fd as usize)) {
        if let Kind::Unix(s) = &d.kind {
            return unix::ioctl(s, &d, req, arg).unwrap_or(-ENOTTY);
        }
        if let Kind::Inet(s) = &d.kind {
            return inet::ioctl(s, &d, req, arg).unwrap_or(-ENOTTY);
        }
        if let Kind::Inotify(g) = &d.kind {
            return inotify::ioctl(g, req, arg);
        }
        if let (Kind::PipeRead(p) | Kind::Fifo(p), FIONREAD) = (&d.kind, req) {
            let n = p.borrow().buf.len() as u32;
            return if copy_out(arg, 0, &n.to_le_bytes()) { 0 } else { -EFAULT };
        }
    }
    // A DRM descriptor takes the whole ioctl space of magic 'd'.
    if let Some(f) = drm_file_of(fd as usize) {
        return crate::drm::ioctl(&f, req as u32, arg);
    }
    // An evdev descriptor takes the ioctl space of type 'E'.
    if let Some(f) = evdev_file_of(fd as usize) {
        return crate::input::ioctl(&f, req as u32, arg);
    }
    let (which, term_id, vtn, pty_master) = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(d) = cur.fds.get(fd as usize) else { return -EBADF };
        let Some(w) = term_of(&d.kind) else { return -ENOTTY };
        // The terminal's device number for the ctty bookkeeping: 1 the
        // console tty, 2 the serial one, 3+n a pseudoterminal slave.
        let (id, pty_master) = match &d.kind {
            Kind::Console | Kind::VgaTty | Kind::Vt(_) => (1u8, false),
            Kind::Serial => (2u8, false),
            Kind::PtySlave(n) => (3u8.saturating_add(*n as u8), false),
            Kind::PtyMaster(_) => (0u8, true),
            _ => (0u8, false),
        };
        let vtn = match &d.kind {
            Kind::Vt(h) => h.num(),
            _ => 0, // /dev/tty0, /dev/console: the active VT
        };
        (w, id, vtn, pty_master)
    };
    match req {
        TCGETS => {
            let mut t = [0u8; tty::TERMIOS_LEN];
            tty::get_termios(which, &mut t);
            if arg == 0 || copy_out(arg, 0, &t) {
                0
            } else {
                -EFAULT
            }
            }
        TCSETS | TCSETSW | TCSETSF => {
            let mut t = [0u8; tty::TERMIOS_LEN];
            if !copy_in(arg, 0, &mut t) {
                return -EFAULT;
            }
            tty::set_termios(which, &t);
            0
        }
        TIOCSCTTY => {
            if pty_master {
                return -ENOTTY;
            }
            let Some(cur) = process::current() else { return -EFAULT };
            if cur.sid != cur.pid {
                return -EPERM;
            }

            let pid = cur.pid;
            let sid = cur.sid;

            let _ = process::with_pid_mut(pid, |p| p.ctty = term_id);

            for member_pid in process::session_pids(sid) {
                let _ = process::with_pid_mut(member_pid, |p| p.ctty = term_id);
            }

            // The getty-shaped anchor: with the claim, the claimer's group
            // becomes the terminal's foreground group when nobody owns it.
            // init never calls tcsetpgrp before it spawns the shell, so a
            // fresh claim is the seat ash's setjobctl reads through
            // tcgetpgrp -- without this the shell finds 0 != its own group,
            // sends itself SIGTTIN (no stop-support: the default ignores)
            // and spins in its "while we are in the background" loop
            // forever, silent: the 3.4 session never reached its prompt.
            if tty::fg_pgrp(which) == 0 {
                tty::set_fg(which, cur.pgid);
            }

            let current_ctty = process::current().map_or(0, |p| p.ctty);

            // crate::kprintln!(
            //     "[ctty] claim pid={} sid={} term={} current_ctty={}",
            //     pid, sid, term_id, current_ctty
            // );

            0
        }
        TIOCGPGRP => {
            // pid_t (i32): the foreground group, 0 = unclaimed.
            let fg = tty::fg_pgrp(which) as u32;
            if arg == 0 || copy_out(arg, 0, &fg.to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        TIOCSPGRP => {
            let mut w = [0u8; 4];
            if !copy_in(arg, 0, &mut w) {
                return -EFAULT;
            }
            let pgrp = u32::from_le_bytes(w) as u64;
            if pgrp == 0 {
                // POSIX: 0 is not a group; unclaiming is done by the
                // session leader's death (the SIGHUP path), not by this.
                return -EINVAL;
            }
            let Some(cur) = process::current() else { return -EFAULT };
            // Only the session the terminal belongs to may move its
            // foreground, and only onto one of its own groups.
            if cur.ctty != term_id {
                return -EPERM;
            }
            if !process::group_exists_in_session(pgrp, cur.sid) {
                return -EPERM;
            }
            tty::set_fg(which, pgrp);
            0
        }
        TIOCGPTN => {
            // Get Pty Number: a u32 on the master's fd (mlibc's ptsname).
            if !pty_master {
                return -ENOTTY;
            }
            let n = match which {
                tty::Term::Pty(n) => n as u32,
                _ => return -ENOTTY,
            };
            if arg == 0 || copy_out(arg, 0, &n.to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        TIOCSPTLCK => {
            // Lock / unlock the slave: int 0 unlocks, non-zero locks.
            if !pty_master {
                return -ENOTTY;
            }
            let mut b = [0u8; 4];
            if arg == 0 || !copy_in(arg, 0, &mut b) {
                return -EFAULT;
            }
            let lock = i32::from_le_bytes(b) != 0;
            if let tty::Term::Pty(n) = which {
                tty::pty_set_lock(n, lock);
            }
            0
        }
        TIOCPKT | TIOCGPKT => {
            // Packet mode of the master (VTE reads that way), an int.
            let tty::Term::Pty(n) = which else { return -ENOTTY };
            if !pty_master {
                return -ENOTTY;
            }
            let mut b = [0u8; 4];
            let ok = if req == TIOCPKT {
                let ok = copy_in(arg, 0, &mut b);
                if ok {
                    tty::pty_packet(n, Some(i32::from_le_bytes(b) != 0));
                }
                ok
            } else {
                copy_out(arg, 0, &i32::from(tty::pty_packet(n, None)).to_le_bytes())
            };
            if ok { 0 } else { -EFAULT }
        }
        TIOCGWINSZ => {
            // struct winsize { u16 row, col, xpixel, ypixel; } -- the
            // text grid is the console's own geometry; the pixel pair is
            // not tracked separately (0, like many terminals report).
            let ws = winsize_core::to_bytes(tty::winsize(which));
            if arg == 0 || copy_out(arg, 0, &ws) {
                0
            } else {
                -EFAULT
            }
        }
        TIOCSWINSZ => {
            // struct winsize in; stored per terminal and read back by
            // TIOCGWINSZ (bash's tcsetwinsize).  A change sends SIGWINCH.
            let mut b = [0u8; 8];
            if arg == 0 || !copy_in(arg, 0, &mut b) {
                return -EFAULT;
            }
            tty::set_winsize(which, winsize_core::from_bytes(b));
            0
        }
        r if crate::user::vt::is_vt_request(r) && matches!(which, tty::Term::Console) => {
            crate::user::vt::ioctl(vtn, r, arg)
        }
        KDGKBTYPE | KDGKBMODE | KDSKBMODE | KDGKBENT | KDSKBENT | KDGKBLED | KDSKBLED | KDGETLED
        | KDSETLED
            if matches!(which, tty::Term::Console) =>
        {
            kd_ioctl(req, arg)
        }
        _ => -ENOTTY,
    }
}

// Console keyboard ioctls (<linux/kd.h>): what BusyBox loadkmap / dumpkmap /
// kbd_mode / showkey use.  Only the console answers them, the serial line
// stays -ENOTTY (which is how BusyBox finds out it must open /dev/console).
const KDGETLED: u64 = 0x4B31;
const KDSETLED: u64 = 0x4B32;
const KDGKBTYPE: u64 = 0x4B33;
const KDGKBMODE: u64 = 0x4B44;
const KDSKBMODE: u64 = 0x4B45;
const KDGKBENT: u64 = 0x4B46;
const KDSKBENT: u64 = 0x4B47;
const KDGKBLED: u64 = 0x4B64;
const KDSKBLED: u64 = 0x4B65;
const KB_101: u8 = 2;

fn kd_ioctl(req: u64, arg: u64) -> i64 {
    use crate::hw::kbd;
    let put = |v: &[u8]| if arg != 0 && copy_out(arg, 0, v) { 0 } else { -EFAULT };
    match req {
        KDGKBTYPE => put(&[KB_101]),
        // The mode is an int passed by value for KDSKBMODE, by pointer for KDGKBMODE.
        KDGKBMODE => put(&(kbd::kd_get_mode() as u32).to_le_bytes()),
        KDSKBMODE => {
            if kbd::kd_set_mode(arg as u8) && arg <= 0xFF {
                0
            } else {
                -EINVAL
            }
        }
        // struct kbentry { u8 kb_table; u8 kb_index; u16 kb_value; }
        KDGKBENT | KDSKBENT => {
            let mut e = [0u8; 4];
            if !copy_in(arg, 0, &mut e) {
                return -EFAULT;
            }
            if req == KDGKBENT {
                let v = kbd::kd_get_entry(e[0], e[1]).to_le_bytes();
                if e[1] >= 128 {
                    return -EINVAL;
                }
                return if copy_out(arg, 2, &v) { 0 } else { -EFAULT };
            }
            if kbd::kd_set_entry(e[0], e[1], u16::from_le_bytes([e[2], e[3]])) {
                0
            } else {
                -EINVAL
            }
        }
        KDGKBLED => put(&[kbd::kd_get_kbled()]),
        KDSKBLED => {
            if kbd::kd_set_kbled(arg) {
                0
            } else {
                -EINVAL
            }
        }
        KDGETLED => put(&[kbd::kd_get_led()]),
        KDSETLED => {
            kbd::kd_set_led(arg);
            0
        }
        _ => -ENOTTY,
    }
}

// ------------------------------------------------- name space (phase 3.1)

/// The open descriptors of `pid` as (number, description) pairs (phase
/// 3.3.6): what /proc/<pid>/fd lists and what its fd/N symlinks point at.
/// The table walk is the masked one every process-table question uses;
/// the caller formats.
pub fn fd_names(pid: u64) -> Vec<(usize, String)> {
    process::with_pid_mut(pid, |p| p.fds.snapshot_names()).unwrap_or_default()
}

/// `unlink(path)` (syscall 30): remove a name.  A directory is refused
/// (-EISDIR, that is rmdir's job); devfs and other read-only mounts answer
/// -EROFS through the VFS.
pub fn sys_unlink(path_p: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    crate::fs::fsys::vfs().unlink(&abs).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `mkdir(path, mode)` (syscall 31): the low 12 bits of `mode` reach the
/// file system through the process's umask (phase 3.3); the permission
/// checks come with phase 3.5.
pub fn sys_mkdir(path_p: u64, mode: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let mask = process::current().map_or(0o022, |p| p.umask as u64);
    crate::fs::fsys::vfs().mkdir(&abs, ((mode & 0o7777) & !mask) as u16).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `rmdir(path)` (syscall 32): remove an empty directory (-ENOTEMPTY
/// otherwise, -ENOTDIR when it is not a directory at all).
pub fn sys_rmdir(path_p: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    crate::fs::fsys::vfs().rmdir(&abs).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `rename(old, new)` (syscall 33): move / rename, -EXDEV across mounts.
pub fn sys_rename(old_p: u64, new_p: u64) -> i64 {
    let old = match user_path(old_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let new = match user_path(new_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    crate::fs::fsys::vfs().rename(&old, &new).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `link(old, new)` (syscall 34): a second name for the same inode
/// (-EISDIR on directories, -EXDEV across mounts, -EMLINK at the limit).
pub fn sys_link(old_p: u64, new_p: u64) -> i64 {
    let old = match user_path(old_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let new = match user_path(new_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    crate::fs::fsys::vfs().link(&old, &new).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `symlink(target, linkpath)` (syscall 46): a symbolic link.  The target
/// is stored verbatim -- a relative target stays relative, exactly what
/// the shell's `ln -s` writes through the same VFS call -- and the link
/// path is resolved against the *process* cwd like every path call.
pub fn sys_symlink(target_p: u64, link_p: u64) -> i64 {
    let target = match user_string(target_p) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let link = match user_path(link_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    crate::fs::fsys::vfs().symlink(&target, &link).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `readlink(path, buf, bufsz)` (syscall 47): the target of a symlink,
/// copied *without* a NUL (POSIX) and answered as the number of bytes
/// placed.  -EINVAL on anything that is not a link and on a zero-size
/// buffer (the Linux answer).
pub fn sys_readlink(path_p: u64, buf_p: u64, bufsz: u64) -> i64 {
    if bufsz == 0 {
        return -EINVAL;
    }
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match crate::fs::fsys::vfs().readlink(&abs) {
        Ok(target) => {
            let n = (target.len() as u64).min(bufsz) as usize;
            if !copy_out(buf_p, 0, &target.as_bytes()[..n]) {
                return -EFAULT;
            }
            n as i64
        }
        Err(e) => -fs_errno(e),
    }
}

// ------------------------------------- fchdir / fsync / chmod / utimensat
//                                        (phase 3.4 -- the busybox step)
//
// The syscall gaps the BusyBox port found (the roadmap's own words):
// fchdir, fsync, chmod / fchmod, utimensat -- the calls a shell's cd,
// a cp that flushes, a chmod / touch and an ls -l of a re-touched file
// lean on.  All four ride machinery that already existed: the VFS calls
// (chmod since the kernel shell, sync since the write-back cache, the
// inode time setters since phase 1.4) only needed their syscall numbers
// and the fd bridges.

/// The descriptor behind `fd`, or the errno answer for a bad number.
pub(crate) fn desc_of_or_errno(fd: u64) -> Result<Rc<FileDesc>, i64> {
    let Some(cur) = process::current() else { return Err(-EFAULT) };
    match cur.fds.get(fd as usize) {
        Some(d) => Ok(d),
        None => Err(-EBADF),
    }
}

/// `fchdir(fd)` (syscall 62): the cwd becomes the directory `fd` is open
/// on.  The path is the one `open` recorded for the description --
/// absolute, the same walk's answer -- and the directory check goes
/// through the table (the slot's own fstat), not a second walk; a renamed
/// directory keeps its recorded spelling, the same trade every
/// path-holding description here makes.
pub fn sys_fchdir(fd: u64) -> i64 {
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let Kind::Vfs(slot) = &desc.kind else {
        return -ENOTDIR; // a pipe / device is nobody's directory
    };
    match crate::fs::fsys::vfs().fstat(*slot) {
        Ok(st) if st.ftype == FileType::Dir => {}
        Ok(_) => return -ENOTDIR,
        Err(e) => return -fs_errno(e),
    }
    let Some(path) = desc.path.clone() else { return -ENOENT };
    let Some(cur) = process::current() else { return -EFAULT };
    cur.cwd = path;
    0
}

/// `fsync(fd)` (syscall 63): push the open file's dirty state to the
/// device.  The block cache is mount-wide (write-back, phase 1.5), so
/// the flush is the mount's -- what a `sync`-shaped future can lean on
/// too.  A pipe never had data on a device (-EINVAL, the Linux answer);
/// the kernel-side devices (consoles, null / zero / full) hold no state
/// a disk owns, so theirs is an honest 0.
pub fn sys_fsync(fd: u64) -> i64 {
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    match &desc.kind {
        Kind::Vfs(slot) => {
            crate::fs::fsys::vfs().fsync_fd(*slot).map_or_else(|e| -fs_errno(e), |_| 0)
        }
        Kind::PipeRead(_)
        | Kind::PipeWrite(_)
        | Kind::Fifo(_)
        | Kind::Unix(_)
        | Kind::Inet(_)
        | Kind::Epoll(_)
        | Kind::EventFd(_)
        | Kind::TimerFd(_)
        | Kind::SignalFd(_)
        | Kind::Inotify(_) => -EINVAL,
        _ => 0,
    }
}

// ------------------------------------- shared memory (phase 2.2 for Xorg)

const EOPNOTSUPP: i64 = 95;

/// `ftruncate(fd, length)` (syscall 113): set the length of an open,
/// writable regular file.  A tmpfs growth only adds holes (no memory until a
/// page is written or mapped), a shrink frees the frames past the new end.
pub fn sys_ftruncate(fd: u64, len: u64) -> i64 {
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    if (len as i64) < 0 {
        return -EINVAL;
    }
    match &desc.kind {
        Kind::Vfs(slot) => {
            if desc.flags() & O_WRITE == 0 {
                return -EINVAL; // not open for writing (the Linux answer)
            }
            crate::fs::fsys::vfs().ftruncate(*slot, len).map_or_else(|e| -fs_errno(e), |_| 0)
        }
        _ => -EINVAL, // pipes, sockets, devices: nothing to resize
    }
}

/// `truncate(path, length)` (syscall 114): the same by path, with the
/// write-permission check of the VFS.
pub fn sys_truncate(path_p: u64, len: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if (len as i64) < 0 {
        return -EINVAL;
    }
    crate::fs::fsys::vfs().truncate(&abs, len).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `fallocate(fd, mode, offset, len)` (syscall 115): the plain form and
/// `FALLOC_FL_KEEP_SIZE` -- hole punching and the other modes answer
/// -EOPNOTSUPP.
pub fn sys_fallocate(fd: u64, mode: u64, off: u64, len: u64) -> i64 {
    const FALLOC_FL_KEEP_SIZE: u64 = 1;
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    if mode & !FALLOC_FL_KEEP_SIZE != 0 {
        return -EOPNOTSUPP;
    }
    if (off as i64) < 0 || (len as i64) <= 0 {
        return -EINVAL;
    }
    match &desc.kind {
        Kind::Vfs(slot) => crate::fs::fsys::vfs()
            .fallocate_fd(*slot, off, len, mode & FALLOC_FL_KEEP_SIZE != 0)
            .map_or_else(|e| -fs_errno(e), |_| 0),
        _ => -ENODEV,
    }
}

/// `memfd_create(name, flags)` (syscall 116): an anonymous file in RAM,
/// readable, writable, resizable and mappable MAP_SHARED -- the descriptor
/// Wayland / Mesa / MIT-SHM style clients pass around with SCM_RIGHTS.
///
/// It is a file of the /dev/shm tmpfs created and unlinked on the spot (the
/// tmpfs keeps an unlinked file alive while a descriptor holds it), so it
/// vanishes with its last descriptor and mapping.  `name` is only a label
/// (/proc/self/fd shows it), at most 249 bytes.  MFD_CLOEXEC is honoured;
/// MFD_ALLOW_SEALING is accepted but sealing itself (F_ADD_SEALS) is not
/// implemented.  Without a /dev/shm mount the answer is -ENOSYS.
pub fn sys_memfd_create(name_p: u64, flags: u64) -> i64 {
    const MFD_CLOEXEC: u64 = 1;
    const MFD_ALLOW_SEALING: u64 = 2;
    static SEQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING) != 0 {
        return -EINVAL;
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let name = {
        let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
        match crate::user::syscall::read_user_cstr(aspace, name_p, 249) {
            Ok(v) => String::from_utf8_lossy(&v).into_owned(),
            Err(-7) => return -EINVAL, // over memfd's 249-byte name limit
            Err(e) => return e,
        }
    };
    let n = SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let path = alloc::format!("/dev/shm/.memfd-{}-{}", process::getpid(), n);
    let vfs = crate::fs::fsys::vfs();
    vfs.create_mode = 0o600;
    let slot = match vfs.open_desc(&path, O_READ | O_WRITE | O_CREATE | O_EXCL) {
        Ok(Opened::File(slot)) => slot,
        Ok(_) => return -ENODEV,
        Err(FsError::NotFound) => return -ENOSYS, // no /dev/shm mounted
        Err(e) => return -fs_errno(e),
    };
    // Anonymous from here on: the name goes, the open slot keeps the file.
    if let Err(e) = vfs.unlink(&path) {
        let _ = vfs.close(slot);
        return -fs_errno(e);
    }
    let desc = Rc::new(FileDesc::with_path(Kind::Vfs(slot), O_READ | O_WRITE, alloc::format!("/memfd:{}", name)));
    match cur.fds.install(desc, flags & MFD_CLOEXEC != 0) {
        Some(fd) => fd as i64,
        None => -EMFILE,
    }
}

/// `chmod(path, mode)` (syscall 64): the permission bits of a file the
/// walk finds -- the VFS call the kernel shell's `chmod` command already
/// speaks, on ext4 through the journal, on tmpfs in memory.
pub fn sys_chmod(path_p: u64, mode: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    crate::fs::fsys::vfs().chmod(&abs, (mode & 0o7777) as u16).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `fchmod(fd, mode)` (syscall 65): the same call through an open file --
/// the fd bridge to the VFS's chmod, what a `cp -p` or an `install`
/// uses on the file it just wrote.
pub fn sys_fchmod(fd: u64, mode: u64) -> i64 {
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let Kind::Vfs(slot) = &desc.kind else {
        // No inode behind a pipe or a kernel-side device to chmod (devfs
        // nodes are fixed; phase 3.5 owns permissions for real).
        return -EINVAL;
    };
    crate::fs::fsys::vfs().chmod_fd(*slot, (mode & 0o7777) as u16).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `fchown(fd, uid, gid)` (syscall 87): chown through an open file.
pub fn sys_fchown(fd: u64, uid: u64, gid: u64) -> i64 {
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let Kind::Vfs(slot) = &desc.kind else { return -EINVAL };
    let opt = |v: u64| if v as u32 == u32::MAX { None } else { Some(v as u32) };
    crate::fs::fsys::vfs().chown_fd(*slot, opt(uid), opt(gid)).map_or_else(|e| -fs_errno(e), |_| 0)
}

/// `utimensat(dirfd, path, times, flags)` (syscall 68): set atime / mtime
/// -- what `touch`, `cp -p` and `tar -x` all do.  The POSIX spellings the
/// port serves:
///   * `times == NULL` (or every field UTIME_NOW): both times become now;
///   * `tv_nsec == UTIME_OMIT`: that time keeps its value;
///   * an empty `path` with a real `dirfd`: futimens() -- the open file
///     itself takes the pair (mlibc's utimes family lands here);
///   * `AT_SYMLINK_NOFOLLOW`: the link's own times, not the target's.
/// The times are second-granular (the inode's precision); anything past
/// u32 seconds saturates rather than wraps.  A relative path starts at
/// `dirfd` (`cp -a` sets the times of what it copied that way).
pub fn sys_utimensat(dirfd: u64, path_p: u64, times_p: u64, flags: u64) -> i64 {
    const AT_FDCWD: i64 = -100;
    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    const AT_EMPTY_PATH: u64 = 0x1000;
    const UTIME_NOW: i64 = (1 << 30) - 1;
    const UTIME_OMIT: i64 = (1 << 30) - 2;
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return -EINVAL;
    }
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;

    // The pair to apply: None = keep (UTIME_OMIT), Some(second) = set.
    // A NULL `times` is "both now" (POSIX), which is also the default.
    let now = crate::fs::vfs::now() as u64;
    let mut atime = Some(now);
    let mut mtime = Some(now);
    if times_p != 0 {
        let mut buf = [0u8; 32]; // two struct timespec { tv_sec, tv_nsec }
        if !copy_in(times_p, 0, &mut buf) {
            return -EFAULT;
        }
        let field = |i: usize, half: usize| {
            let o = i * 16 + half * 8;
            i64::from_le_bytes(buf[o..o + 8].try_into().unwrap())
        };
        let one = |sec: i64, nsec: i64| -> Result<Option<u64>, i64> {
            match nsec {
                UTIME_OMIT => Ok(None),
                UTIME_NOW => Ok(Some(now)),
                _ if sec >= 0 && sec <= u32::MAX as i64 => Ok(Some(sec as u64)),
                _ => Err(-EINVAL), // a negative or > u32-seconds time is refused
            }
        };
        atime = match one(field(0, 0), field(0, 1)) {
            Ok(v) => v,
            Err(e) => return e,
        };
        mtime = match one(field(1, 0), field(1, 1)) {
            Ok(v) => v,
            Err(e) => return e,
        };
    }

    // The fd side (futimens): a NULL or empty path with a real fd.
    let path = if path_p == 0 {
        None
    } else {
        match user_string(path_p) {
            Ok(s) => Some(s),
            Err(e) => return e,
        }
    };
    let by_fd = || -> i64 {
        let desc = match desc_of_or_errno(dirfd) {
            Ok(d) => d,
            Err(e) => return e,
        };
        let Kind::Vfs(slot) = &desc.kind else {
            return -EINVAL; // a pipe / device carries no times to set
        };
        crate::fs::fsys::vfs().utimens_fd(*slot, atime, mtime).map_or_else(|e| -fs_errno(e), |_| 0)
    };
    match path {
        // A NULL path with AT_FDCWD is the POSIX -EINVAL; with a real fd
        // it is futimens() (mlibc also spells futimens as an empty path).
        None => {
            if dirfd as i64 == AT_FDCWD {
                return -EINVAL;
            }
            by_fd()
        }
        Some(p) if p.is_empty() => {
            if dirfd as i64 == AT_FDCWD {
                return -ENOENT; // the empty path is no file, like everywhere
            }
            by_fd()
        }
        Some(_) => {
            let abs = match at::user_path_at(dirfd, path_p) {
                Ok(p) => p,
                Err(e) => return e,
            };
            crate::fs::fsys::vfs().utimens(&abs, follow, atime, mtime).map_or_else(|e| -fs_errno(e), |_| 0)
        }
    }
}

// ------------------------------------------------------- statfs (phase 3.3)

/// The Linux x86-64 `struct statfs` this fills (120 bytes): f_type,
/// f_bsize, f_blocks, f_bfree, f_bavail, f_files, f_ffree, f_fsid (two
/// int halves), f_namelen, f_frsize, f_flags, f_spare[4] -- the layout a
/// libc's `statfs` / `df` reads.
const STATFS_LEN: usize = 120;

/// The magic the mounted file systems answer as (the Linux values -- what
/// `stat -f` prints for them).
fn fs_magic(fs_name: &str) -> u64 {
    match fs_name {
        "ext4" => 0xEF53,        // EXT4_SUPER_MAGIC (ext2/3 share it)
        "tmpfs" => 0x0102_1994,  // TMPFS_MAGIC
        "procfs" => 0x9FA0,      // PROC_SUPER_MAGIC
        "devfs" => 0x1373,       // DEVFS_SUPER_MAGIC
        "sysfs" => 0x6265_6572,  // SYSFS_MAGIC
        _ => 0,                  // unknown: 0, like nothing claims it
    }
}

/// `statfs(path, buf)` (syscall 48, phase 3.3): the statistics of the
/// mount `path` sits on -- the same numbers the boot log and the kernel
/// shell's `df` print (fs/vfs.rs's StatFs), in the layout `df` expects.
/// f_bavail mirrors f_bfree (no reserved blocks) and f_flags reports
/// MS_RDONLY for a read-only mount.
pub fn sys_statfs(path_p: u64, buf: u64) -> i64 {
    let abs = match user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let vfs = crate::fs::fsys::vfs();
    let (st, name, ro) = match vfs.statfs(&abs) {
        Ok(st) => {
            let (name, ro) = vfs
                .mount_of(&abs)
                .map_or(("", false), |m| (m.fs_name, m.read_only));
            (st, name, ro)
        }
        Err(e) => return -fs_errno(e),
    };
    put_statfs(buf, &st, name, ro)
}

/// The 120-byte answer of statfs and fstatfs.
fn put_statfs(buf: u64, st: &crate::fs::vfs::StatFs, name: &str, ro: bool) -> i64 {
    let mut out = [0u8; STATFS_LEN];
    fn put64(out: &mut [u8; STATFS_LEN], off: usize, v: u64) {
        out[off..off + 8].copy_from_slice(&v.to_le_bytes())
    }
    put64(&mut out, 0, fs_magic(name));
    put64(&mut out, 8, st.block_size as u64);
    put64(&mut out, 16, st.blocks);
    put64(&mut out, 24, st.free_blocks);
    put64(&mut out, 32, st.free_blocks); // bavail: no reserved blocks
    put64(&mut out, 40, st.files);
    put64(&mut out, 48, st.free_files);
    out[56..64].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]); // f_fsid: mount 1
    put64(&mut out, 64, st.name_max as u64);
    put64(&mut out, 72, st.block_size as u64); // f_frsize
    put64(&mut out, 80, if ro { 1 } else { 0 }); // f_flags: MS_RDONLY
    if copy_out(buf, 0, &out) {
        0
    } else {
        -EFAULT
    }
}

// ------------------------------------------------------- poll / select (3.2)

/// poll(2) event bits (the Linux values).
const POLLIN: i32 = 0x001;
const POLLOUT: i32 = 0x004;
const POLLERR: i32 = 0x008;
const POLLHUP: i32 = 0x010;
const POLLNVAL: i32 = 0x020;
/// The readable / writable questions an entry may ask: POLLIN |
/// POLLRDNORM | POLLRDBAND (0x001 | 0x040 | 0x080) and POLLOUT |
/// POLLWRNORM | POLLWRBAND (0x004 | 0x100 | 0x200) -- everything a caller
/// can mean maps onto the two directions.
const READ_ASKED: i32 = POLLIN | 0x040 | 0x080;
const WRITE_ASKED: i32 = POLLOUT | 0x100 | 0x200;

/// Most descriptors one poll / select call may watch (an fd_set's worth;
/// our tables are 64 deep, the libc's sets 1024).
const MAX_POLLFDS: usize = 1024;
/// fd_set: 1024 bits, 128 bytes, 16 words.
const FDSET_WORDS: usize = 16;

/// What poll / select report about one description: whether a `read` /
/// `write` would not park, and the exceptional bits (a readerless pipe).
/// Files, /dev/null and /dev/zero are always ready in the directions they
/// were opened for (a read returns data or EOF -- EOF is readiness, a read
/// answers 0 -- and file writes never park); the console is readable
/// exactly when a decoded byte is pending (the same merge the line reader
/// polls); a pipe read end is readable with buffered bytes or at EOF (no
/// writer left -- POLLHUP), a pipe write end writable with buffer space,
/// or POLLERR when nobody reads the other end.
struct Ready {
    read: bool,
    write: bool,
    err: bool,
    hup: bool,
}

/// The readiness probe behind both multiplex syscalls.
fn desc_ready(desc: &Rc<FileDesc>) -> Ready {
    let f = desc.flags();
    match &desc.kind {
        Kind::Vfs(_) => Ready { read: f & O_READ != 0, write: f & O_WRITE != 0, err: false, hup: false },
        // The terminal decides (phase 3.3): drain what arrived first, so
        // a line just completed counts, then ask for completed input.
        Kind::Console | Kind::VgaTty | Kind::Vt(_) => {
            tty::pump_term(tty::Term::Console);
            Ready { read: tty::readable(tty::Term::Console), write: f & O_WRITE != 0, err: false, hup: false }
        }
        Kind::Serial => {
            tty::pump_term(tty::Term::Serial);
            Ready { read: tty::readable(tty::Term::Serial), write: f & O_WRITE != 0, err: false, hup: false }
        }
        Kind::PtyMaster(n) => {
            let alive = tty::pty_slave_alive(*n);
            Ready {
                read: tty::pty_has_output(*n) || !alive,
                write: f & O_WRITE != 0,
                err: false,
                hup: !alive,
            }
        }
        Kind::PtySlave(n) => {
            let alive = tty::pty_master_alive(*n);
            Ready {
                read: tty::readable(tty::Term::Pty(*n)) || !alive,
                write: f & O_WRITE != 0,
                err: false,
                hup: !alive,
            }
        }
        Kind::DevNull | Kind::DevZero | Kind::DevFull => {
            Ready { read: f & O_READ != 0, write: f & O_WRITE != 0, err: false, hup: false }
        }
        Kind::DevRandom(blocking) => Ready {
            read: f & O_READ != 0 && (!*blocking || crate::random::is_seeded()),
            write: f & O_WRITE != 0,
            err: false,
            hup: false,
        },
        // POLLIN = a flip / vblank event is due; the device is never writable.
        Kind::Drm(d) => Ready { read: crate::drm::readable(d), write: false, err: false, hup: false },
        Kind::Evdev(e) => Ready { read: crate::input::readable(e), write: f & O_WRITE != 0, err: false, hup: false },
        Kind::Fifo(p) => {
            let p = p.borrow();
            Ready { read: !p.buf.is_empty(), write: p.buf.len() < PIPE_CAPACITY, err: false, hup: false }
        }
        Kind::PipeRead(p) => {
            let p = p.borrow();
            let eof = p.writers == 0;
            Ready { read: !p.buf.is_empty() || eof, write: false, err: false, hup: eof }
        }
        Kind::PipeWrite(p) => {
            let p = p.borrow();
            let broken = p.readers == 0;
            Ready { read: false, write: PIPE_CAPACITY - p.buf.len() > 0 || broken, err: broken, hup: false }
        }
        Kind::Unix(s) => {
            let (read, write, err, hup) = unix::ready(s);
            Ready { read, write, err, hup }
        }
        Kind::Inet(s) => {
            let (read, write, err, hup) = inet::ready(s);
            Ready { read, write, err, hup }
        }
        Kind::Epoll(s) => Ready { read: epoll::nested_ready(s), write: false, err: false, hup: false },
        Kind::EventFd(c) => {
            let (read, write) = eventfd::ready(c);
            Ready { read, write, err: false, hup: false }
        }
        Kind::TimerFd(t) => Ready { read: timerfd::ready(t), write: false, err: false, hup: false },
        Kind::SignalFd(m) => Ready { read: signalfd::ready(m), write: false, err: false, hup: false },
        Kind::Inotify(g) => Ready { read: inotify::ready(g), write: false, err: false, hup: false },
    }
}

/// poll's deadline.  A given timeout is honoured in full, however long:
/// expiring early would be a lie to the caller (a signal still ends the
/// wait).  Negative = forever: WAIT_MAX_MS at a time, re-armed by the caller.
fn wait_deadline(timeout_ms: u64, start: u64) -> u64 {
    if timeout_ms as i64 >= 0 {
        start.saturating_add(timeout_ms)
    } else {
        start + WAIT_MAX_MS
    }
}

/// `poll(fds, nfds, timeout_ms)` (syscall 41, phase 3.2): the Linux pollfd
/// array -- 8 bytes per entry (int fd, short events, short revents).
/// POLLIN / POLLOUT follow the readiness probe; POLLERR / POLLHUP /
/// POLLNVAL are always reported (they are output-only bits).  The call
/// parks until some descriptor is ready or the timeout expires, then
/// answers the number of entries with a non-zero revents (0 only on a
/// *real* timeout -- `timeout_ms >= 0` expired), revents written back for
/// every entry.  A negative timeout is POSIX "wait until an event occurs":
/// the house cap bounds one park at a time and re-arms itself, and a
/// deliverable signal ends the wait with -EINTR (0 answered for a negative
/// timeout leaked as EOF to busybox ash's `read_key` -- "Timed out",
/// errno=EAGAIN -- and the session shell exited(0) at its prompt without
/// one single read).  A negative fd is skipped (POSIX: ignored, revents 0);
/// a closed number polls POLLNVAL.  Unknown event bits are dropped.
pub fn sys_poll(fds_p: u64, nfds: u64, timeout_ms: u64) -> i64 {
    let n = nfds as usize;
    if n > MAX_POLLFDS {
        return -EINVAL;
    }
    // The array in kernel memory (8 KB worst case -- the heap, not the
    // 16 KiB kernel stack).
    // Fallible allocation: an exhausted heap is -ENOMEM for the caller, not a
    // panic (= abort) of the whole kernel.
    let mut buf: Vec<u8> = Vec::new();
    if buf.try_reserve_exact(n * 8).is_err() {
        return -12; // -ENOMEM
    }
    buf.resize(n * 8, 0);
    if n > 0 {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
        if !aspace.read(fds_p, &mut buf) {
            return -EFAULT;
        }
    }
    let start = uptime_ms();
    let mut deadline = wait_deadline(timeout_ms, start);
    let mut revents: Vec<i32> = Vec::new();
    if revents.try_reserve_exact(n).is_err() {
        return -12; // -ENOMEM
    }
    revents.resize(n, 0);
    loop {
        let mut ready = 0i64;
        for i in 0..n {
            let fd = i32::from_le_bytes(buf[i * 8..i * 8 + 4].try_into().unwrap());
            let events = i16::from_le_bytes(buf[i * 8 + 4..i * 8 + 6].try_into().unwrap()) as i32;
            let mut re = 0i32;
            if fd >= 0 {
                match desc_of(fd as usize) {
                    None => re = POLLNVAL, // a closed number is not a watchable one
                    Some(d) => {
                        let r = desc_ready(&d);
                        if r.err {
                            re |= POLLERR;
                        }
                        if r.hup {
                            re |= POLLHUP;
                        }
                        // The directions asked about, answered.
                        if r.read && events & READ_ASKED != 0 {
                            re |= POLLIN;
                        }
                        if r.write && events & WRITE_ASKED != 0 {
                            re |= POLLOUT;
                        }
                    }
                }
            }
            revents[i] = re;
            if re != 0 {
                ready += 1;
            }
        }
        if ready > 0 || (timeout_ms as i64 >= 0 && uptime_ms() >= deadline) {
            // Write the revents back into the array and hand it to the user
            // (fd / events go back as they came -- the ABI leaves them
            // alone, and so do we).
            for i in 0..n {
                let re = revents[i] as i16;
                buf[i * 8 + 6..i * 8 + 8].copy_from_slice(&re.to_le_bytes());
            }
            if n > 0 && !copy_out(fds_p, 0, &buf) {
                return -EFAULT;
            }
            // TEMP: the ash exit(0) hunt -- what poll answered and on what.
            if n > 0 {
                // crate::kprintln!(
                //     "[poll] pid={} ready={} fd0_ev={:#x} fd0_re={:#x}",
                //     process::getpid(),
                //     ready,
                //     i16::from_le_bytes(buf[4..6].try_into().unwrap()),
                //     revents[0]
                // );
            }
            return ready;
        }
        if signal::interrupt_pending() {
            // A deliverable signal: poll answers EINTR and the caller
            // re-enters (busybox's safe_poll does exactly that retry).
            return -EINTR;
        }
        if uptime_ms() >= deadline {
            // The caller asked `timeout_ms < 0` -- POSIX "wait until an
            // event occurs", not "you may answer timeout after a cap".  The
            // house cap only bounds one park at a time: re-arm it and keep
            // the wait honest.  (A 0 here leaked as EOF to busybox ash's
            // read_key -- `Timed out`, `errno = EAGAIN` -- and the session
            // shell exited(0) at its prompt without one single read.)
            deadline = uptime_ms() + WAIT_MAX_MS;
        }
        park_once();
    }
}

/// `select(nfds, readfds, writefds, exceptfds, timeout)` (syscall 42, phase
/// 3.2; five arguments -- r10 / r8 carry 4 and 5): the classic three
/// bitsets (fd_set: 1024 bits) plus a `struct timeval`.  Readiness follows
/// the same probe as poll; exceptfds is accepted and always comes back
/// empty (nothing exceptional ever happens here).  The call parks until a
/// watched descriptor is ready or the timeout expires; a NULL timeval is
/// POSIX "wait until a descriptor is ready" (the same forever-poll rule as
/// above: the house cap bounds one park at a time and re-arms itself, a
/// deliverable signal answers -EINTR).  A zero timeval is a single probe.
/// It answers the number of bits set in the returned sets (0 only on a
/// real timeout with a *given* timeval), -EBADF when a watched number is
/// not open (POSIX), -EINVAL for a bad nfds, -EFAULT for bad pointers.
/// Bits above nfds are ignored, like everywhere.
/// `pselect(nfds, r, w, e, tv, sigmask)` (145): `select` with the blocked
/// mask swapped for `sigmask` (the 8-byte kernel mask, NULL = plain `select`)
/// for the duration of the call, exactly like `epoll_pwait` (125): when a
/// signal interrupts the wait the temporary mask stays until the handler has
/// run and `sigreturn` puts the caller's own back; in every other outcome it
/// is back before this returns.  The timeout stays a timeval -- mlibc turns
/// pselect's timespec into one.  Phase 4.4: readline's `rl_getc` calls
/// pselect with an empty mask before every read, and the sysdep refusing the
/// mask (ENOSYS) made it read EOF -- bash printed its prompt and exited.
pub fn sys_pselect(nfds: u64, r_p: u64, w_p: u64, e_p: u64, tv_p: u64, mask_p: u64) -> i64 {
    if mask_p == 0 {
        return sys_select(nfds, r_p, w_p, e_p, tv_p);
    }
    let mut raw = [0u8; 8];
    if !copy_in(mask_p, 0, &mut raw) {
        return -EFAULT;
    }
    let Some(old) = signal::swap_mask(u64::from_le_bytes(raw)) else { return -EFAULT };
    let r = sys_select(nfds, r_p, w_p, e_p, tv_p);
    if r == -EINTR {
        signal::restore_mask_after_delivery(old);
    } else {
        signal::restore_mask(old);
    }
    r
}

pub fn sys_select(nfds: u64, r_p: u64, w_p: u64, e_p: u64, tv_p: u64) -> i64 {
    if nfds as usize > MAX_POLLFDS {
        return -EINVAL;
    }
    // The three sets in, 384 bytes of kernel stack.
    let mut r = [0u64; FDSET_WORDS];
    let mut w = [0u64; FDSET_WORDS];
    let mut e = [0u64; FDSET_WORDS];
    {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
        for (ptr, set) in [(r_p, &mut r), (w_p, &mut w), (e_p, &mut e)] {
            if ptr == 0 {
                continue;
            }
            let mut bytes = [0u8; FDSET_WORDS * 8];
            if !aspace.read(ptr, &mut bytes) {
                return -EFAULT;
            }
            for (i, word) in set.iter_mut().enumerate() {
                *word = u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
            }
        }
    }
    // Bits past nfds never existed (a libc zeroes them; so do we).
    if nfds < 1024 {
        let last = (nfds / 64) as usize;
        let mask = (1u64 << (nfds % 64)).wrapping_sub(1);
        for set in [&mut r, &mut w, &mut e] {
            for (i, word) in set.iter_mut().enumerate() {
                if i > last {
                    *word = 0;
                } else if i == last {
                    *word &= mask;
                }
            }
        }
    }
    // The deadline: a timeval, honoured in full (coreutils' `sleep` waits
    // here), or NULL = forever, re-armed below.
    let start = uptime_ms();
    let mut deadline = if tv_p == 0 {
        start + WAIT_MAX_MS
    } else {
        let got: Result<u64, i64> = {
            let Some(cur) = process::current() else { return -EFAULT };
            let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
            let mut bytes = [0u8; 16];
            if !aspace.read(tv_p, &mut bytes) {
                return -EFAULT;
            }
            let sec = i64::from_le_bytes(bytes[0..8].try_into().unwrap());
            let usec = i64::from_le_bytes(bytes[8..16].try_into().unwrap());
            if !(0..1_000_000).contains(&usec) {
                return -EINVAL;
            }
            let ms = sec.saturating_mul(1000).saturating_add(usec / 1000);
            Ok(ms.max(0) as u64)
        };
        match got {
            Ok(ms) => start.saturating_add(ms),
            Err(e) => return e,
        }
    };
    loop {
        let mut outr = [0u64; FDSET_WORDS];
        let mut outw = [0u64; FDSET_WORDS];
        let mut count = 0i64;
        for fd in 0..nfds {
            let (word, bit) = ((fd / 64) as usize, 1u64 << (fd % 64));
            let want_r = r[word] & bit != 0;
            let want_w = w[word] & bit != 0;
            let want_e = e[word] & bit != 0;
            if !want_r && !want_w && !want_e {
                continue;
            }
            let Some(d) = desc_of(fd as usize) else {
                return -EBADF; // POSIX: a watched number that is not open
            };
            let ready = desc_ready(&d);
            if want_r && ready.read {
                outr[word] |= bit;
                count += 1;
            }
            if want_w && ready.write {
                outw[word] |= bit;
                count += 1;
            }
            // exceptfds: nothing exceptional ever happens here -- the set
            // comes back empty, which POSIX lets us choose.
        }
        if count > 0 || (tv_p != 0 && uptime_ms() >= deadline) {
            // The modified sets go back (a NULL set pointer stays NULL --
            // nothing to answer into).
            let Some(cur) = process::current() else { return -EFAULT };
            let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
            for (ptr, set) in [(r_p, &outr), (w_p, &outw)] {
                if ptr == 0 {
                    continue;
                }
                let mut bytes = [0u8; FDSET_WORDS * 8];
                for (i, word) in set.iter().enumerate() {
                    bytes[i * 8..i * 8 + 8].copy_from_slice(&word.to_le_bytes());
                }
                if !aspace.ensure_writable(ptr) || !aspace.write(ptr, &bytes, false) {
                    return -EFAULT;
                }
            }
            return count;
        }
        if signal::interrupt_pending() {
            // A deliverable signal: select answers EINTR (the caller
            // re-enters -- POSIX).
            return -EINTR;
        }
        if uptime_ms() >= deadline {
            // The timeval was NULL -- "wait until a descriptor is ready",
            // not "you may answer timeout after a cap": re-arm the house
            // cap and keep the park honest (the same forever-poll rule).
            deadline = uptime_ms() + WAIT_MAX_MS;
        }
        park_once();
    }
}
