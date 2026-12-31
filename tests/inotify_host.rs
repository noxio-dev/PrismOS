// SPDX-License-Identifier: GPL-3.0-or-later
//
// Host-side tests of inotify: the real inotify_core.rs fed by the real vfs.rs
// over tmpfs.rs, checked against what Linux reports for the same calls.
//
//   rustc --edition 2021 --test tests/inotify_host.rs -o /tmp/inotify_host \
//     && /tmp/inotify_host --test-threads=1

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
#[path = "../sys/kern/src/fs/tmpfs.rs"]
pub mod tmpfs_impl;
#[path = "../sys/kern/src/fs/vfs.rs"]
pub mod vfs_impl;
mod fs {
    pub use super::tmpfs_impl as tmpfs;
    pub use super::vfs_impl as vfs;
}
#[path = "../sys/kern/src/user/inotify_core.rs"]
mod inotify_core;

use fs::vfs::*;
use inotify_core::*;
use std::sync::Mutex;

static GROUP: Mutex<Group> = Mutex::new(Group::new());

fn hook(e: &Change) {
    let mut g = GROUP.lock().unwrap();
    if e.mask & IN_UNMOUNT != 0 {
        g.unmounted(e.key.0);
    } else {
        g.event(e.key, e.mask, e.cookie, e.name);
    }
}

fn setup() -> Vfs {
    let mut v = Vfs::new();
    v.mount("/", Box::new(fs::tmpfs::TmpFs::new())).unwrap();
    v.mkdir("/d", 0o755).unwrap();
    *GROUP.lock().unwrap() = Group::new();
    set_change_hook(Some(hook));
    v
}

fn watch(v: &mut Vfs, path: &str, mask: u32) -> i32 {
    let key = v.watch_key(path, true, false).unwrap();
    GROUP.lock().unwrap().add(key, mask).unwrap()
}

/// The queue as (wd, mask, name), emptied; cookies apart.
fn drain() -> Vec<(i32, u32, String)> {
    let mut g = GROUP.lock().unwrap();
    let (b, n) = g.peek(1 << 20).unwrap();
    assert_eq!(b.len(), g.pending_bytes());
    g.consume(n);
    let w = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let (mut o, mut out) = (0, vec![]);
    while o < b.len() {
        let len = w(o + 12) as usize;
        assert_eq!(len % 16, 0);
        let raw = &b[o + 16..o + 16 + len];
        let end = raw.iter().position(|c| *c == 0).unwrap_or(0);
        out.push((w(o) as i32, w(o + 4), String::from_utf8(raw[..end].to_vec()).unwrap()));
        o += 16 + len;
    }
    assert_eq!(out.len(), n);
    out
}

fn ev(wd: i32, mask: u32, name: &str) -> (i32, u32, String) {
    (wd, mask, name.into())
}

#[test]
fn directory_sees_its_files() {
    let mut v = setup();
    let d = watch(&mut v, "/d", IN_ALL_EVENTS);
    v.write_file("/d/a", b"hello").unwrap();
    assert_eq!(drain(), [ev(d, IN_CREATE, "a"), ev(d, IN_OPEN, "a"), ev(d, IN_MODIFY, "a"), ev(d, IN_CLOSE_WRITE, "a")]);
    let fd = v.open("/d/a", O_READ).unwrap();
    let mut b = [0; 8];
    v.read(fd, &mut b).unwrap();
    v.read(fd, &mut b).unwrap(); // end of file: not an access
    v.close(fd).unwrap();
    assert_eq!(drain(), [ev(d, IN_OPEN, "a"), ev(d, IN_ACCESS, "a"), ev(d, IN_CLOSE_NOWRITE, "a")]);
    v.chmod("/d/a", 0o600).unwrap();
    v.utimens("/d/a", true, Some(1), Some(1)).unwrap();
    v.utimens("/d/a", true, None, Some(1)).unwrap();
    v.truncate("/d/a", 1).unwrap(); // same event as the line above: merged
    assert_eq!(drain(), [ev(d, IN_ATTRIB, "a"), ev(d, IN_MODIFY, "a")]);
    v.mkdir("/d/s", 0o755).unwrap();
    v.symlink("a", "/d/l").unwrap();
    v.link("/d/a", "/d/h").unwrap();
    v.rmdir("/d/s").unwrap();
    v.unlink("/d/a").unwrap();
    assert_eq!(
        drain(),
        [
            ev(d, IN_CREATE | IN_ISDIR, "s"),
            ev(d, IN_CREATE, "l"),
            ev(d, IN_CREATE, "h"),
            ev(d, IN_DELETE | IN_ISDIR, "s"),
            ev(d, IN_DELETE, "a"),
        ]
    );
}

#[test]
fn rename_pairs_by_cookie_and_open_files_follow() {
    let mut v = setup();
    v.mkdir("/e", 0o755).unwrap();
    v.write_file("/d/a", b"x").unwrap();
    v.write_file("/e/b", b"y").unwrap();
    let (d, e) = (watch(&mut v, "/d", IN_ALL_EVENTS), watch(&mut v, "/e", IN_ALL_EVENTS));
    let (a, b) = (watch(&mut v, "/d/a", IN_ALL_EVENTS), watch(&mut v, "/e/b", IN_ALL_EVENTS));
    let fd = v.open("/d/a", O_WRITE).unwrap();
    drain();
    v.rename("/d/a", "/e/b").unwrap();
    {
        let g = GROUP.lock().unwrap();
        let raw = g.peek(1 << 16).unwrap().0;
        let cookies: Vec<u32> = (0..).scan(0usize, |o, _| {
            if *o >= raw.len() { return None; }
            let w = |k: usize| u32::from_le_bytes(raw[*o + k..*o + k + 4].try_into().unwrap());
            let r = (w(4), w(8));
            *o += 16 + w(12) as usize;
            Some(r)
        }).filter(|r| r.0 & (IN_MOVED_FROM | IN_MOVED_TO) != 0).map(|r| r.1).collect();
        assert_eq!(cookies.len(), 2);
        assert!(cookies[0] != 0 && cookies[0] == cookies[1]);
    }
    assert_eq!(
        drain(),
        [
            ev(b, IN_ATTRIB, ""),
            ev(b, IN_DELETE_SELF, ""),
            ev(b, IN_IGNORED, ""),
            ev(d, IN_MOVED_FROM, "a"),
            ev(e, IN_MOVED_TO, "b"),
            ev(a, IN_MOVE_SELF, ""),
        ]
    );
    v.write(fd, b"z").unwrap();
    v.close(fd).unwrap();
    assert_eq!(
        drain(),
        [ev(e, IN_MODIFY, "b"), ev(a, IN_MODIFY, ""), ev(e, IN_CLOSE_WRITE, "b"), ev(a, IN_CLOSE_WRITE, "")]
    );
    v.link("/e/b", "/e/c").unwrap();
    drain();
    v.rename("/e/b", "/e/c").unwrap(); // the same file: nothing happens
    assert_eq!(drain(), []);
}

#[test]
fn deleted_while_open_dies_with_the_last_close() {
    let mut v = setup();
    v.write_file("/d/a", b"x").unwrap();
    let a = watch(&mut v, "/d/a", IN_ALL_EVENTS);
    let (f, g) = (v.open("/d/a", O_READ).unwrap(), v.open("/d/a", O_READ).unwrap());
    drain();
    v.unlink("/d/a").unwrap();
    assert_eq!(drain(), [ev(a, IN_ATTRIB, "")]);
    v.close(f).unwrap();
    assert_eq!(drain(), [ev(a, IN_CLOSE_NOWRITE, "")]);
    v.close(g).unwrap();
    assert_eq!(drain(), [ev(a, IN_CLOSE_NOWRITE, ""), ev(a, IN_DELETE_SELF, ""), ev(a, IN_IGNORED, "")]);
    assert_eq!(GROUP.lock().unwrap().remove(a), Err(-EINVAL));
}

#[test]
fn removed_directory_and_unmount_end_the_watch() {
    let mut v = setup();
    let d = watch(&mut v, "/d", IN_DELETE_SELF | IN_MOVE_SELF);
    v.rename("/d", "/q").unwrap();
    v.rmdir("/q").unwrap();
    assert_eq!(drain(), [ev(d, IN_MOVE_SELF, ""), ev(d, IN_DELETE_SELF, ""), ev(d, IN_IGNORED, "")]);
    v.mkdir("/m", 0o755).unwrap();
    v.mount("/m", Box::new(fs::tmpfs::TmpFs::new())).unwrap();
    v.create("/m/f", 0o644).unwrap();
    let m = watch(&mut v, "/m", IN_CREATE);
    let f = watch(&mut v, "/m/f", IN_MODIFY);
    v.umount("/m").unwrap();
    let mut got = drain();
    got.sort();
    let mut want = vec![ev(m, IN_UNMOUNT, ""), ev(m, IN_IGNORED, ""), ev(f, IN_UNMOUNT, ""), ev(f, IN_IGNORED, "")];
    want.sort();
    assert_eq!(got, want);
}

#[test]
fn watch_flags() {
    let mut v = setup();
    v.write_file("/d/a", b"x").unwrap();
    v.symlink("a", "/d/l").unwrap();
    assert_eq!(v.watch_key("/d/l", true, false), v.watch_key("/d/a", true, false));
    assert_ne!(v.watch_key("/d/l", false, false), v.watch_key("/d/a", true, false));
    assert!(matches!(v.watch_key("/d/a", true, true), Err(FsError::NotDir)));
    assert!(matches!(v.watch_key("/nope", true, false), Err(FsError::NotFound)));
    let key = v.watch_key("/d/a", true, false).unwrap();
    let mut g = GROUP.lock().unwrap();
    assert_eq!(g.add(key, IN_ONLYDIR), Err(-EINVAL));
    let wd = g.add(key, IN_MODIFY).unwrap();
    assert_eq!(g.add(key, IN_ATTRIB | IN_MASK_ADD), Ok(wd));
    assert_eq!(g.add(key, IN_ATTRIB | IN_MASK_CREATE), Err(-EEXIST));
    assert!(g.event(key, IN_MODIFY, 0, "") && g.event(key, IN_ATTRIB, 0, ""));
    assert_eq!(g.add(key, IN_OPEN | IN_ONESHOT), Ok(wd));
    assert!(!g.event(key, IN_MODIFY, 0, ""));
    assert!(g.event(key, IN_OPEN, 0, ""));
    assert!(!g.event(key, IN_OPEN, 0, ""));
    drop(g);
    assert_eq!(drain(), [ev(wd, IN_MODIFY, ""), ev(wd, IN_ATTRIB, ""), ev(wd, IN_OPEN, ""), ev(wd, IN_IGNORED, "")]);
}

#[test]
fn reads_whole_records_and_overflows_once() {
    let mut g = Group::new();
    let wd = g.add((1, 1), IN_ALL_EVENTS).unwrap();
    g.event((1, 1), IN_CREATE, 0, "fifteen-letters");
    g.event((1, 1), IN_CREATE, 0, "sixteen-letters!");
    assert_eq!(g.pending_bytes(), 32 + 48);
    assert_eq!(g.peek(31), Err(-EINVAL));
    assert_eq!(g.peek(79).unwrap().1, 1);
    g.consume(2);
    for i in 0..MAX_QUEUED + 10 {
        g.event((1, 1), IN_CREATE, 0, &i.to_string());
    }
    let (_, n) = g.peek(usize::MAX).unwrap();
    assert_eq!(n, MAX_QUEUED + 1);
    g.consume(MAX_QUEUED);
    assert_eq!(&g.peek(16).unwrap().0[..8], [(-1i32).to_le_bytes(), IN_Q_OVERFLOW.to_le_bytes()].concat());
    assert!(wd > 0);
}
