// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// bigmap -- what a program of rustc's size asks of the kernel, and what the
// file cache behind mmap and execve must never do.  Run by bigmap_test.py,
// which generates BIG (its bytes: see `byte`).
//
// Prints PASS or FAIL per check; the exit status is the number of failures.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::Command;
use std::time::Instant;

const PAGE: usize = 4096;
static BIG: &[u8] = include_bytes!(env!("BIG"));
/// Together with BIG, an image well over the old 64 MiB.
static mut ZEROS: [u8; 300 << 20] = [0; 300 << 20];

const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_PRIVATE: i32 = 2;

extern "C" {
    fn mmap(a: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    fn munmap(a: *mut c_void, len: usize) -> i32;
    fn mprotect(a: *mut c_void, len: usize, prot: i32) -> i32;
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, flags: i32) -> i32;
    fn _exit(code: i32) -> !;
}

type Outcome = Result<(), String>;

macro_rules! want {
    ($cond:expr) => {
        if !$cond {
            return Err(format!("line {}: {}", line!(), stringify!($cond)));
        }
    };
}

fn byte(i: usize) -> u8 {
    (i / PAGE * 31 + i % 251) as u8
}

/// One private mapping of a file, whole pages of `len` bytes.
struct Map(*mut u8, usize);

impl Map {
    fn new(path: &str, len: usize, prot: i32) -> Result<Map, String> {
        let f = File::open(path).map_err(|e| e.to_string())?;
        // The descriptor is closed on return: the mapping must not need it.
        let p = unsafe { mmap(std::ptr::null_mut(), len, prot, MAP_PRIVATE, f.as_raw_fd(), 0) };
        if p as isize == -1 {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()));
        }
        Ok(Map(p.cast(), len))
    }
    fn bytes(&self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.0, self.1) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        unsafe { munmap(self.0.cast(), self.1) };
    }
}

/// Run `f` in a child; Some(exit code), or None when a signal ended it.
fn child(f: impl FnOnce() -> i32) -> Option<i32> {
    unsafe {
        let pid = fork();
        if pid == 0 {
            _exit(f());
        }
        let mut st = 0;
        waitpid(pid, &mut st, 0);
        (st & 0x7f == 0).then_some(st >> 8 & 0xff)
    }
}

fn meminfo(field: &str) -> u64 {
    let s = fs::read_to_string("/proc/meminfo").unwrap();
    let l = s.lines().find(|l| l.starts_with(field)).unwrap();
    l.split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn constants() -> Outcome {
    want!(BIG.iter().enumerate().step_by(509).all(|(i, b)| *b == byte(i)));
    Ok(())
}

fn image() -> Outcome {
    want!(BIG.len() == 100 << 20);
    constants()?;
    let z = unsafe { &mut *std::ptr::addr_of_mut!(ZEROS) };
    for i in (0..z.len()).step_by(1 << 20) {
        want!(z[i] == 0);
        z[i] = 7;
    }
    Ok(())
}

#[inline(never)]
fn dive(n: usize) -> usize {
    let mut frame = [n as u8; 1024];
    std::hint::black_box(&mut frame);
    if n == 0 { 0 } else { dive(n - 1) + frame[n % 1024] as usize / 256 + 1 }
}

/// 6 MiB deep on the main thread, whose stack used to be 1 MiB.
fn stack() -> Outcome {
    want!(dive(6 * 1024 - 512) >= 6 * 1024 - 512);
    Ok(())
}

/// mlibc has no working `sbrk`: PrismOS's system call 21.
fn brk(to: usize) -> usize {
    let r;
    unsafe { std::arch::asm!("syscall", inlateout("rax") 21usize => r, in("rdi") to, out("rcx") _, out("r11") _) };
    r
}

/// The break used to run into the signal trampoline at 256 MiB.
fn heap() -> Outcome {
    let len = 600usize << 20;
    let p = brk(0);
    want!(brk(p + len) == p + len);
    for i in (0..len).step_by(8 << 20) {
        unsafe { ((p + i) as *mut u8).write(1) };
    }
    want!(Command::new("true").status().is_ok_and(|s| s.success()));
    want!(brk(p) == p);
    Ok(())
}

fn private_writes() -> Outcome {
    let path = "/root/bigmap.dat";
    let len = 10 * PAGE;
    let old = vec![b'a'; len - 100];
    fs::write(path, &old).unwrap();
    let a = Map::new(path, len, PROT_READ | PROT_WRITE)?;
    let b = Map::new(path, len, PROT_READ)?;
    want!(a.bytes()[..old.len()] == old[..] && a.bytes()[old.len()..].iter().all(|b| *b == 0));
    a.bytes()[5] = b'!';
    // Written by the kernel, not by us: the same copy must happen.
    File::open("/dev/zero").unwrap().read_exact(&mut a.bytes()[PAGE..PAGE + 9]).unwrap();
    // Made writable after the fact.
    let c = Map::new(path, len, PROT_READ)?;
    want!(unsafe { mprotect(c.0.cast(), len, PROT_READ | PROT_WRITE) } == 0);
    c.bytes()[2 * PAGE] = b'?';
    // Seen by nobody else: another mapping, a new one, the file.
    let d = Map::new(path, len, PROT_READ)?;
    want!(b.bytes()[..old.len()] == old[..] && d.bytes()[..old.len()] == old[..]);
    want!(fs::read(path).unwrap() == old);
    want!(a.bytes()[5] == b'!' && a.bytes()[PAGE] == 0 && c.bytes()[2 * PAGE] == b'?');
    // Nor by a child, whose own writes stay its own.
    want!(child(|| { let ok = a.bytes()[5] == b'!'; a.bytes()[5] = b'x'; a.bytes()[6] = b'x'; !ok as i32 }) == Some(0));
    want!(a.bytes()[5] == b'!' && a.bytes()[6] == b'a' && fs::read(path).unwrap() == old);
    Ok(())
}

fn protections() -> Outcome {
    let path = "/root/bigmap.dat";
    let ro = Map::new(path, PAGE, PROT_READ)?;
    want!(child(|| { ro.bytes()[0] = 1; 0 }).is_none());
    // Writable, never written, then sealed (what ld.so does to RELRO).
    let sealed = Map::new(path, PAGE, PROT_READ | PROT_WRITE)?;
    want!(unsafe { mprotect(sealed.0.cast(), PAGE, PROT_READ) } == 0);
    want!(child(|| { sealed.bytes()[0] = 1; 0 }).is_none());
    want!(fs::read(path).unwrap()[0] == b'a');
    Ok(())
}

fn file_changes() -> Outcome {
    let path = "/root/bigmap.dat";
    let see = |want: &[u8]| -> Result<bool, String> { Ok(Map::new(path, PAGE, PROT_READ)?.bytes()[..want.len()] == *want) };
    fs::write(path, b"first").unwrap();
    want!(see(b"first\0")?);
    let kept = Map::new(path, PAGE, PROT_READ)?;
    fs::write(path, b"2nd").unwrap();
    want!(see(b"2nd\0\0\0")?);
    fs::OpenOptions::new().append(true).open(path).unwrap().write_all(b"+more").unwrap();
    want!(see(b"2nd+more\0")?);
    File::options().write(true).open(path).unwrap().set_len(4).unwrap();
    want!(see(b"2nd+\0\0")?);
    // Deleted and created again: ext4 gives the inode number to the new file.
    for i in 0..20 {
        fs::remove_file(path).unwrap();
        let text = format!("life {i}");
        fs::write(path, &text).unwrap();
        want!(see(text.as_bytes())?);
    }
    // Replaced and deleted under a mapping.
    fs::write("/root/bigmap.new", b"other").unwrap();
    fs::rename("/root/bigmap.new", path).unwrap();
    want!(see(b"other")?);
    fs::remove_file(path).unwrap();
    want!(kept.bytes()[..5] == *b"first");
    Ok(())
}

/// The same 100 MiB in five processes at once, on a machine with 512 MiB.
fn sharing() -> Outcome {
    let me = std::env::current_exe().unwrap();
    let before = meminfo("MemAvailable");
    let start = Instant::now();
    let mut kids: Vec<_> = (0..5).map(|_| Command::new(&me).arg("hold").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap()).collect();
    for k in &mut kids {
        k.stdout.as_mut().unwrap().read_exact(&mut [0; 3]).unwrap();
    }
    let used = before.saturating_sub(meminfo("MemAvailable"));
    println!("     5 copies: {} ms, {} MiB more in use", start.elapsed().as_millis(), used >> 10);
    for mut k in kids {
        drop(k.stdin.take());
        want!(k.wait().unwrap().success());
    }
    want!(used < 60 << 10);
    Ok(())
}

/// Anonymous memory comes first: the cache gives way instead of -ENOMEM or
/// the OOM killer, and comes back intact.
fn pressure() -> Outcome {
    let kills = || fs::read_to_string("/proc/meminfo").unwrap().lines().find(|l| l.starts_with("OomKills")).unwrap().to_string();
    let before = kills();
    let data = vec![b'z'; 40 << 20];
    fs::write("/root/bigmap.dat", &data).unwrap();
    want!(Map::new("/root/bigmap.dat", data.len(), PROT_READ)?.bytes() == data);
    let full = meminfo("Cached");
    let n = (meminfo("MemFree") as usize + (30 << 10)) << 10;
    let mut v: Vec<u8> = Vec::with_capacity(n);
    for i in (0..n).step_by(PAGE) {
        unsafe { v.as_mut_ptr().add(i).write(1) };
    }
    println!("     cached: {} MiB, {} under pressure", full >> 10, meminfo("Cached") >> 10);
    want!(meminfo("Cached") < full);
    drop(v);
    want!(kills() == before);
    want!(Map::new("/root/bigmap.dat", data.len(), PROT_READ)?.bytes() == data);
    fs::remove_file("/root/bigmap.dat").unwrap();
    constants()
}

/// More memory than the machine has: written, read back, and inherited by a
/// child while most of it is in swap.
fn swap() -> Outcome {
    let n = ((meminfo("MemAvailable") as usize) << 10) + (90 << 20);
    let mut v: Vec<u8> = Vec::with_capacity(n);
    let word = |i: usize| (v.as_ptr() as usize + i) as *mut usize;
    let check = |k: usize| (0..n / PAGE).all(|p| unsafe { *word(p * PAGE) == p * k + 1 });
    let start = Instant::now();
    for p in 0..n / PAGE {
        unsafe { *word(p * PAGE) = p + 1 };
    }
    let out = (meminfo("SwapTotal") - meminfo("SwapFree")) >> 10;
    println!("     {} MiB written, {out} in swap, {} ms", n >> 20, start.elapsed().as_millis());
    want!(out > 40);
    want!(check(1));
    drop(v);
    // Fork needs the whole of it twice when the child reads it: half the RAM.
    let n = 200usize << 20;
    v = Vec::with_capacity(n);
    let word = |i: usize| (v.as_ptr() as usize + i) as *mut usize;
    let check = |k: usize| (0..n / PAGE).all(|p| unsafe { *word(p * PAGE) == p * k + 1 });
    for p in 0..n / PAGE {
        unsafe { *word(p * PAGE) = p * 3 + 1 };
    }
    let hog: Vec<u8> = vec![1; ((meminfo("MemAvailable") as usize) << 10) + (60 << 20)];
    std::hint::black_box(&hog);
    drop(hog);
    want!(child(|| !check(3) as i32) == Some(0));
    want!(check(3));
    Ok(())
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("hold") {
        println!("ok");
        let _ = std::io::stdin().read(&mut [0]);
        return;
    }
    let tests: [(&str, fn() -> Outcome); 9] = [
        ("private writes", private_writes),
        ("protections", protections),
        ("file changes", file_changes),
        ("sharing", sharing),
        ("image", image),
        ("stack", stack),
        ("heap", heap),
        ("pressure", pressure),
        ("swap", swap),
    ];
    let mut failures = 0;
    for (name, test) in tests {
        match test() {
            Ok(()) => println!("PASS {name}"),
            Err(e) => {
                failures += 1;
                println!("FAIL {name}: {e}");
            }
        }
    }
    println!("bigmap: {} of {} passed", tests.len() - failures, tests.len());
    std::process::exit(failures as i32);
}
