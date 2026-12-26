// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// System call dispatch (phase 2): the Rust side of the `syscall` entry stub
// in user/usermode.rs.  The frame (registers of the caller, including the
// syscall number in rax and the arguments in rdi/rsi/rdx) is already built
// on the kernel stack of the running process; the result goes back in
// frame.rax and the stub returns to ring 3 with `sysretq`.
//
// System call ABI (Linux-like):
//   rax = number, rdi/rsi/rdx/r10/r8/r9 = arguments, result in rax
//   (negative errno on failure); rcx and r11 are clobbered by the CPU.
//     0 exit(code)            1 write(fd, buf, len)       2 getpid()
//     3 uptime_ms()           4 yield()
//     5 sleep(ms)             6 setprio(level)   (phase 2.3)
//     7 execve(path, argv, envp)                    (phase 2.4)
//     8 fork()                9 wait(pid, status_ptr, flags)  (phase 2.5)
//    10 kill(pid, sig)       11 signal(sig, handler)
//    12 sigreturn()
//    13 read(fd, buf, len)   14 open(path, flags, mode) 15 close(fd)
//    16 lseek(fd, off, whence)  17 dup(fd)            18 pipe(int *fds)
//                                                          (phase 2.6)
//    19 stat(path, st)       20 fstat(fd, st)          21 brk(addr)
//    22 mmap(a,len,prot,fl,fd,off)  23 munmap(addr, len)
//    24 chdir(path)          25 getcwd(buf, size)      (phase 3.1:
//    26 dup2(old, new)       27 fcntl(fd, cmd, arg)     the newlib
//    28 getdents(fd, buf, len)  29 ioctl(fd, req, arg)   syscall set)
//    30 unlink(path)         31 mkdir(path, mode)      32 rmdir(path)
//    33 rename(old, new)     34 link(old, new)         35 uname(buf)
//
// Phase 3.2 (the mlibc prerequisites, first step):
//    36 arch_prctl(code, addr)          TLS: the FS/GS base pair
//    37 futex(uaddr, op, val, timeout, uaddr2, val3) -- six arguments
//                                      (r10 / r8 / r9 carry 4..6, like
//                                      mmap)
//    38 sigaction(sig, act, oldact)    39 sigprocmask(how, set, oldset)
//    40 mprotect(addr, len, prot)     41 poll(fds, nfds, timeout_ms)
//    42 select(nfds, r, w, e, tv)     43 clock_gettime(clk, ts)
//                                      (select's 4th and 5th ride in
//                                      r10 / r8)
//
// Phase 3.3 (the user-space framebuffer, for the mlibc cube port):
//    44 fb_info(struct prism_fb_info *)  the screen's geometry + format
//    45 fb_blit(src, w, h, stride, x, y) copy caller-packed pixels onto
//                                      the console surface -- six arguments
//                                      (r10 / r8 / r9 carry 4..6, like
//                                      mmap)
//
// Phase 3.3 (the rest: the init / TTY / /proc step):
//    46 symlink(target, linkpath)   47 readlink(path, buf, bufsz)
//    48 statfs(path, buf)          the mount a path sits on
//    49 getppid()                   50 getuid()        51 getgid()
//    52 umask(mask)                 53 gettimeofday(tv, tz)
//    54 nanosleep(req, rem)         57 reboot(cmd)
//    55 mount(source, target, fstype, flags) -- four args, flags in r10
//    56 umount(target)
//
// Phase 3.3.4 (sessions and process groups):
//    58 lstat(path, buf)            stat that does not follow the final link
//    73 getrandom(buf, len, flags)
//    74..89 identities: set[ug]id, get[eg]id, set/getres[ug]id, set/getgroups,
//           chown / fchown / lchown, access (user/ident.rs, phase 3.5.3)
//    90..102 AF_UNIX stream sockets: socket, socketpair, bind, listen, accept4,
//           connect, sendmsg, recvmsg, shutdown, getsockname, getpeername,
//           getsockopt, setsockopt (user/fd/unix.rs)
//    103 sync()                     flush every mounted file system
//    104..108 threads (phase 4.2): clone(flags, stack, ptid, ctid, tls) --
//           the Linux x86-64 argument order, thread form only --,
//           gettid(), thread_exit(), set_tid_address(addr), tgkill(tgid,
//           tid, sig).  getpid() answers the thread GROUP's id; exit(2)
//           ends the whole group, thread_exit(2) the caller only.
//    109..111 epoll: epoll_create1(flags), epoll_ctl(epfd, op, fd, ev),
//           epoll_wait(epfd, events, max, timeout_ms) (user/fd/epoll.rs)
//    112 sigaltstack(ss, old_ss)    the alternate signal stack (SA_ONSTACK);
//           sigaction now also takes SA_SIGINFO (user/signal.rs)
//    59 setsid()                    60 setpgid(pid, pgid)   61 getpgid(pid)
//    (a negative kill pid names a group; TIOCSCTTY claims a terminal)
//    113 ftruncate(fd, len)         114 truncate(path, len)
//    115 fallocate(fd, mode, off, len)   116 memfd_create(name, flags)
//           (phase 2.2 for Xorg: with MAP_SHARED on tmpfs files and /dev/shm,
//           user/fd.rs and user/sysc.rs)
//    117 getrlimit(res, rlim)       118 setrlimit(res, rlim)
//    119 prlimit64(pid, res, new, old)   -- `old` in r10
//    120 mlock(addr, len)           121 munlock(addr, len)
//    122 sched_getaffinity(pid, len, mask)   123 sched_setaffinity(pid, len, mask)
//           (phase 2.4 for Xorg: user/sysc.rs, the limit table in
//           user/rlimit_core.rs)
//    124 eventfd2(initval, flags)   (user/fd/eventfd.rs, counter in user/eventfd_core.rs)
//    125 epoll_pwait(epfd, events, max, timeout, sigmask, sigsetsize)
//           -- r10, r8, r9 carry the last three (user/fd/epoll.rs)
//    126 timerfd_create(clockid, flags)
//    127 timerfd_settime(fd, flags, new, old)   -- r10 carries `old`
//    128 timerfd_gettime(fd, cur)
//           (user/fd/timerfd.rs, state machine in user/timerfd_core.rs)
//    129 signalfd4(fd, mask, sizemask, flags)   -- r10 carries `flags`
//    130..140 openat fstatat mkdirat unlinkat readlinkat renameat symlinkat
//             linkat faccessat fchmodat fchownat (dirfd first; user/fd/at.rs)
//           (user/fd/signalfd.rs, rules in user/signalfd_core.rs)
//    141 shmget(key, size, flg)     142 shmat(id, addr, flg) -> address
//    143 shmdt(addr)                144 shmctl(id, cmd, buf)
//    145 pselect(nfds, r, w, e, tv, sigmask)
//           (System V shared memory, user/shm.rs, rules in user/shm_core.rs)
//    146 getsid(pid)                 session id of pid (0 = caller)
//    147 pread  148 pwrite  149 fstatfs  150 flock (user/fd/pos.rs)
//    151 mknodat (user/fd/fifo.rs)  152 sigsuspend  153 sigpending
//    154 sigqueue (user/signal.rs)  155 setpriority  156 getpriority
//    157 waitid (user/process.rs)   158 chroot  159 clock_settime
//    160..164 timer_create, _settime, _gettime, _delete, _getoverrun
//           (user/ptimer.rs)        165 msync  166 mremap (user/sysc.rs)
//
// Phase 3.4 (the BusyBox step -- the gaps the port revealed):
//    62 fchdir(fd)                  the directory an fd is open on
//    63 fsync(fd)                   flush the open file's mount
//    64 chmod(path, mode)           the permission bits (journal-written)
//    65 fchmod(fd, mode)            the same, through an open file
//    66 wait4(pid, &status, flags, &rusage)  wait with the child's rusage
//    67 getrusage(who, &rusage)     SELF / CHILDREN / THREAD
//    68 utimensat(dirfd, path, &times[2], flags)  atime / mtime, the
//                                   UTIME_NOW / UTIME_OMIT pair included
//
// `exit` never returns to the caller.  `yield` and `sleep` switch to another
// process and come back here only when the process is scheduled again (the
// trap frame stayed on its kernel stack).  `yield` only hands the CPU to a
// process of the same priority level or a better one.  `sleep` parks the
// process for at least `ms` milliseconds (capped at 10 s) and returns 0.
// `setprio` lowers the caller's priority (levels 0 = best .. 3); it returns
// the previous level, -EINVAL for a level out of range and -EPERM when the
// request would raise the priority.
//
// `execve` replaces the calling process's image by an ELF executable of the
// VFS (user/elf.rs): new address space, fresh System V stack (argc, argv,
// envp, auxv), fresh FPU state and clean signal handlers; the pid, priority,
// CPU budget and descriptor table stay (POSIX keeps the fds).  It returns
// only on failure (-ENOENT, -ENOEXEC, -EACCES, -E2BIG, -ENOMEM, -EFAULT ...)
// and then the caller is untouched.
//
// Phase 2.5: `fork` clones the caller copy-on-write and returns the child's
// pid (the child resumes in ring 3 with rax = 0).  `wait` reaps a dead
// child (-ECHILD when there is none, WNOHANG returns 0 instead of
// blocking) and writes its Linux-style status word.  `kill` and `signal`
// are the basic signal API (user/signal.rs); `sigreturn` is what a handler
// returns into (through the trampoline page) -- it restores the frame
// pushed at delivery, so the interrupted code keeps its registers and its
// syscall return value.  A pending signal is delivered between the return
// value and `sysretq`.
//
// Phase 2.6: the descriptor layer (user/fd.rs) sits in front of the VFS:
// every process owns a fd table (0/1/2 on the console), `fork` shares the
// open descriptions with the child, `write`/`read`/`open`/`close`/
// `lseek`/`dup`/`pipe` are the six syscalls above, and the device nodes of
// /dev (devfs) resolve through it.
//
// Phase 3.1 (the newlib set): stat / fstat / brk / mmap / munmap /
// chdir / getcwd / uname (user/sysc.rs) and dup2 / fcntl / getdents /
// ioctl / unlink / mkdir / rmdir / rename / link (user/fd.rs) -- 17 new
// numbers, plus O_NONBLOCK / O_CLOEXEC, a per-process cwd and the SIGPIPE
// rule inside the old ones.  Arguments beyond the third arrive in
// r10 / r8 / r9 (mmap needs six).

use crate::arch::TrapFrame;
use crate::mem::vmm::AddressSpace;
use crate::user::abi::Abi;
use crate::user::elf;
use crate::user::fd;
use crate::user::futex;
use crate::user::process;
use crate::user::ident;
use crate::user::signal;
use crate::user::sysc;
use crate::user::usermode::{EFAULT, ENOSYS};
use alloc::string::String;
use alloc::vec::Vec;

const ENOENT: i64 = 2;
const E2BIG: i64 = 7;
const ENAMETOOLONG: i64 = 36;

/// NUL-terminated string at the user address `ptr` (without the NUL).
/// Shared by execve and the descriptor layer's `open` (phase 2.6).
pub(crate) fn read_user_cstr(aspace: &AddressSpace, ptr: u64, max: usize) -> Result<Vec<u8>, i64> {
    let mut out = Vec::new();
    let mut p = ptr;
    loop {
        // Never read past the end of the page in one go: the next one may
        // be unmapped even though the string ends before it.
        let n = ((4096 - (p & 4095)) as usize).min(64);
        let mut buf = [0u8; 64];
        if !aspace.read(p, &mut buf[..n]) {
            return Err(-EFAULT);
        }
        if let Some(z) = buf[..n].iter().position(|&b| b == 0) {
            out.extend_from_slice(&buf[..z]);
            return if out.len() > max { Err(-E2BIG) } else { Ok(out) };
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > max {
            return Err(-E2BIG);
        }
        p += n as u64;
    }
}

/// A NULL-terminated array of string pointers (argv / envp); 0 = empty.
fn read_user_strv(aspace: &AddressSpace, ptr: u64) -> Result<Vec<Vec<u8>>, i64> {
    let mut v = Vec::new();
    if ptr == 0 {
        return Ok(v);
    }
    let mut total = 0usize;
    for i in 0u64.. {
        let mut w = [0u8; 8];
        if !aspace.read(ptr + i * 8, &mut w) {
            return Err(-EFAULT);
        }
        let sp = u64::from_le_bytes(w);
        if sp == 0 {
            return Ok(v);
        }
        let s = read_user_cstr(aspace, sp, elf::MAX_STRING)?;
        total += elf::arg_cost(&s);
        if total > elf::MAX_ARG_BYTES {
            return Err(-E2BIG);
        }
        v.push(s);
    }
    Err(-E2BIG)
}

/// execve(path, argv, envp): see the header comment.
fn sys_execve(frame: &mut TrapFrame, path_p: u64, argv_p: u64, envp_p: u64) -> i64 {
    let Some(cur) = process::current() else { return -EFAULT };
    // A worker thread cannot take over the process's identity (phase 4.2).
    if let Err(e) = process::exec_prepare() {
        return e;
    }
    let loaded = {
        let Some(aspace) = cur.aspace.as_ref() else { return -EFAULT };
        let path = match read_user_cstr(aspace, path_p, 255) {
            Ok(p) => p,
            Err(e) if e == -E2BIG => return -ENAMETOOLONG,
            Err(e) => return e,
        };
        let Ok(path) = String::from_utf8(path) else { return -ENOENT };
        if path.is_empty() {
            return -ENOENT;
        }
        let argv = match read_user_strv(aspace, argv_p) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let envp = match read_user_strv(aspace, envp_p) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let abs = process::abs_current(&path);
        // A program started without argv still gets argv[0].
        let argv = if argv.is_empty() { alloc::vec![path.clone().into_bytes()] } else { argv };
        // /proc's view of the new image (phase 3.3), taken now: the flat
        // command line it was started with.
        let flat = process::argv_flat(&argv);
        // Phase 3.5.4: the effective ids must be allowed to execute it.
        let est = match crate::fs::fsys::vfs().exec_check(&abs) {
            Ok(st) => st,
            Err(e) => return -crate::user::fd::fs_errno(e),
        };
        match elf::load_path(&abs, &argv, &envp) {
            Ok(l) => (l, abs, flat, est),
            Err(e) => return -e.errno(),
        }
    };
    let (new, abs, flat, est) = loaded;
    // The Linux layer resolves its paths in a tree of its own, which knows
    // nothing of `chroot`: such an image must not start from inside one.
    if new.abi == Abi::Linux && !cur.root.is_empty() {
        return -8; // ENOEXEC
    }
    crate::user::ptimer::drop_all(cur.tgid);
    // Point of no return: the other threads of the group end (phase 4.2),
    // then swap the address space (the new tables go live before the old
    // ones are freed), rename the process, restart in ring 3.
    process::exec_kill_workers();
    let old = cur.aspace.replace(new.aspace);
    // SAFETY: the new tables share the kernel half, so the running kernel
    // code stays mapped; the old ones are dropped only after the switch.
    unsafe { cur.aspace.as_ref().unwrap().activate() };
    drop(old);
    cur.name = elf::base_name(&abs);
    // The ABI of the new image (the loader that built it decided, see
    // user/abi.rs): from the next instruction in ring 3 on, the process's
    // system calls speak that world's numbers to that world's dispatcher.
    cur.abi = new.abi;
    // A Linux image lives in the Linux system's namespace (linux/fs/
    // path.rs): its cwd moves inside the Linux root -- what the process
    // calls "/" -- so every path the Linux layer resolves for it from now
    // on stays inside by construction.  A PrismOS image keeps the cwd it
    // had: the two worlds' paths never mix.
    if cur.abi == Abi::Linux {
        cur.cwd = crate::linux::fs::path::clamp_cwd(&cur.cwd);
    }
    // /proc's view of the new image (phase 3.3): the command line it was
    // started with and the binary it became.
    cur.argv = flat;
    cur.exe = abs.clone();
    // setuid / setgid binaries (phase 3.5.4): the effective id becomes the
    // file's owner, the saved id follows; everything else stays.
    if est.mode & 0o4000 != 0 {
        cur.cred.euid = est.uid;
        cur.suid = est.uid;
    } else {
        cur.suid = cur.cred.euid;
    }
    if est.mode & 0o2000 != 0 && est.mode & 0o010 != 0 {
        cur.cred.egid = est.gid;
        cur.sgid = est.gid;
    } else {
        cur.sgid = cur.cred.egid;
    }
    cur.fpu.reset();
    cur.signals.exec_reset(); // POSIX: caught -> default, SIG_IGN kept, mask kept
    cur.brk_base = new.image_end; // the new image's heap bounds (3.1)
    cur.brk = new.image_end;
    cur.fds.close_exec(); // POSIX: the O_CLOEXEC numbers go (phase 3.1)
    // The fresh image has no TLS of its own yet (phase 3.2): zero the
    // thread registers -- arch_prctl installs the new ones.
    cur.fs_base = 0;
    cur.gs_base = 0;
    crate::user::usermode::set_user_thread(0, 0);
    // The cwd, priority, CPU budget and the surviving descriptors stay.
    // SAFETY: CR0/CR4 were set up by usermode::init; the image is pristine.
    unsafe { cur.fpu.restore() };
    *frame = crate::user::usermode::user_frame(new.entry, new.rsp);
    0
}

/// The dispatcher: called from `syscall_entry` (usermode.rs) with the trap
/// frame on the current process's kernel stack.  `exit` never returns.
pub extern "C" fn dispatch(frame: &mut TrapFrame) {
    if crate::lib::stall::on() {
        let nr = frame.syscall_nr();
        if let Some(p) = process::current() {
            p.in_kernel = nr;
        }
        crate::lib::stall::call(nr);
        crate::lib::stall::begin();
        dispatch_call(frame);
        crate::lib::stall::end(nr);
        if let Some(p) = process::current() {
            p.in_kernel = crate::lib::stall::USER;
        }
    } else {
        dispatch_call(frame);
    }
    process::resched_on_exit();
}

fn dispatch_call(frame: &mut TrapFrame) {
    // One hardware entry, two syscall worlds (user/abi.rs): the ABI of the
    // running process picks the dispatcher.  A Linux program's numbers go
    // straight to the Linux implementations (linux/syscall.rs) -- no
    // conversion, no wrapping, no PrismOS call in between; the same
    // `syscall` stub built the same frame for either.
    if process::current().map_or(false, |p| p.abi == Abi::Linux) {
        return crate::linux::syscall::dispatch(frame);
    }
    let (a0, a1, a2) = (frame.arg(0), frame.arg(1), frame.arg(2));
    // TEMP: the ash exit(0) hunt -- every userland syscall trace.
    
    // crate::kprintln!(
    //     "[sc] pid={} nr={} a=({:#x}, {:#x}, {:#x})",
    //     process::getpid(),
    //     frame.rax,
    //     a0,
    //     a1,
    //     a2
    // );
    
    // r10 / r8 / r9 carry arguments 4..6 (the Linux order; mmap is the
    // only six-argument call so far).
    let ret: i64 = match frame.syscall_nr() {
        0 => process::exit_current(process::Outcome::Exited(a0)),
        // The process id: a thread's is its group's (phase 4.2); the
        // thread id is gettid (105).
        2 => process::tgid() as i64,
        3 => crate::hw::tick::uptime_ms() as i64,
        4 => {
            process::yield_current();
            0
        }
        5 => sysc::sys_sleep(a0),
        6 => process::setprio_current(a0),
        7 => sys_execve(frame, a0, a1, a2),
        // ---- phase 2.5 --------------------------------------------------
        8 => process::fork_current(frame),
        9 => process::wait_current(a0, a1, a2, 0),
        10 => signal::sys_kill(a0, a1),
        11 => signal::sys_signal(a0, a1),
        12 => {
            // The frame is the one pushed at delivery: restore it verbatim
            // and skip the rax overwrite below (the saved rax is the
            // interrupted syscall's return value).
            signal::sys_sigreturn(frame);
            return;
        }
        // ---- phase 2.6: the descriptor layer ----------------------------
        1 => fd::epoll::note_out(a0, fd::sys_write(a0, a1, a2)),
        13 => fd::epoll::note_in(a0, fd::sys_read(a0, a1, a2)),
        14 => fd::sys_open(a0, a1, a2),
        15 => fd::sys_close(a0),
        16 => fd::sys_lseek(a0, a1, a2),
        17 => fd::sys_dup(a0),
        18 => fd::sys_pipe(a0),
        // ---- phase 3.1: the newlib set ---------------------------------
        19 => fd::sys_stat(a0, a1),
        20 => fd::sys_fstat(a0, a1),
        21 => sysc::sys_brk(a0),
        22 => sysc::sys_mmap([a0, a1, a2, frame.arg(3), frame.arg(4), frame.arg(5)]),
        23 => sysc::sys_munmap(a0, a1),
        24 => sysc::sys_chdir(a0),
        25 => sysc::sys_getcwd(a0, a1),
        26 => fd::sys_dup2(a0, a1),
        27 => fd::sys_fcntl(a0, a1, a2),
        28 => fd::sys_getdents(a0, a1, a2),
        29 => fd::sys_ioctl(a0, a1, a2),
        30 => fd::sys_unlink(a0),
        31 => fd::sys_mkdir(a0, a1),
        32 => fd::sys_rmdir(a0),
        33 => fd::sys_rename(a0, a1),
        34 => fd::sys_link(a0, a1),
        35 => sysc::sys_uname(a0),
        // ---- phase 3.2: the mlibc prerequisites ------------------------
        36 => sysc::sys_arch_prctl(a0, a1),
        37 => futex::sys_futex([a0, a1, a2, frame.arg(3), frame.arg(4), frame.arg(5)]),
        38 => signal::sys_sigaction(a0, a1, a2),
        39 => signal::sys_sigprocmask(a0, a1, a2),
        40 => sysc::sys_mprotect(a0, a1, a2),
        41 => fd::sys_poll(a0, a1, a2),
        42 => fd::sys_select(a0, a1, a2, frame.arg(3), frame.arg(4)),
        43 => sysc::sys_clock_gettime(a0, a1),
        // ---- phase 3.3: the user-space framebuffer ---------------------
        44 => sysc::sys_fb_info(a0),
        45 => sysc::sys_fb_blit([a0, a1, a2, frame.arg(3), frame.arg(4), frame.arg(5)]),
        // ---- phase 3.3: /tmp tmpfs + the usr-merge userland ------------
        46 => fd::sys_symlink(a0, a1),
        47 => fd::sys_readlink(a0, a1, a2),
        // ---- phase 3.3: statfs, identity, time, mounts, reboot ----------
        48 => fd::sys_statfs(a0, a1),
        49 => sysc::sys_getppid(),
        50 => sysc::sys_getuid(),
        51 => sysc::sys_getgid(),
        52 => sysc::sys_umask(a0),
        53 => sysc::sys_gettimeofday(a0, a1),
        54 => sysc::sys_nanosleep(a0, a1),
        55 => crate::fs::fsys::sys_mount(a0, a1, a2, frame.arg(3)),
        56 => crate::fs::fsys::sys_umount(a0),
        57 => sysc::sys_reboot(a0),
        // ---- phase 3.3.4: sessions and process groups -------------------
        58 => fd::sys_lstat(a0, a1),
        59 => sysc::sys_setsid(),
        60 => sysc::sys_setpgid(a0, a1),
        61 => sysc::sys_getpgid(a0),
        // ---- phase 3.4: the busybox gaps --------------------------------
        62 => fd::sys_fchdir(a0),
        63 => fd::sys_fsync(a0),
        64 => fd::sys_chmod(a0, a1),
        65 => fd::sys_fchmod(a0, a1),
        66 => process::wait_current(a0, a1, a2, frame.arg(3)),
        67 => process::sys_getrusage(a0, a1),
        68 => fd::sys_utimensat(a0, a1, a2, frame.arg(3)),
        69 => sysc::sys_sethostname(a0, a1),
        70 => process::sys_setitimer(a0, a1, a2),
        71 => process::sys_getitimer(a0, a1),
        72 => signal::sys_sigtimedwait(a0, a1, a2, frame.arg(3)),
        73 => fd::sys_getrandom(a0, a1, a2),
        // ---- phase 3.5.3: identities, ownership, access -----------------
        74 => ident::sys_setuid(a0),
        75 => ident::sys_setgid(a0),
        76 => ident::sys_geteuid(),
        77 => ident::sys_getegid(),
        78 => ident::sys_setreuid(a0, a1),
        79 => ident::sys_setregid(a0, a1),
        80 => ident::sys_setresuid(a0, a1, a2),
        81 => ident::sys_setresgid(a0, a1, a2),
        82 => ident::sys_getresuid(a0, a1, a2),
        83 => ident::sys_getresgid(a0, a1, a2),
        84 => ident::sys_getgroups(a0, a1),
        85 => ident::sys_setgroups(a0, a1),
        86 => ident::sys_chown(a0, a1, a2),
        87 => ident::sys_fchown(a0, a1, a2),
        88 => ident::sys_lchown(a0, a1, a2),
        89 => ident::sys_access(a0, a1),
        // ---- AF_UNIX stream sockets (user/fd/unix.rs) -------------------
        90 => fd::inet::sys_socket(a0, a1, a2),
        91 => fd::unix::sys_socketpair(a0, a1, a2, frame.arg(3)),
        92 => fd::inet::sys_bind(a0, a1, a2),
        93 => fd::inet::sys_listen(a0, a1),
        94 => fd::epoll::note_in(a0, fd::inet::sys_accept(a0, a1, a2, frame.arg(3))),
        95 => fd::inet::sys_connect(a0, a1, a2),
        96 => fd::epoll::note_out(a0, fd::inet::sys_sendmsg(a0, a1, a2)),
        97 => fd::epoll::note_in(a0, fd::inet::sys_recvmsg(a0, a1, a2)),
        98 => fd::inet::sys_shutdown(a0, a1),
        99 => fd::inet::sys_getsockname(a0, a1, a2),
        100 => fd::inet::sys_getpeername(a0, a1, a2),
        101 => fd::inet::sys_getsockopt(a0, a1, a2, frame.arg(3), frame.arg(4)),
        102 => fd::inet::sys_setsockopt(a0, a1, a2, frame.arg(3), frame.arg(4)),
        103 => sysc::sys_sync(),
        // ---- phase 4.2: threads (user/thread_core.rs, process.rs) -------
        104 => process::clone_current(frame, a0, a1, a2, frame.arg(3), frame.arg(4)),
        105 => process::getpid() as i64,
        106 => process::exit_thread_current(),
        107 => process::set_tid_address(a0),
        108 => signal::sys_tgkill(a0, a1, a2),
        // ---- epoll (user/fd/epoll.rs) -----------------------------------
        109 => fd::epoll::sys_epoll_create1(a0),
        110 => fd::epoll::sys_epoll_ctl(a0, a1, a2, frame.arg(3)),
        111 => fd::epoll::sys_epoll_wait(a0, a1, a2, frame.arg(3)),
        // ---- signals, the Xorg step: the alternate stack -----------------
        112 => signal::sys_sigaltstack(a0, a1, frame.sp()),
        // ---- shared memory, the Xorg step (phase 2.2) --------------------
        113 => fd::sys_ftruncate(a0, a1),
        114 => fd::sys_truncate(a0, a1),
        115 => fd::sys_fallocate(a0, a1, a2, frame.arg(3)),
        116 => fd::sys_memfd_create(a0, a1),
        // ---- limits, locking, CPU affinity: the Xorg step (phase 2.4) -----
        117 => sysc::sys_getrlimit(a0, a1),
        118 => sysc::sys_setrlimit(a0, a1),
        119 => sysc::sys_prlimit64(a0, a1, a2, frame.arg(3)),
        120 => sysc::sys_mlock(a0, a1),
        121 => sysc::sys_munlock(a0, a1),
        122 => sysc::sys_sched_getaffinity(a0, a1, a2),
        123 => sysc::sys_sched_setaffinity(a0, a1, a2),
        // ---- eventfd and epoll_pwait: the Xorg step (phase 2.4) -----------
        124 => fd::eventfd::sys_eventfd2(a0, a1),
        125 => fd::epoll::sys_epoll_pwait(a0, a1, a2, frame.arg(3), frame.arg(4), frame.arg(5)),
        // ---- timerfd: the Xorg step (phase 2.3) ----------------------------
        126 => fd::timerfd::sys_timerfd_create(a0, a1),
        127 => fd::timerfd::sys_timerfd_settime(a0, a1, a2, frame.arg(3)),
        128 => fd::timerfd::sys_timerfd_gettime(a0, a1),
        // ---- signalfd: the last descriptor of phase 2.3 --------------------
        129 => fd::signalfd::sys_signalfd4(a0, a1, a2, frame.arg(3)),
        // ---- the *at() family (user/fd/at.rs) ---------------------------
        130 => fd::sys_openat(a0, a1, a2, frame.arg(3)),
        131 => fd::at::sys_fstatat(a0, a1, a2, frame.arg(3)),
        132 => fd::at::sys_mkdirat(a0, a1, a2),
        133 => fd::at::sys_unlinkat(a0, a1, a2),
        134 => fd::at::sys_readlinkat(a0, a1, a2, frame.arg(3)),
        135 => fd::at::sys_renameat(a0, a1, a2, frame.arg(3)),
        136 => fd::at::sys_symlinkat(a0, a1, a2),
        137 => fd::at::sys_linkat(a0, a1, a2, frame.arg(3), frame.arg(4)),
        138 => fd::at::sys_faccessat(a0, a1, a2, frame.arg(3)),
        139 => fd::at::sys_fchmodat(a0, a1, a2, frame.arg(3)),
        140 => fd::at::sys_fchownat(a0, a1, a2, frame.arg(3), frame.arg(4)),
        // ---- System V shared memory, for MIT-SHM (user/shm.rs) -----------
        141 => crate::user::shm::sys_shmget(a0, a1, a2),
        142 => crate::user::shm::sys_shmat(a0, a1, a2),
        143 => crate::user::shm::sys_shmdt(a0),
        144 => crate::user::shm::sys_shmctl(a0, a1, a2),
        // pselect: select with the blocked mask swapped for the call (phase 4.4: readline's rl_getc)
        145 => fd::sys_pselect(a0, a1, a2, frame.arg(3), frame.arg(4), frame.arg(5)),
        // getsid: xterm records its session in ut_session (the pty path)
        146 => sysc::sys_getsid(a0),
        // ---- the mlibc gaps: positional I/O, locks, FIFOs ---------------
        147 => fd::pos::sys_pread(a0, a1, a2, frame.arg(3)),
        148 => fd::pos::sys_pwrite(a0, a1, a2, frame.arg(3)),
        149 => fd::pos::sys_fstatfs(a0, a1),
        150 => fd::pos::sys_flock(a0, a1),
        151 => fd::fifo::sys_mknodat(a0, a1, a2, frame.arg(3)),
        // ---- the mlibc gaps: signals, processes, memory, time -----------
        152 => signal::sys_sigsuspend(a0),
        153 => signal::sys_sigpending(a0),
        154 => signal::sys_sigqueue(a0, a1, a2),
        155 => process::sys_setpriority(a0, a1, a2),
        156 => process::sys_getpriority(a0, a1),
        157 => process::sys_waitid(a0, a1, a2, frame.arg(3)),
        158 => sysc::sys_chroot(a0),
        159 => sysc::sys_clock_settime(a0, a1),
        160 => crate::user::ptimer::sys_timer_create(a0, a1, a2),
        161 => crate::user::ptimer::sys_timer_settime(a0, a1, a2, frame.arg(3)),
        162 => crate::user::ptimer::sys_timer_gettime(a0, a1),
        163 => crate::user::ptimer::sys_timer_delete(a0),
        164 => crate::user::ptimer::sys_timer_getoverrun(a0),
        165 => sysc::sys_msync(a0, a1, a2),
        166 => sysc::sys_mremap(a0, a1, a2, frame.arg(3), frame.arg(4)),
        167 => fd::inotify::sys_inotify_init1(a0),
        168 => fd::inotify::sys_inotify_add_watch(a0, a1, a2),
        169 => fd::inotify::sys_inotify_rm_watch(a0, a1),
        170 => crate::kmod::sys_init_module(a0, a1, a2),
        171 => crate::kmod::sys_delete_module(a0, a1),
        _ => -ENOSYS,
    };
    frame.set_ret(ret as u64);
    // A pending signal is delivered between the syscall's return value and
    // the drop into ring 3 (phase 2.5).  After a successful execve there is
    // never anything pending (handlers were reset); after a fork the child
    // starts with an empty mask too.
    signal::deliver(frame);
    // A user program can never reach non-canonical code addresses, so
    // `sysretq` is safe by construction; nothing else to check.
}
