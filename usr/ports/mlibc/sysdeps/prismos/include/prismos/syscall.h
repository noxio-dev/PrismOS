#ifndef _PRISMOS_SYSCALL_H
#define _PRISMOS_SYSCALL_H

#include <stddef.h>
#include <stdint.h>

/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * PrismOS syscall numbers and the raw call convention (phase 3.2, step 2):
 * rax = number, rdi / rsi / rdx / r10 / r8 / r9 = arguments 1..6 (the
 * x86-64 Linux register order the kernel's dispatcher reads), result in
 * rax -- a value in [-4096, -1] is -errno, anything else is the answer.
 * The list mirrors sys/kern/src/user/syscall.rs exactly.
 */

#ifdef __cplusplus
extern "C" {
#endif

enum {
        PRISM_SYS_EXIT = 0,          /* exit(status) [noreturn] */
        PRISM_SYS_WRITE = 1,         /* write(fd, buf, len) */
        PRISM_SYS_GETPID = 2,        /* getpid() */
        PRISM_SYS_UPTIME_MS = 3,     /* uptime_ms() */
        PRISM_SYS_YIELD = 4,         /* yield() */
        PRISM_SYS_SLEEP = 5,         /* sleep(ms) */
        PRISM_SYS_SETPRIO = 6,       /* setprio(level) */
        PRISM_SYS_EXECVE = 7,        /* execve(path, argv, envp) */
        PRISM_SYS_FORK = 8,          /* fork() */
        PRISM_SYS_WAIT = 9,          /* wait(pid, &status, flags) */
        PRISM_SYS_KILL = 10,         /* kill(pid, sig) */
        PRISM_SYS_SIGNAL = 11,       /* signal(sig, handler) -- plain wrapper */
        PRISM_SYS_SIGRETURN = 12,    /* sigreturn() [restorer only] */
        PRISM_SYS_READ = 13,         /* read(fd, buf, len) */
        PRISM_SYS_OPEN = 14,         /* open(path, flags, mode) -- mode tagged, see open_mode() in sysdeps.cpp */
        PRISM_SYS_CLOSE = 15,        /* close(fd) */
        PRISM_SYS_LSEEK = 16,        /* lseek(fd, off, whence) */
        PRISM_SYS_DUP = 17,          /* dup(fd) */
        PRISM_SYS_PIPE = 18,         /* pipe(&fds[2]) */
        PRISM_SYS_STAT = 19,         /* stat(path, &statbuf) */
        PRISM_SYS_FSTAT = 20,        /* fstat(fd, &statbuf) */
        PRISM_SYS_BRK = 21,          /* brk(addr) */
        PRISM_SYS_MMAP = 22,         /* mmap(addr, len, prot, flags, fd, off) */
        PRISM_SYS_MUNMAP = 23,       /* munmap(addr, len) */
        PRISM_SYS_CHDIR = 24,        /* chdir(path) */
        PRISM_SYS_GETCWD = 25,       /* getcwd(buf, size) */
        PRISM_SYS_DUP2 = 26,         /* dup2(oldfd, newfd) */
        PRISM_SYS_FCNTL = 27,        /* fcntl(fd, cmd, arg) */
        PRISM_SYS_GETDENTS = 28,     /* getdents(fd, buf, len) */
        PRISM_SYS_IOCTL = 29,        /* ioctl(fd, req, arg) */
        PRISM_SYS_UNLINK = 30,       /* unlink(path) */
        PRISM_SYS_MKDIR = 31,        /* mkdir(path, mode) */
        PRISM_SYS_RMDIR = 32,        /* rmdir(path) */
        PRISM_SYS_RENAME = 33,       /* rename(old, new) */
        PRISM_SYS_LINK = 34,         /* link(old, new) */
        PRISM_SYS_UNAME = 35,        /* uname(&utsname) */
        PRISM_SYS_ARCH_PRCTL = 36,   /* arch_prctl(code, addr) -- TLS */
        PRISM_SYS_FUTEX = 37,        /* futex(addr, op, val, ts, addr2, val3) */
        PRISM_SYS_SIGACTION = 38,    /* sigaction(sig, &act, &oldact) */
        PRISM_SYS_SIGPROCMASK = 39,  /* sigprocmask(how, &set, &oldset) */
        PRISM_SYS_MPROTECT = 40,     /* mprotect(addr, len, prot) */
        PRISM_SYS_POLL = 41,         /* poll(&pollfd[], nfds, timeout_ms) */
        PRISM_SYS_SELECT = 42,       /* select(nfds, r, w, e, &timeval) */
        PRISM_SYS_CLOCK_GETTIME = 43, /* clock_gettime(clk, &ts) */
        PRISM_SYS_FB_INFO = 44,      /* fb_info(&info) -- raw (prism_raw.h) */
        PRISM_SYS_FB_BLIT = 45,      /* fb_blit(x, y, w, h, buf, stride) */
        PRISM_SYS_SYMLINK = 46,      /* symlink(target, linkpath) */
        PRISM_SYS_READLINK = 47,     /* readlink(path, buf, bufsz) */
        PRISM_SYS_STATFS = 48,       /* statfs(path, &statfsbuf) -- phase 3.3 */
        PRISM_SYS_GETPPID = 49,      /* getppid() */
        PRISM_SYS_GETUID = 50,       /* getuid() -- the fixed root */
        PRISM_SYS_GETGID = 51,       /* getgid() */
        PRISM_SYS_UMASK = 52,        /* umask(mask) -> the old one */
        PRISM_SYS_GETTIMEOFDAY = 53, /* gettimeofday(&tv, tz) */
        PRISM_SYS_NANOSLEEP = 54,    /* nanosleep(&req, &rem) */
        PRISM_SYS_MOUNT = 55,        /* mount(src, tgt, type, flags) */
        PRISM_SYS_UMOUNT = 56,       /* umount(tgt) */
        PRISM_SYS_REBOOT = 57,       /* reboot(cmd) [noreturn] */
        PRISM_SYS_LSTAT = 58,       /* lstat(path, &statbuf) -- phase 3.3.4 */
        PRISM_SYS_SETSID = 59,      /* setsid() -> the new sid */
        PRISM_SYS_SETPGID = 60,     /* setpgid(pid, pgid) */
        PRISM_SYS_GETPGID = 61,     /* getpgid(pid) -- 0 = the caller */
        /* Phase 3.4 -- the BusyBox step, the gaps the port revealed. */
        PRISM_SYS_FCHDIR = 62,      /* fchdir(fd) -- the open directory */
        PRISM_SYS_FSYNC = 63,       /* fsync(fd) -- flush the mount */
        PRISM_SYS_CHMOD = 64,       /* chmod(path, mode) */
        PRISM_SYS_FCHMOD = 65,      /* fchmod(fd, mode) */
        PRISM_SYS_WAIT4 = 66,       /* wait4(pid, &status, flags, &rusage) */
        PRISM_SYS_GETRUSAGE = 67,   /* getrusage(who, &rusage) */
        PRISM_SYS_UTIMENSAT = 68,   /* utimensat(dirfd, path, &times[2], flags) */
        PRISM_SYS_SETHOSTNAME = 69, /* sethostname(name, len) -- uname's nodename */
        PRISM_SYS_SETITIMER = 70,   /* setitimer(which, &new, &old) -- ITIMER_REAL only */
        PRISM_SYS_GETITIMER = 71,   /* getitimer(which, &cur) */
        /* Phase 3.5: randomness and identities (kernel user/ident.rs). */
        PRISM_SYS_GETRANDOM = 73,    /* getrandom(buf, len, flags) */
        PRISM_SYS_SETUID = 74,
        PRISM_SYS_SETGID = 75,
        PRISM_SYS_GETEUID = 76,
        PRISM_SYS_GETEGID = 77,
        PRISM_SYS_SETREUID = 78,
        PRISM_SYS_SETREGID = 79,
        PRISM_SYS_SETRESUID = 80,
        PRISM_SYS_SETRESGID = 81,
        PRISM_SYS_GETRESUID = 82,
        PRISM_SYS_GETRESGID = 83,
        PRISM_SYS_GETGROUPS = 84,
        PRISM_SYS_SETGROUPS = 85,
        PRISM_SYS_CHOWN = 86,
        PRISM_SYS_FCHOWN = 87,
        PRISM_SYS_LCHOWN = 88,
        PRISM_SYS_ACCESS = 89,       /* access(path, mode): the real ids */

        /* AF_UNIX stream sockets (user/fd/unix.rs) */
        PRISM_SYS_SOCKET = 90,       /* socket(domain, type, protocol) */
        PRISM_SYS_SOCKETPAIR = 91,   /* socketpair(domain, type, protocol, &sv[2]) */
        PRISM_SYS_BIND = 92,         /* bind(fd, addr, len) */
        PRISM_SYS_LISTEN = 93,       /* listen(fd, backlog) */
        PRISM_SYS_ACCEPT4 = 94,      /* accept4(fd, addr, &len, flags) */
        PRISM_SYS_CONNECT = 95,      /* connect(fd, addr, len) */
        PRISM_SYS_SENDMSG = 96,      /* sendmsg(fd, msghdr, flags) */
        PRISM_SYS_RECVMSG = 97,      /* recvmsg(fd, msghdr, flags) */
        PRISM_SYS_SHUTDOWN = 98,     /* shutdown(fd, how) */
        PRISM_SYS_GETSOCKNAME = 99,  /* getsockname(fd, addr, &len) */
        PRISM_SYS_GETPEERNAME = 100, /* getpeername(fd, addr, &len) */
        PRISM_SYS_GETSOCKOPT = 101,  /* getsockopt(fd, level, name, val, &len) */
        PRISM_SYS_SETSOCKOPT = 102,  /* setsockopt(fd, level, name, val, len) */
        PRISM_SYS_SYNC = 103,        /* sync() */
        /* phase 4.2: threads (sys/kern/src/user/thread_core.rs) */
        PRISM_SYS_CLONE = 104,       /* clone(flags, stack, ptid, ctid, tls) -- thread form only */
        PRISM_SYS_GETTID = 105,      /* gettid() */
        PRISM_SYS_THREAD_EXIT = 106, /* thread_exit() [noreturn] -- ends the caller, exit() the group */
        PRISM_SYS_SET_TID_ADDRESS = 107, /* set_tid_address(addr) */
        PRISM_SYS_TGKILL = 108,      /* tgkill(tgid, tid, sig) */
        /* epoll (sys/kern/src/user/fd/epoll.rs) */
        PRISM_SYS_EPOLL_CREATE1 = 109, /* epoll_create1(flags) */
        PRISM_SYS_EPOLL_CTL = 110,   /* epoll_ctl(epfd, op, fd, &event) */
        PRISM_SYS_EPOLL_WAIT = 111,  /* epoll_wait(epfd, &events, max, timeout_ms) */
        /* signals, the Xorg step (sys/kern/src/user/signal.rs) */
        PRISM_SYS_SIGALTSTACK = 112, /* sigaltstack(&ss, &old_ss) -- Linux's stack_t */
        /* shared memory, the Xorg step (kernel user/fd.rs, MAP_SHARED in sysc.rs) */
        PRISM_SYS_FTRUNCATE = 113,   /* ftruncate(fd, length) */
        PRISM_SYS_TRUNCATE = 114,    /* truncate(path, length) */
        PRISM_SYS_FALLOCATE = 115,   /* fallocate(fd, mode, offset, len) -- plain and KEEP_SIZE only */
        PRISM_SYS_MEMFD_CREATE = 116, /* memfd_create(name, flags) -- a /dev/shm file, anonymous */
        /* limits, locking, CPU affinity (kernel user/sysc.rs, table in user/rlimit_core.rs) */
        PRISM_SYS_GETRLIMIT = 117,   /* getrlimit(resource, &rlim) */
        PRISM_SYS_SETRLIMIT = 118,   /* setrlimit(resource, &rlim) */
        PRISM_SYS_PRLIMIT64 = 119,   /* prlimit64(pid, resource, &new, &old) -- own pid or 0 only */
        PRISM_SYS_MLOCK = 120,       /* mlock(addr, len) -- a range check, there is no swap */
        PRISM_SYS_MUNLOCK = 121,     /* munlock(addr, len) */
        PRISM_SYS_SCHED_GETAFFINITY = 122, /* sched_getaffinity(pid, len, &mask) -- returns bytes written */
        PRISM_SYS_SCHED_SETAFFINITY = 123, /* sched_setaffinity(pid, len, &mask) */
        PRISM_SYS_EVENTFD2 = 124,    /* eventfd2(initval, flags) */
        PRISM_SYS_EPOLL_PWAIT = 125, /* epoll_pwait(epfd, ev, max, timeout, sigmask, sigsetsize) */
        PRISM_SYS_TIMERFD_CREATE = 126,  /* timerfd_create(clockid, flags) */
        PRISM_SYS_TIMERFD_SETTIME = 127, /* timerfd_settime(fd, flags, &new, &old) -- 4th arg in r10 */
        PRISM_SYS_TIMERFD_GETTIME = 128, /* timerfd_gettime(fd, &cur) */
        PRISM_SYS_SIGNALFD4 = 129,       /* signalfd4(fd, &mask, 8, flags) -- 4th arg in r10 */

        /* the *at() family: a relative path starts at dirfd (AT_FDCWD = -100) */
        PRISM_SYS_OPENAT = 130,      /* openat(dirfd, path, flags, mode) -- 4th arg in r10, as open */
        PRISM_SYS_FSTATAT = 131,     /* fstatat(dirfd, path, buf, flags) -- 4th arg in r10 */
        PRISM_SYS_MKDIRAT = 132,     /* mkdirat(dirfd, path, mode) */
        PRISM_SYS_UNLINKAT = 133,    /* unlinkat(dirfd, path, flags) */
        PRISM_SYS_READLINKAT = 134,  /* readlinkat(dirfd, path, buf, size) -- 4th arg in r10 */
        PRISM_SYS_RENAMEAT = 135,    /* renameat(olddirfd, old, newdirfd, new) -- 4th arg in r10 */
        PRISM_SYS_SYMLINKAT = 136,   /* symlinkat(target, newdirfd, linkpath) */
        PRISM_SYS_LINKAT = 137,      /* linkat(olddirfd, old, newdirfd, new, flags) -- r10, r8 */
        PRISM_SYS_FACCESSAT = 138,   /* faccessat(dirfd, path, mode, flags) -- 4th arg in r10 */
        PRISM_SYS_FCHMODAT = 139,    /* fchmodat(dirfd, path, mode, flags) -- 4th arg in r10 */
        PRISM_SYS_FCHOWNAT = 140,    /* fchownat(dirfd, path, uid, gid, flags) -- r10, r8 */
        PRISM_SYS_SHMGET = 141,      /* shmget(key, size, flg) -- System V shared memory */
        PRISM_SYS_SHMAT = 142,       /* shmat(id, addr, flg) -> the mapping's address */
        PRISM_SYS_SHMDT = 143,       /* shmdt(addr) */
        PRISM_SYS_SHMCTL = 144,      /* shmctl(id, cmd, buf) */
        PRISM_SYS_PSELECT = 145,     /* pselect(nfds, r, w, e, &timeval, &sigmask) -- 4th..6th in r10, r8, r9; NULL mask = select */
        PRISM_SYS_GETSID = 146,      /* getsid(pid) -- 0 = the caller */
        /* the mlibc gaps (generic/extra.cpp) */
        PRISM_SYS_PREAD = 147,       /* pread(fd, buf, len, off) -- files only */
        PRISM_SYS_PWRITE = 148,      /* pwrite(fd, buf, len, off) */
        PRISM_SYS_FSTATFS = 149,     /* fstatfs(fd, buf) */
        PRISM_SYS_FLOCK = 150,       /* flock(fd, op) */
        PRISM_SYS_MKNODAT = 151,     /* mknodat(dirfd, path, mode, dev) -- FIFOs and files */
        PRISM_SYS_SIGSUSPEND = 152,  /* sigsuspend(&mask), kernel bit order */
        PRISM_SYS_SIGPENDING = 153,  /* sigpending(&mask), kernel bit order */
        PRISM_SYS_SIGQUEUE = 154,    /* sigqueue(pid, sig, value) */
        PRISM_SYS_SETPRIORITY = 155, /* setpriority(which, who, nice) */
        PRISM_SYS_GETPRIORITY = 156, /* getpriority(which, who) -> 20 - nice */
        PRISM_SYS_WAITID = 157,      /* waitid(idtype, id, &siginfo, options) */
        PRISM_SYS_CHROOT = 158,      /* chroot(path) */
        PRISM_SYS_CLOCK_SETTIME = 159, /* clock_settime(clock, &ts) -- REALTIME */
        PRISM_SYS_TIMER_CREATE = 160, /* timer_create(clock, &{value, notify, signo, tid}, &id) */
        PRISM_SYS_TIMER_SETTIME = 161, /* timer_settime(id, flags, &new, &old) */
        PRISM_SYS_TIMER_GETTIME = 162, /* timer_gettime(id, &spec) */
        PRISM_SYS_TIMER_DELETE = 163, /* timer_delete(id) */
        PRISM_SYS_TIMER_GETOVERRUN = 164, /* timer_getoverrun(id) */
        PRISM_SYS_MSYNC = 165,       /* msync(addr, len, flags) */
        PRISM_SYS_MREMAP = 166,      /* mremap(old, old_len, new_len, flags, new_addr) */
        PRISM_SYS_INOTIFY_INIT1 = 167, /* inotify_init1(flags) */
        PRISM_SYS_INOTIFY_ADD_WATCH = 168, /* inotify_add_watch(fd, path, mask) */
        PRISM_SYS_INOTIFY_RM_WATCH = 169, /* inotify_rm_watch(fd, wd) */
};

/* arch_prctl() codes -- the Linux x86-64 values the kernel expects. */
#define PRISM_ARCH_SET_GS 0x1001
#define PRISM_ARCH_SET_FS 0x1002
#define PRISM_ARCH_GET_FS 0x1003
#define PRISM_ARCH_GET_GS 0x1004

/* futex() operations -- the Linux values the kernel implements. */
#define PRISM_FUTEX_WAIT 0
#define PRISM_FUTEX_WAKE 1
#define PRISM_FUTEX_REQUEUE 3
#define PRISM_FUTEX_CMP_REQUEUE 4
#define PRISM_FUTEX_WAIT_BITSET 9
#define PRISM_FUTEX_WAKE_BITSET 10

/* The raw stubs, implemented in generic/syscall.cpp.  They return the raw
 * kernel answer (possibly -errno); __do_syscall_ret turns an error answer
 * into errno + -1, the way a plain syscall() helper behaves. */
typedef long prism_sc_word_t;

prism_sc_word_t __do_syscall0(long sc);
prism_sc_word_t __do_syscall1(long sc, prism_sc_word_t arg1);
prism_sc_word_t __do_syscall2(long sc, prism_sc_word_t arg1, prism_sc_word_t arg2);
prism_sc_word_t __do_syscall3(long sc, prism_sc_word_t arg1, prism_sc_word_t arg2,
                prism_sc_word_t arg3);
prism_sc_word_t __do_syscall4(long sc, prism_sc_word_t arg1, prism_sc_word_t arg2,
                prism_sc_word_t arg3, prism_sc_word_t arg4);
prism_sc_word_t __do_syscall5(long sc, prism_sc_word_t arg1, prism_sc_word_t arg2,
                prism_sc_word_t arg3, prism_sc_word_t arg4, prism_sc_word_t arg5);
prism_sc_word_t __do_syscall6(long sc, prism_sc_word_t arg1, prism_sc_word_t arg2,
                prism_sc_word_t arg3, prism_sc_word_t arg4, prism_sc_word_t arg5,
                prism_sc_word_t arg6);
long __do_syscall_ret(unsigned long ret);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* _PRISMOS_SYSCALL_H */
