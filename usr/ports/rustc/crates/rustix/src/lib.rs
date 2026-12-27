// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The few functions of rustix that cargo's crates call (tempfile, gix-index,
// gix-prompt, terminal_size), on std and libc.  The real one lists every
// constant of every system it knows.

use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

pub mod io {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Errno(i32);

    pub type Result<T> = std::result::Result<T, Errno>;

    impl Errno {
        pub(crate) fn last() -> Errno {
            Errno(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
        }
    }

    impl From<Errno> for std::io::Error {
        fn from(e: Errno) -> Self {
            std::io::Error::from_raw_os_error(e.0)
        }
    }

    impl std::fmt::Display for Errno {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            std::io::Error::from(*self).fmt(f)
        }
    }

    impl std::error::Error for Errno {}
}

fn check(r: libc::c_int) -> io::Result<()> {
    if r < 0 { Err(io::Errno::last()) } else { Ok(()) }
}

pub mod fs {
    use super::*;

    pub use libc::stat as Stat;

    pub fn rename<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }

    pub fn unlink<P: AsRef<Path>>(path: P) -> std::io::Result<()> {
        std::fs::remove_file(path)
    }

    pub fn fstat<Fd: AsFd>(fd: Fd) -> std::io::Result<Stat> {
        let mut st = unsafe { std::mem::zeroed() };
        check(unsafe { libc::fstat(fd.as_fd().as_raw_fd(), &mut st) })?;
        Ok(st)
    }

    pub fn lstat<P: AsRef<Path>>(path: P) -> std::io::Result<Stat> {
        let path = CString::new(path.as_ref().as_os_str().as_bytes())?;
        let mut st = unsafe { std::mem::zeroed() };
        check(unsafe { libc::lstat(path.as_ptr(), &mut st) })?;
        Ok(st)
    }
}

pub mod termios {
    use super::*;
    use std::ops::{BitAndAssign, BitOrAssign, Not};

    pub use libc::winsize as Winsize;

    #[derive(Clone, Copy, Debug)]
    pub struct LocalModes(libc::tcflag_t);

    impl LocalModes {
        pub const ECHO: LocalModes = LocalModes(libc::ECHO);
        pub const ECHONL: LocalModes = LocalModes(libc::ECHONL);
    }

    impl Not for LocalModes {
        type Output = LocalModes;
        fn not(self) -> LocalModes {
            LocalModes(!self.0)
        }
    }

    impl BitAndAssign for LocalModes {
        fn bitand_assign(&mut self, o: LocalModes) {
            self.0 &= o.0;
        }
    }

    impl BitOrAssign for LocalModes {
        fn bitor_assign(&mut self, o: LocalModes) {
            self.0 |= o.0;
        }
    }

    #[derive(Clone)]
    pub struct Termios {
        raw: libc::termios,
        pub local_modes: LocalModes,
    }

    pub enum OptionalActions {
        Flush,
    }

    pub fn tcgetattr<Fd: AsFd>(fd: Fd) -> io::Result<Termios> {
        let mut raw: libc::termios = unsafe { std::mem::zeroed() };
        check(unsafe { libc::tcgetattr(fd.as_fd().as_raw_fd(), &mut raw) })?;
        Ok(Termios { raw, local_modes: LocalModes(raw.c_lflag) })
    }

    pub fn tcsetattr<Fd: AsFd>(fd: Fd, action: OptionalActions, t: &Termios) -> io::Result<()> {
        let OptionalActions::Flush = action;
        let mut raw = t.raw;
        raw.c_lflag = t.local_modes.0;
        check(unsafe { libc::tcsetattr(fd.as_fd().as_raw_fd(), libc::TCSAFLUSH, &raw) })
    }

    pub fn isatty<Fd: AsFd>(fd: Fd) -> bool {
        unsafe { libc::isatty(fd.as_fd().as_raw_fd()) == 1 }
    }

    pub fn tcgetwinsize<Fd: AsFd>(fd: Fd) -> io::Result<Winsize> {
        let mut ws: Winsize = unsafe { std::mem::zeroed() };
        check(unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), libc::TIOCGWINSZ, &mut ws) })?;
        Ok(ws)
    }
}
