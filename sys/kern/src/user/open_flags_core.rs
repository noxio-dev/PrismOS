// SPDX-License-Identifier: GPL-3.0-or-later
//
// open(2) flag intake (phase 4.4): which of the POSIX `O_*` names the port's
// abi-bits/fcntl.h spells beyond the kernel's own eight the descriptor layer
// lets through.  Pure -- no state, host-tested by tests/open_flags_host.rs.
//
// The kernel refuses a flag bit it does not know (-EINVAL: refuse rather than
// guess), which is right for the ones it cannot honour (O_SYNC, O_DIRECT,
// O_TMPFILE, ...) and wrong for the ones that cost nothing to accept.  GNU
// findutils / coreutils' gnulib `fts` opens every directory with
// `O_RDONLY | O_CLOEXEC | O_DIRECTORY | O_NOCTTY | O_NONBLOCK` (and
// `O_NOFOLLOW`, `O_SEARCH`, the port's O_PATH, for the descriptor it fchdir()s
// through): `find /` printed `/` and died with "Invalid argument" on the first
// of them.
//
//   O_NOCTTY    dropped: opening a terminal never claims it here, that is
//               TIOCSCTTY's job (user/fd.rs, DEV_TTY)
//   O_LARGEFILE dropped: every offset is 64-bit
//   O_NOATIME   dropped: Linux lets a kernel ignore it, there is no atime to spare
//   O_NOFOLLOW  honoured by the VFS (fs/vfs.rs): ELOOP on a final symlink
//   O_PATH      honoured by the VFS (= O_SEARCH, O_EXEC): a path-only description
//
// Everything else the kernel does not know stays -EINVAL.

pub const EINVAL: i64 = 22;

/// The POSIX names (abi-bits/fcntl.h) that are accepted and ignored.
pub const O_NOCTTY: u32 = 0x100;
pub const O_LARGEFILE: u32 = 0x1000;
pub const O_NOATIME: u32 = 0x8000;
const NO_OPS: u32 = O_NOCTTY | O_LARGEFILE | O_NOATIME;

/// What the descriptor layer goes on with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Intake {
    /// The flag bits left once the no-ops are dropped -- all within `known`.
    pub bits: u32,
}

/// Split the raw `flags` argument of open / openat: `known` is every bit the
/// caller (and the VFS behind it) understands, the no-ops above are dropped,
/// anything else is `-EINVAL`.
pub fn intake(flags: u64, known: u32) -> Result<Intake, i64> {
    let flags = flags & !(NO_OPS as u64);
    if flags & !(known as u64) != 0 {
        return Err(-EINVAL);
    }
    Ok(Intake { bits: flags as u32 })
}
