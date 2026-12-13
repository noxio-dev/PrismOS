// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The path namespace of the Linux layer (Linux: fs/namespace.c, the chroot
// half of it).  The two environments keep separate file trees: PrismOS's
// own programs walk the VFS root as always, and the whole Linux system --
// its /bin, /lib64, /etc, everything a Linux userland expects -- lives
// under one directory of that VFS, `ROOT` below.  A Linux process means
// that directory when it says "/": every path it hands the kernel is a
// name in ITS world, and the layer resolves it onto the real one.  The
// process never sees "/usr/linux" -- inside its world the interpreter is
// "/lib64/ld-linux-x86-64.so.2", not "/usr/linux/lib64/...".
//
// The three operations, all pure (host tests can read this file as is):
//
//   * `to_kernel`   a path as the Linux process means it -> the VFS path.
//     Absolute paths re-root at ROOT; relative ones walk from the
//     process's cwd (whose kernel form is kept inside ROOT, see
//     `clamp_cwd`).  `.` and `..` and doubled slashes fold like the VFS's
//     own normalize, but `..` never climbs above ROOT: at the namespace
//     root ".." stays there, exactly what a chroot(2) does (a Linux
//     process saying "/../etc/passwd" means "/etc/passwd", which is
//     "/usr/linux/etc/passwd" here -- never the VFS's own /etc).
//   * `to_linux`    the reverse, for what the layer shows the process:
//     the VFS path of the program it just loaded, its cwd, a resolved
//     link.  A path outside ROOT has no name in the Linux world.
//   * `clamp_cwd`   the cwd a Linux process may keep, applied when an
//     image of the Linux ABI is execve'd or handed the boot: a cwd inside
//     ROOT passes as is, anything else lands at the namespace root.  That
//     keeps the invariant every relative-path resolution relies on: once
//     a process speaks Linux, its cwd is inside ROOT.

/// Where the whole Linux system lives in PrismOS's VFS: what a Linux
/// process calls "/".  One directory, so one tree, so the two
/// environments cannot reach into each other by accident.
pub const ROOT: &str = "/usr/linux";

use alloc::string::String;
use alloc::vec::Vec;

/// How many leading components of a translated path are ROOT's own ("usr",
/// "linux"): the walk never pops below them.
const FLOOR: usize = 2;

/// Resolve `path` the way a Linux process means it, its cwd being `cwd`
/// (the kernel form, inside ROOT by the clamp invariant).  Returns the VFS
/// path to serve the request with.  `cwd` is only consulted for a relative
/// path, and an absolute one ignores it entirely -- so a caller without a
/// process handy (the shell exec'ing the first Linux program) may pass
/// anything, "/" included.
pub fn to_kernel(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(FLOOR + 8);
    parts.push("usr");
    parts.push("linux");
    if !path.starts_with('/') {
        // A relative path starts at the cwd, whose part beyond the ROOT
        // prefix joins the walk.  A cwd outside ROOT (never happens once
        // the clamp runs, but no need to trust it) resolves at the
        // namespace root.
        let base = cwd.strip_prefix(ROOT).unwrap_or("");
        walk(base, &mut parts);
    }
    walk(path, &mut parts);
    join(&parts)
}

/// The Linux form of a kernel `path`: the ROOT prefix comes off
/// ("/usr/linux/bin/ls" is "/bin/ls", ROOT itself is "/").  None when the
/// path lies outside the namespace: the Linux world has no name for it,
/// and the layer keeps the kernel form then (an execfn outside the Linux
/// system, say -- the process still sees the path it was really loaded
/// from).  The prefix must be exact ("/usr/linuxx" is not inside), and
/// what follows it is either nothing or another component.
pub fn to_linux(kernel_path: &str) -> Option<&str> {
    kernel_path
        .strip_prefix(ROOT)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        .map(|rest| if rest.is_empty() { "/" } else { rest })
}

/// The cwd a Linux-ABI process keeps: inside ROOT it passes as is (it is
/// already normalized -- the VFS hands out normalized cwds), anything else
/// lands at the namespace root, what the process calls "/".  Called when a
/// Linux image is execve'd or handed the boot, so that from its first
/// instruction on every relative path the layer resolves stays inside
/// ROOT by construction.
pub fn clamp_cwd(kernel_cwd: &str) -> String {
    let inside = kernel_cwd
        .strip_prefix(ROOT)
        .map_or(false, |rest| rest.is_empty() || rest.starts_with('/'));
    if inside {
        String::from(kernel_cwd)
    } else {
        String::from(ROOT)
    }
}

/// Fold one path's components into `parts`: "." drops, ".." pops unless it
/// would go below the floor (chroot semantics: ".." at the namespace root
/// stays there), a name pushes.  Empty components (doubled slashes) drop.
/// The lifetime ties the components to their source: one walk's parts may
/// come from the cwd, the next's from the path, both alive for the whole
/// resolution, so the caller's vector can hold either.
fn walk<'p>(src: &'p str, parts: &mut Vec<&'p str>) {
    for c in src.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if parts.len() > FLOOR {
                    parts.pop();
                }
            }
            _ => parts.push(c),
        }
    }
}

/// The absolute VFS path of `parts`, "/" when none are left.
fn join(parts: &[&str]) -> String {
    let mut out = String::with_capacity(ROOT.len() + 16);
    for c in parts {
        out.push('/');
        out.push_str(c);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}
