#include <errno.h>
#include <limits.h>
#include <mlibc-config.h>
#include <string.h>

#include <abi-bits/access.h>
#include <abi-bits/fd_set.h>
#include <abi-bits/fcntl.h>
#include <abi-bits/ioctls.h>
#include <abi-bits/resource.h>
#include <abi-bits/stat.h>
#include <abi-bits/vm-flags.h>

#include <bits/ansi/timespec.h>
#include <bits/ensure.h>
#include <bits/timeval.h>
#include <bits/winsize.h>

#include <mlibc/all-sysdeps.hpp>
#include <prismos/syscall.h>

#include <poll.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/epoll.h>
#include <sys/resource.h>
#include <sys/shm.h>
#include <sys/sysinfo.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <sys/statfs.h>
#include <sys/statvfs.h>
#include <termios.h>

/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * The PrismOS sysdeps (phase 3.2, step 2): every mlibc tag the kernel has
 * a syscall for, spoken through the raw convention of generic/syscall.cpp.
 * Everything else -- datagram sockets, *at() beyond AT_FDCWD -- is
 * deliberately absent from the tag list (include/mlibc/sysdeps.hpp), so
 * mlibc's generic layer answers ENOSYS: what the kernel lacks stays
 * ENOSYS, the port's contract.  (Phase 3.4 -- the busybox step -- moved
 * fchdir / fsync / the chmod pair / utimensat / rusage / the mount pair /
 * statfs from that "lacks" column to the served one; fchmodat and the
 * other *at() names stay.)
 *
 * Kernel-side references: sys/kern/src/user/{syscall,fd,sysc,signal,
 * futex,process}.rs.  Layout notes worth remembering while reading:
 *   * struct stat is the x86-64 Linux one (144 bytes) the kernel fills;
 *   * the sigaction the kernel exchanges is four u64 words -- handler,
 *     flags, restorer, 8-byte mask -- exactly this port's ksigaction;
 *   * sigprocmask exchanges the low 8 bytes of a sigset_t;
 *   * select takes a struct timeval, poll a millisecond timeout;
 *   * open()'s mode carries a tag in its upper half (open_mode below), and
 *     the O_* values are the kernel's own (this port's abi-bits/fcntl.h).
 */

namespace {

using sc_word_t = prism_sc_word_t;

/* The kernel answers -errno in rax; anything in [-4096, -1] is an error. */
inline int sc_error(sc_word_t ret) {
        auto v = static_cast<unsigned long>(ret);
        if(v > -4096UL)
                return -static_cast<long>(v);
        return 0;
}

/* Argument adapters: every word a syscall takes is either an integer or a
 * pointer; the C++ template below needs one conversion per shape. */
inline sc_word_t scw(int x) { return x; }
inline sc_word_t scw(unsigned int x) { return x; }
inline sc_word_t scw(long x) { return x; }
inline sc_word_t scw(unsigned long x) { return x; }
inline sc_word_t scw(const void *x) { return reinterpret_cast<sc_word_t>(x); }

/* One variadic front end for __do_syscallN.  Shorter calls simply see
 * zero-padded r10 / r8 / r9 -- registers the kernel reads only for the
 * six-argument ones (mmap, futex, select). */
template<typename... T>
sc_word_t sys(long nr, T... args) {
        sc_word_t words[] = {scw(args)..., 0, 0, 0, 0, 0, 0};
        return __do_syscall6(nr, words[0], words[1], words[2], words[3], words[4], words[5]);
}

/* The SA_RESTORER half of the signal contract: the restorer mlibc plants
 * in every action (x86_64/signal.S) -- it makes the sigreturn syscall (12)
 * when a handler returns.  Hidden on purpose: the address is planted as
 * data in the kernel's sigaction word, and a default-visibility reference
 * would go through the GOT -- ld.so's self-relocator (relocateSelf)
 * accepts R_X86_64_RELATIVE and nothing else, and a GLOB_DAT carries a
 * symbol.  (The linux port instead compiles the whole Sigaction wrapper
 * out of the rtld; that breaks the static archive's member pull -- the
 * libc's own twin would come in for Sigaction and collide -- so the port
 * keeps the wrapper everywhere and hides the reference instead.) */
extern "C" void __mlibc_signal_restore(void) __attribute__((visibility("hidden")));

/* The four-u64 sigaction the kernel copies in and out (user/signal.rs). */
struct ksigaction {
        uint64_t handler;
        uint64_t flags;
        uint64_t restorer;
        uint64_t mask;
};

/* Signal-mask convention: mlibc (like Linux) keeps signal N in bit N-1 of a
 * sigset_t; the kernel keeps it in bit N.  Every mask crossing the syscall
 * boundary is shifted -- without it init's blocked SIGCHLD (bit 16) was the
 * kernel's SIGSTKFLT and sigtimedwait never saw a child die. */
inline uint64_t mask_to_kernel(uint64_t m) { return m << 1; }
inline uint64_t mask_from_kernel(uint64_t m) { return m >> 1; }

/* open()'s mode: "MODE" in the upper half tells the kernel that there is one
 * (callers of the raw system call may leave garbage in the register). */
inline unsigned long open_mode(mode_t mode) { return 0x4D4F444500000000UL | (mode & 07777); }

/* "/dev/pts/<index>" into `out`; answers the length (without the NUL), or
 * -1 when it does not fit.  Hand-formatted: the sysdep layer avoids stdio. */
int format_pts_name(char *out, size_t cap, int index) {
        static const char prefix[] = "/dev/pts/";
        char digits[16];
        int nd = 0;
        unsigned v = index < 0 ? 0u : static_cast<unsigned>(index);
        do {
                digits[nd++] = static_cast<char>('0' + v % 10);
                v /= 10;
        } while(v);
        size_t need = sizeof(prefix) - 1 + static_cast<size_t>(nd);
        if(need + 1 > cap)
                return -1;
        size_t p = 0;
        for(size_t i = 0; i + 1 < sizeof(prefix); i++)
                out[p++] = prefix[i];
        while(nd > 0)
                out[p++] = digits[--nd];
        out[p] = '\0';
        return static_cast<int>(p);
}

/* The kernel's sigprocmask exchanges the low 8 bytes of the sigset_t. */
int prism_sigmask(int how, const sigset_t *__restrict set,
                sigset_t *__restrict retrieve) {
        uint64_t kset = 0;
        if(set)
                memcpy(&kset, set, sizeof(kset));
        kset = mask_to_kernel(kset);
        uint64_t kold = 0;
        auto ret = sys(PRISM_SYS_SIGPROCMASK, how, set ? &kset : nullptr,
                        retrieve ? &kold : nullptr);
        if(int e = sc_error(ret); e)
                return e;
        if(retrieve) {
                kold = mask_from_kernel(kold);
                memset(retrieve, 0, sizeof(*retrieve));
                memcpy(retrieve, &kold, sizeof(kold));
        }
        return 0;
}

} // namespace

namespace mlibc {

void Sysdeps<LibcLog>::operator()(const char *message) {
        size_t len = strlen(message);
        ssize_t unused;
        sysdep<Write>(2, message, len, &unused);
}

[[noreturn]] void Sysdeps<LibcPanic>::operator()() {
        sysdep<LibcLog>("mlibc: panic");
        sysdep<Exit>(-1);
        __builtin_trap();
}

// ---------------------------------------------------------------- ansi core

[[noreturn]] void Sysdeps<Exit>::operator()(int status) {
        sys(PRISM_SYS_EXIT, status);
        __builtin_trap();
}

int Sysdeps<Read>::operator()(int fd, void *buf, size_t count, ssize_t *bytes_read) {
        auto ret = sys(PRISM_SYS_READ, fd, buf, count);
        if(int e = sc_error(ret); e)
                return e;
        *bytes_read = static_cast<ssize_t>(ret);
        return 0;
}

int Sysdeps<Write>::operator()(int fd, const void *buf, size_t count, ssize_t *bytes_written) {
        auto ret = sys(PRISM_SYS_WRITE, fd, buf, count);
        if(int e = sc_error(ret); e)
                return e;
        *bytes_written = static_cast<ssize_t>(ret);
        return 0;
}

int Sysdeps<Writev>::operator()(int fd, const struct iovec *iovs, int iovc, ssize_t *bytes_written) {
        /* No kernel writev: one write per iovec.  No allocation, so it is
         * safe from signal handlers.  A short write or an error after some
         * bytes went out stops the loop and reports what was written. */
        ssize_t total = 0;
        for(int i = 0; i < iovc; i++) {
                if(!iovs[i].iov_len)
                        continue;
                if(iovs[i].iov_len > static_cast<size_t>(SSIZE_MAX - total))
                        return total ? 0 : EINVAL;
                auto ret = sys(PRISM_SYS_WRITE, fd, iovs[i].iov_base, iovs[i].iov_len);
                if(int e = sc_error(ret); e) {
                        if(total)
                                break;
                        return e;
                }
                total += static_cast<ssize_t>(ret);
                if(static_cast<size_t>(ret) < iovs[i].iov_len)
                        break;
        }
        *bytes_written = total;
        return 0;
}

int Sysdeps<Open>::operator()(const char *pathname, int flags, mode_t mode, int *fd) {
        /* The O_* bits here are already the kernel's own values. */
        auto ret = sys(PRISM_SYS_OPEN, pathname, flags, open_mode(mode));
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Close>::operator()(int fd) {
        auto ret = sys(PRISM_SYS_CLOSE, fd);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Seek>::operator()(int fd, off_t offset, int whence, off_t *new_offset) {
        auto ret = sys(PRISM_SYS_LSEEK, fd, offset, whence);
        if(int e = sc_error(ret); e)
                return e;
        *new_offset = static_cast<off_t>(ret);
        return 0;
}

// ------------------------------------------------------------- the vm tags

int Sysdeps<VmMap>::operator()(void *hint, size_t size, int prot, int flags,
                int fd, off_t offset, void **window) {
        if(offset % 4096)
                return EINVAL;
        if(size >= PTRDIFF_MAX)
                return ENOMEM;
        auto ret = sys(PRISM_SYS_MMAP, hint, size, prot, flags, fd, offset);
        if(int e = sc_error(ret); e)
                return e;
        *window = reinterpret_cast<void *>(static_cast<uintptr_t>(ret));
        return 0;
}

int Sysdeps<VmUnmap>::operator()(void *pointer, size_t size) {
        auto ret = sys(PRISM_SYS_MUNMAP, pointer, size);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<VmProtect>::operator()(void *pointer, size_t size, int prot) {
        auto ret = sys(PRISM_SYS_MPROTECT, pointer, size, prot);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<AnonAllocate>::operator()(size_t size, void **pointer) {
        return sysdep<VmMap>(nullptr, size, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS, -1, 0, pointer);
}

int Sysdeps<AnonFree>::operator()(void *pointer, size_t size) {
        return sysdep<VmUnmap>(pointer, size);
}

// -------------------------------------------------------------------- time

int Sysdeps<ClockGet>::operator()(int clock, time_t *secs, long *nanos) {
        struct timespec tp = {};
        auto ret = sys(PRISM_SYS_CLOCK_GETTIME, clock, &tp);
        if(int e = sc_error(ret); e)
                return e;
        *secs = tp.tv_sec;
        *nanos = tp.tv_nsec;
        return 0;
}

/* clock_getres(): the kernel answers the same clock ids as clock_gettime
 * (sys_clock_gettime, sys/kern/src/user/sysc.rs) and its resolution is a
 * static property, so it needs no syscall of its own: the realtime and
 * monotonic clocks are the calibrated TSC / HPET / tick counter -- all
 * reported to the nanosecond -- while the two CPUTIME clocks are charged in
 * scheduler ticks (100 Hz, so 10 ms).  -EINVAL for a clock the kernel does
 * not keep, exactly like sys_clock_gettime. */
int Sysdeps<ClockGetres>::operator()(int clock, time_t *secs, long *nanos) {
        long n;
        switch(clock) {
        case 0: /* CLOCK_REALTIME (+ its COARSE alias) */
        case 1: /* CLOCK_MONOTONIC (+ RAW / COARSE / BOOTTIME) */
        case 4:
        case 5:
        case 6:
        case 7:
                n = 1;
                break;
        case 2: /* CLOCK_PROCESS_CPUTIME_ID */
        case 3: /* CLOCK_THREAD_CPUTIME_ID */
                n = 10'000'000; /* hw::pit::TICK_NS (HZ = 100) */
                break;
        default:
                return EINVAL;
        }
        *secs = 0;
        *nanos = n;
        return 0;
}

/* pthread_setname_np(): the name is only a debugging aid (Xorg names its
 * InputThread).  The kernel keeps no per-thread name, so accept and ignore it. */
int Sysdeps<ThreadSetname>::operator()(void *tcb, const char *name) {
        (void)tcb;
        (void)name;
        return 0;
}

/* getentropy(): the kernel's getrandom (syscall 73).  Requests are served in
 * chunks of at most 256 bytes, the getentropy(3) contract. */
int Sysdeps<GetEntropy>::operator()(void *buffer, size_t length) {
        auto *p = static_cast<unsigned char *>(buffer);
        while(length) {
                size_t n = length > 256 ? 256 : length;
                auto ret = sys(PRISM_SYS_GETRANDOM, p, n, 0);
                if(int e = sc_error(ret); e)
                        return e;
                if(!ret)
                        return EIO;
                p += static_cast<size_t>(ret);
                length -= static_cast<size_t>(ret);
        }
        return 0;
}

int Sysdeps<Sleep>::operator()(time_t *secs, long *nanos) {
        /* PrismOS sleep() takes milliseconds, bounded at 10 s (the house
         * rule); it is not interruptible, so no remainder is reported. */
        if(*nanos < 0 || *nanos >= 1'000'000'000)
                return EINVAL;
        long ms = static_cast<long>(*secs) * 1000 + (*nanos + 999'999) / 1'000'000;
        if(ms > 0) {
                auto ret = sys(PRISM_SYS_SLEEP, ms);
                if(int e = sc_error(ret); e)
                        return e;
        }
        *secs = 0;
        *nanos = 0;
        return 0;
}

// ---------------------------------------------------- futex, tcb, thread id

int Sysdeps<FutexWait>::operator()(int *pointer, int expected, const struct timespec *time) {
        /* The kernel parks with a 10 s ceiling and answers ETIMEDOUT; for an
         * untimed wait (NULL) that is a spurious wakeup, but mlibc's
         * thread_cond_timedwait __ensure(abstime)s on ETIMEDOUT -- retry
         * here so a plain wait() never leaks the bounded park's timeout. */
        for(;;) {
                auto ret = sys(PRISM_SYS_FUTEX, pointer, PRISM_FUTEX_WAIT, expected, time, 0, 0);
                if(int e = sc_error(ret); e) {
                        if(!time && e == ETIMEDOUT)
                                continue;
                        return e;
                }
                return 0;
        }
}

int Sysdeps<FutexWake>::operator()(int *pointer, bool all) {
        auto ret = sys(PRISM_SYS_FUTEX, pointer, PRISM_FUTEX_WAKE,
                        all ? INT_MAX : 1, 0, 0, 0);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

pid_t Sysdeps<FutexTid>::operator()() {
        /* The thread id (phase 4.2): what a mutex records as its owner.  For
         * the main thread it is the pid; getpid() names the whole group. */
        return static_cast<pid_t>(sys(PRISM_SYS_GETTID));
}

pid_t Sysdeps<GetTid>::operator()() {
        return static_cast<pid_t>(sys(PRISM_SYS_GETTID));
}

int Sysdeps<Tgkill>::operator()(int tgid, int tid, int sig) {
        auto ret = sys(PRISM_SYS_TGKILL, tgid, tid, sig);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<TcbSet>::operator()(void *pointer) {
        /* TLS, the x86-64 way: the FS base *is* the TCB address (the Linux
         * x86-64 convention mlibc's own code was written against).  The
         * kernel parks it in the MSR, switched with the process. */
        auto ret = sys(PRISM_SYS_ARCH_PRCTL, PRISM_ARCH_SET_FS, pointer);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

// ------------------------------------------------------------ fd machinery

int Sysdeps<Dup>::operator()(int fd, int, int *newfd) {
        auto ret = sys(PRISM_SYS_DUP, fd);
        if(int e = sc_error(ret); e)
                return e;
        *newfd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Dup2>::operator()(int fd, int, int newfd) {
        auto ret = sys(PRISM_SYS_DUP2, fd, newfd);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Fcntl>::operator()(int fd, int request, va_list args, int *result) {
        auto arg = va_arg(args, unsigned long);
        auto ret = sys(PRISM_SYS_FCNTL, fd, request, arg);
        if(int e = sc_error(ret); e)
                return e;
        *result = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Pipe>::operator()(int *fds, int flags) {
        auto ret = sys(PRISM_SYS_PIPE, fds);
        if(int e = sc_error(ret); e)
                return e;
        /* pipe2()-style flags are emulated on the two ends: O_CLOEXEC is a
         * property of the numbers (F_SETFD), O_NONBLOCK of the descriptions
         * (F_SETFL). */
        if(flags & O_CLOEXEC) {
                for(int i = 0; i < 2; i++) {
                        auto r = sys(PRISM_SYS_FCNTL, fds[i], F_SETFD, FD_CLOEXEC);
                        if(int e = sc_error(r); e)
                                return e;
                }
        }
        if(flags & O_NONBLOCK) {
                for(int i = 0; i < 2; i++) {
                        auto r = sys(PRISM_SYS_FCNTL, fds[i], F_SETFL, O_NONBLOCK);
                        if(int e = sc_error(r); e)
                                return e;
                }
        }
        return 0;
}

int Sysdeps<Ioctl>::operator()(int fd, unsigned long request, void *arg, int *result) {
        auto ret = sys(PRISM_SYS_IOCTL, fd, request, arg);
        if(int e = sc_error(ret); e)
                return e;
        if(result)
                *result = static_cast<int>(ret);
        return 0;
}

/* prctl: the kernel has no such syscall.  Declared so that the generic layer
 * answers a quiet ENOSYS rather than __ensure-failing on a missing tag. */
int Sysdeps<Prctl>::operator()(int, va_list, int *) {
        return ENOSYS;
}

int Sysdeps<Isatty>::operator()(int fd) {
        struct termios attrs;
        auto ret = sys(PRISM_SYS_IOCTL, fd, TCGETS, &attrs);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

/* ttyname(): the kernel has no fd -> path call, so the name is found the
 * way a minimal libc would: the fd's device number against the terminal
 * nodes of /dev.  busybox's login / su / getty call it for the session
 * line. */
/* Phase 3.5 identity changes: the kernel's set*id family (syscalls 74..85).
 * login drops root through setgroups + setgid + setuid; su and sudo-alikes
 * use the effective-id pair. */
int Sysdeps<SetUid>::operator()(uid_t uid) {
        auto ret = sys(PRISM_SYS_SETUID, uid);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<SetEuid>::operator()(uid_t uid) {
        /* seteuid(e) == setresuid(-1, e, -1). */
        auto ret = sys(PRISM_SYS_SETRESUID, static_cast<uid_t>(-1), uid, static_cast<uid_t>(-1));
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<SetGid>::operator()(gid_t gid) {
        auto ret = sys(PRISM_SYS_SETGID, gid);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<SetEgid>::operator()(gid_t gid) {
        auto ret = sys(PRISM_SYS_SETRESGID, static_cast<gid_t>(-1), gid, static_cast<gid_t>(-1));
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<SetGroups>::operator()(size_t size, const gid_t *list) {
        auto ret = sys(PRISM_SYS_SETGROUPS, size, list);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Ttyname>::operator()(int fd, char *buf, size_t size) {
        struct termios attrs;
        if(auto r = sys(PRISM_SYS_IOCTL, fd, TCGETS, &attrs); sc_error(r))
                return ENOTTY;
        struct stat me;
        if(int e = sysdep<Stat>(fsfd_target::fd, fd, nullptr, 0, &me); e)
                return e;
        static const char *const names[] = {
                "/dev/tty0", "/dev/ttyS0", "/dev/tty1", "/dev/tty2", "/dev/tty3",
                "/dev/tty4", "/dev/tty5", "/dev/tty6", "/dev/console"
        };
        /* Pseudoterminal slaves: Linux major 136, our minor is the slot. */
        if(((me.st_rdev >> 8) & 0xfff) == 136) {
                char tmp[32];
                int len = format_pts_name(tmp, sizeof(tmp), static_cast<int>(me.st_rdev & 0xff));
                if(len < 0 || static_cast<size_t>(len) + 1 > size)
                        return ERANGE;
                memcpy(buf, tmp, static_cast<size_t>(len) + 1);
                return 0;
        }
        for(const char *n : names) {
                struct stat st;
                if(sysdep<Stat>(fsfd_target::path, -1, n, 0, &st))
                        continue;
                if(st.st_rdev != me.st_rdev)
                        continue;
                size_t len = 0;
                while(n[len])
                        len++;
                if(len + 1 > size)
                        return ERANGE;
                for(size_t i = 0; i <= len; i++)
                        buf[i] = n[i];
                return 0;
        }
        return ENODEV;
}

/* ptsname_r(): TIOCGPTN on the master answers the slot number, then the
 * well-known path (/dev/pts/<n>).  unlockpt(): TIOCSPTLCK with 0. */
int Sysdeps<Ptsname>::operator()(int fd, char *buffer, size_t length) {
        int index = 0, scratch = 0;
        if(int e = sysdep<Ioctl>(fd, TIOCGPTN, &index, &scratch); e)
                return e;
        char tmp[32];
        int len = format_pts_name(tmp, sizeof(tmp), index);
        if(len < 0 || static_cast<size_t>(len) + 1 > length)
                return ERANGE;
        memcpy(buffer, tmp, static_cast<size_t>(len) + 1);
        return 0;
}

int Sysdeps<Unlockpt>::operator()(int fd) {
        int unlock = 0, scratch = 0;
        return sysdep<Ioctl>(fd, TIOCSPTLCK, &unlock, &scratch);
}

/* tcflush(): the kernel has no TCFLSH; the call is validated (it must be a
 * terminal) and succeeds -- login's flush before the password prompt is
 * a nicety, not a correctness need. */
int Sysdeps<Tcflush>::operator()(int fd, int queue) {
        if(queue < 0 || queue > 2)
                return EINVAL;
        struct termios attrs;
        if(auto r = sys(PRISM_SYS_IOCTL, fd, TCGETS, &attrs); sc_error(r))
                return ENOTTY;
        return 0;
}

/* tcflow() / tcdrain() / tcsendbreak(): the kernel has no TCXONC / TCSBRK /
 * TCSBRK-break; like tcflush(), validate that fd is a terminal and succeed
 * (the output queue never runs deep enough to need draining). */
int Sysdeps<Tcflow>::operator()(int fd, int action) {
        if(action < 0 || action > 3)
                return EINVAL;
        struct termios attrs;
        if(auto r = sys(PRISM_SYS_IOCTL, fd, TCGETS, &attrs); sc_error(r))
                return ENOTTY;
        return 0;
}

int Sysdeps<Tcdrain>::operator()(int fd) {
        struct termios attrs;
        if(auto r = sys(PRISM_SYS_IOCTL, fd, TCGETS, &attrs); sc_error(r))
                return ENOTTY;
        return 0;
}

int Sysdeps<Tcsendbreak>::operator()(int fd, int dur) {
        (void)dur;
        struct termios attrs;
        if(auto r = sys(PRISM_SYS_IOCTL, fd, TCGETS, &attrs); sc_error(r))
                return ENOTTY;
        return 0;
}

int Sysdeps<Tcgetattr>::operator()(int fd, struct termios *attr) {
        auto ret = sys(PRISM_SYS_IOCTL, fd, TCGETS, attr);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Tcgetwinsize>::operator()(int fd, struct winsize *winsz) {
        auto ret = sys(PRISM_SYS_IOCTL, fd, TIOCGWINSZ, winsz);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Tcsetwinsize>::operator()(int fd, const struct winsize *winsz) {
        /* Phase 4.4 (bash / readline): the kernel's TIOCSWINSZ stores the
         * size on the terminal, TIOCGWINSZ reads it back. */
        auto ret = sys(PRISM_SYS_IOCTL, fd, TIOCSWINSZ, winsz);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Tcsetattr>::operator()(int fd, int opts, const struct termios *attr) {
        /* TCSANOW / TCSADRAIN / TCSAFLUSH -- the drain and flush halves
         * are the kernel's TCSETSW / TCSETSF (the output queue never runs
         * deep enough to tell them apart).
         */
        unsigned long req = TCSETS;
        if(opts == TCSADRAIN)
                req = TCSETSW;
        else if(opts == TCSAFLUSH)
                req = TCSETSF;
        auto ret = sys(PRISM_SYS_IOCTL, fd, req, attr);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<SetSid>::operator()(pid_t *sid) {
        /* The session-making call of a getty / shell (phase 3.3.4): the
         * kernel answers the new session id, which is the caller's pid.
         */
        auto ret = sys(PRISM_SYS_SETSID);
        if(int e = sc_error(ret); e)
                return e;
        *sid = static_cast<pid_t>(ret);
        return 0;
}

int Sysdeps<SetPgid>::operator()(pid_t pid, pid_t pgid) {
        auto ret = sys(PRISM_SYS_SETPGID, pid, pgid);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<GetPgid>::operator()(pid_t pid, pid_t *pgid) {
        /* pid 0 is the caller -- the spelling getpgrp() uses. */
        auto ret = sys(PRISM_SYS_GETPGID, pid);
        if(int e = sc_error(ret); e)
                return e;
        *pgid = static_cast<pid_t>(ret);
        return 0;
}

int Sysdeps<GetSid>::operator()(pid_t pid, pid_t *sid) {
        /* pid 0 is the caller -- xterm calls getsid(getpid()). */
        auto ret = sys(PRISM_SYS_GETSID, pid);
        if(int e = sc_error(ret); e)
                return e;
        *sid = static_cast<pid_t>(ret);
        return 0;
}

int Sysdeps<Poll>::operator()(struct pollfd *fds, nfds_t count, int timeout, int *num_events) {
        auto ret = sys(PRISM_SYS_POLL, fds, count, timeout);
        if(int e = sc_error(ret); e)
                return e;
        *num_events = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Pselect>::operator()(int num_fds, fd_set *read_set, fd_set *write_set,
                fd_set *except_set, const struct timespec *timeout, const sigset_t *sigmask,
                int *num_events) {
        /* The kernel's select takes a timeval; translate.  NULL means wait
         * (bounded, the house rule), like everywhere here. */
        struct timeval tv = {};
        struct timeval *tvp = nullptr;
        if(timeout) {
                if(timeout->tv_nsec < 0 || timeout->tv_nsec >= 1'000'000'000)
                        return EINVAL;
                tv.tv_sec = timeout->tv_sec;
                tv.tv_usec = timeout->tv_nsec / 1000;
                tvp = &tv;
        }

        /* Phase 4.4: the mask goes to the kernel (syscall 145 swaps it in for
         * the wait, like epoll_pwait), shifted to the kernel's bit order.
         * readline's rl_getc calls pselect with an empty mask before every
         * read(); refusing it made the read look like an EOF. */
        uint64_t kmask = 0;
        if(sigmask) {
                memcpy(&kmask, sigmask, sizeof(kmask));
                kmask = mask_to_kernel(kmask);
        }
        auto ret = sys(PRISM_SYS_PSELECT, num_fds, read_set, write_set, except_set, tvp,
                        sigmask ? &kmask : nullptr);
        if(int e = sc_error(ret); e)
                return e;
        /* Nothing exceptional ever happens on PrismOS, and the kernel does
         * not write the except set back -- clear it ourselves (POSIX: only
         * ready descriptors stay set). */
        if(except_set)
                memset(except_set, 0, sizeof(fd_set));
        *num_events = static_cast<int>(ret);
        return 0;
}

/* epoll: the kernel keeps the interest list; these only translate the
 * result words.  epoll_wait reaches the kernel through EpollPwait with a
 * null mask, which stays the plain epoll_wait (111).  A real mask goes to
 * epoll_pwait (125): the kernel swaps the blocked mask for the wait and puts
 * it back, and the mask crosses the boundary shifted like every other one
 * (mask_to_kernel).  (pselect has its own call since phase 4.4: 145.) */
int Sysdeps<EpollCreate>::operator()(int flags, int *fd) {
        auto ret = sys(PRISM_SYS_EPOLL_CREATE1, flags);
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<EpollCtl>::operator()(int epfd, int mode, int fd, struct epoll_event *ev) {
        auto ret = sys(PRISM_SYS_EPOLL_CTL, epfd, mode, fd, ev);
        return sc_error(ret);
}

int Sysdeps<EpollPwait>::operator()(int epfd, struct epoll_event *ev, int n, int timeout,
                const sigset_t *sigmask, int *raised) {
        sc_word_t ret;
        if(sigmask) {
                uint64_t kset = 0;
                memcpy(&kset, sigmask, sizeof(kset));
                kset = mask_to_kernel(kset);
                ret = sys(PRISM_SYS_EPOLL_PWAIT, epfd, ev, n, timeout, &kset, 8);
        } else {
                ret = sys(PRISM_SYS_EPOLL_WAIT, epfd, ev, n, timeout);
        }
        if(int e = sc_error(ret); e)
                return e;
        *raised = static_cast<int>(ret);
        return 0;
}

// ------------------------------------------------------------ the namespace

int Sysdeps<Stat>::operator()(fsfd_target fsfdt, int fd, const char *path, int flags,
                struct stat *statbuf) {
        switch(fsfdt) {
        case fsfd_target::path: {
                /* AT_SYMLINK_NOFOLLOW (the Linux value) is how lstat()
                 * spells itself through this tag: the kernel's 58 answers
                 * the final symlink as itself (phase 3.3.4).  Two call
                 * sites, not a chosen number: verify.sh tracks the
                 * immediates, and a runtime pick retires the trace. */
                if(flags & 0x100) {
                        auto ret = sys(PRISM_SYS_LSTAT, path, statbuf);
                        if(int e = sc_error(ret); e)
                                return e;
                        return 0;
                }
                auto ret = sys(PRISM_SYS_STAT, path, statbuf);
                if(int e = sc_error(ret); e)
                        return e;
                return 0;
        }
        case fsfd_target::fd: {
                auto ret = sys(PRISM_SYS_FSTAT, fd, statbuf);
                if(int e = sc_error(ret); e)
                        return e;
                return 0;
        }
        default: {
                /* fd_path is fstatat(): the kernel's 131 (the flags are the
                 * Linux values, AT_EMPTY_PATH included). */
                auto ret = sys(PRISM_SYS_FSTATAT, fd, path, statbuf, flags);
                if(int e = sc_error(ret); e)
                        return e;
                return 0;
        }
        }
}

/* The permission test behind Access / Faccessat: the kernel has no access
 * syscall, so the answer is computed from a stat, the way the classics do
 * it on such kernels.  The port is single-user root -- getuid is a fixed
 * zero (syscall.h) -- so the real-vs-effective split access() normally
 * makes has nothing to split: root reads and writes everything, and
 * executes only when an x bit exists somewhere (the Linux rule).  The
 * uid/gid triple is still spelled out so a multi-user kernel drops in
 * without rewriting the tag. */
static int access_check(const struct stat &st, int mode) {
        if(mode & ~(R_OK | W_OK | X_OK))
                return EINVAL;
        if(mode == F_OK)
                return 0; // existence was the whole question
        if(st.st_uid == 0) {
                if((mode & X_OK) && !(st.st_mode & 0111))
                        return EACCES;
                return 0;
        }
        unsigned want = 0;
        if(mode & R_OK)
                want |= 4;
        if(mode & W_OK)
                want |= 2;
        if(mode & X_OK)
                want |= 1;
        unsigned have;
        if(st.st_uid == static_cast<uid_t>(sys(PRISM_SYS_GETUID)))
                have = (st.st_mode >> 6) & 7;
        else if(st.st_gid == static_cast<gid_t>(sys(PRISM_SYS_GETGID)))
                have = (st.st_mode >> 3) & 7;
        else
                have = st.st_mode & 7;
        return (have & want) == want ? 0 : EACCES;
}

int Sysdeps<Access>::operator()(const char *path, int mode) {
        /* Phase 3.5: the kernel checks against the real ids (syscall 89). */
        auto ret = sys(PRISM_SYS_ACCESS, path, mode);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Faccessat>::operator()(int dirfd, const char *path, int mode, int flags) {
        /* AT_FDCWD keeps the classic calls; any other dirfd is the kernel's
         * 138.  AT_SYMLINK_NOFOLLOW is lstat's spelling, the Linux value
         * the Stat tag already knows. */
        if(flags & ~(AT_SYMLINK_NOFOLLOW | AT_EACCESS))
                return EINVAL;
        if(dirfd != AT_FDCWD) {
                auto ret = sys(PRISM_SYS_FACCESSAT, dirfd, path, mode, flags);
                if(int e = sc_error(ret); e)
                        return e;
                return 0;
        }
        if(flags & AT_SYMLINK_NOFOLLOW) {
                /* The link itself: only its existence is checkable. */
                struct stat st;
                if(int e = sysdep<Stat>(fsfd_target::path, -1, path, 0x100, &st); e)
                        return e;
                return access_check(st, mode);
        }
        auto ret = sys(PRISM_SYS_ACCESS, path, mode);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<OpenDir>::operator()(const char *path, int *handle) {
        /* O_DIRECTORY is the kernel's: a path that is not a directory
         * answers ENOTDIR itself, no stat round trip. */
        int fd;
        if(int e = sysdep<Open>(path, O_RDONLY | O_DIRECTORY, 0, &fd); e)
                return e;
        *handle = fd;
        return 0;
}

int Sysdeps<ReadEntries>::operator()(int handle, void *buffer, size_t max_size,
                size_t *bytes_read) {
        auto ret = sys(PRISM_SYS_GETDENTS, handle, buffer, max_size);
        if(int e = sc_error(ret); e)
                return e;
        *bytes_read = static_cast<size_t>(ret);
        return 0;
}

int Sysdeps<GetCwd>::operator()(char *buffer, size_t size) {
        auto ret = sys(PRISM_SYS_GETCWD, buffer, size);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Chdir>::operator()(const char *path) {
        auto ret = sys(PRISM_SYS_CHDIR, path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

// ---------------------------------------------- the phase 3.4 additions
// (the busybox step): the gaps the port revealed, spoken the same way.

int Sysdeps<Fchdir>::operator()(int fd) {
        auto ret = sys(PRISM_SYS_FCHDIR, fd);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Fsync>::operator()(int fd) {
        auto ret = sys(PRISM_SYS_FSYNC, fd);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

void Sysdeps<Sync>::operator()() {
        // sync() cannot fail (POSIX): the kernel's 103 flushes every mount.
        sys(PRISM_SYS_SYNC);
}

int Sysdeps<Fdatasync>::operator()(int fd) {
        // The kernel has exactly one flush -- the mount's write-back cache
        // pushed to the device -- so the data-only distinction is not a
        // promise this disk keeps; the same call answers.
        auto ret = sys(PRISM_SYS_FSYNC, fd);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Chmod>::operator()(const char *pathname, mode_t mode) {
        auto ret = sys(PRISM_SYS_CHMOD, pathname, mode);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Fchmod>::operator()(int fd, mode_t mode) {
        auto ret = sys(PRISM_SYS_FCHMOD, fd, mode);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Utimensat>::operator()(int dirfd, const char *pathname,
                const struct timespec times[2], int flags) {
        // One kernel call for both spellings: a path with AT_FDCWD, or an
        // empty path / NULL with a real fd (futimens -- the utimes family
        // lands here).  The UTIME_NOW / UTIME_OMIT sentinels travel
        // verbatim; the kernel reads them off the pair.
        auto ret = sys(PRISM_SYS_UTIMENSAT, dirfd, pathname, times, flags);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Mount>::operator()(const char *source, const char *target,
                const char *fstype, unsigned long flags, const void *data) {
        // The kernel's mount(2) is the four-argument shape (flags in the
        // fourth register, MS_RDONLY = 1 the one bit it reads); there is
        // no per-fs options channel, so `data` has nowhere to go.
        (void)data;
        auto ret = sys(PRISM_SYS_MOUNT, source, target, fstype, flags);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Umount2>::operator()(const char *target, int flags) {
        // No lazy / force detach on a flush that is already synchronous.
        (void)flags;
        auto ret = sys(PRISM_SYS_UMOUNT, target);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Statfs>::operator()(const char *path, struct statfs *buf) {
        // The kernel fills the x86-64 Linux layout (120 bytes) the ABI's
        // abi-bits/statfs.h is -- the same pair fstatfs would need if the
        // kernel had an fd spelling of it (it does not yet).
        auto ret = sys(PRISM_SYS_STATFS, path, buf);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Statvfs>::operator()(const char *path, struct statvfs *out) {
        /* The kernel speaks statfs(2) (syscall 48, the 120-byte Linux
         * layout); statvfs is its POSIX twin -- same numbers, fields
         * re-ordered and re-named, favouring what a `df` wants to print
         * (busybox's df asks statvfs, the call found by the port).  The
         * conversion glibc does in its own userspace is done here, so the
         * kernel keeps exactly one spelling of the call. */
        struct statfs sfs;
        auto ret = sys(PRISM_SYS_STATFS, path, &sfs);
        if(int e = sc_error(ret); e)
                return e;
        memset(out, 0, sizeof(*out));
        out->f_bsize = sfs.f_bsize;
        out->f_frsize = sfs.f_frsize ? sfs.f_frsize : sfs.f_bsize;
        out->f_blocks = sfs.f_blocks;
        out->f_bfree = sfs.f_bfree;
        out->f_bavail = sfs.f_bavail;
        out->f_files = sfs.f_files;
        out->f_ffree = sfs.f_ffree;
        out->f_favail = sfs.f_ffree; // Linux has no separate "root may use"
        memcpy(&out->f_fsid, &sfs.f_fsid, sizeof(out->f_fsid));
        out->f_flag = sfs.f_flags;   // the MS_* bits are the ST_* bits
        out->f_namemax = sfs.f_namelen;
        return 0;
}

int Sysdeps<Mkdir>::operator()(const char *path, mode_t mode) {
        auto ret = sys(PRISM_SYS_MKDIR, path, mode);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Rmdir>::operator()(const char *path) {
        auto ret = sys(PRISM_SYS_RMDIR, path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Fchownat>::operator()(int dirfd, const char *path,
                uid_t uid, gid_t gid, int flags) {
        /* chown(2) (86) follows a final symlink, lchown(2) (88) does not.
         * No *at syscalls in the kernel: only AT_FDCWD resolves, and of
         * the flags only AT_SYMLINK_NOFOLLOW changes the call.  uid / gid
         * of (uid_t)-1 / (gid_t)-1 keep the field: the kernel's own
         * "unchanged" spelling, passed through as the 64-bit value. */
        if(flags & ~(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH))
                return EINVAL;
        if(dirfd != AT_FDCWD || (flags & AT_EMPTY_PATH)) {
                auto r = sys(PRISM_SYS_FCHOWNAT, dirfd, path, uid, gid, flags);
                if(int e = sc_error(r); e)
                        return e;
                return 0;
        }
        auto ret = sys(flags & AT_SYMLINK_NOFOLLOW ? PRISM_SYS_LCHOWN
                                                   : PRISM_SYS_CHOWN,
                        path, uid, gid);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Unlinkat>::operator()(int dirfd, const char *path, int flags) {
        /* No *at syscalls in the kernel: only AT_FDCWD resolves, and of the
         * flags only AT_REMOVEDIR changes the call. */
        if(flags & ~AT_REMOVEDIR)
                return EINVAL;
        if(dirfd != AT_FDCWD) {
                auto r = sys(PRISM_SYS_UNLINKAT, dirfd, path, flags);
                if(int e = sc_error(r); e)
                        return e;
                return 0;
        }
        auto ret = flags & AT_REMOVEDIR
                        ? sys(PRISM_SYS_RMDIR, path)
                        : sys(PRISM_SYS_UNLINK, path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Rename>::operator()(const char *path, const char *new_path) {
        auto ret = sys(PRISM_SYS_RENAME, path, new_path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Link>::operator()(const char *old_path, const char *new_path) {
        auto ret = sys(PRISM_SYS_LINK, old_path, new_path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Symlink>::operator()(const char *target_path, const char *link_path) {
        // The target travels verbatim -- the kernel stores relative targets
        // relative (the VFS resolves them at walk time), so no *at() shape
        // and no cwd joining on this argument.
        auto ret = sys(PRISM_SYS_SYMLINK, target_path, link_path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Readlink>::operator()(const char *path, void *buffer, size_t max_size,
                ssize_t *length) {
        auto ret = sys(PRISM_SYS_READLINK, path, buffer, max_size);
        if(int e = sc_error(ret); e)
                return e;
        // The kernel's answer is the byte count it placed (no NUL, POSIX).
        *length = static_cast<ssize_t>(ret);
        return 0;
}

int Sysdeps<Openat>::operator()(int dirfd, const char *path, int flags, mode_t mode, int *fd) {
        auto ret = sys(PRISM_SYS_OPENAT, dirfd, path, flags, open_mode(mode));
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Mkdirat>::operator()(int dirfd, const char *path, mode_t mode) {
        auto ret = sys(PRISM_SYS_MKDIRAT, dirfd, path, mode);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Readlinkat>::operator()(int dirfd, const char *path, void *buffer,
                size_t max_size, ssize_t *length) {
        auto ret = sys(PRISM_SYS_READLINKAT, dirfd, path, buffer, max_size);
        if(int e = sc_error(ret); e)
                return e;
        *length = static_cast<ssize_t>(ret);
        return 0;
}

int Sysdeps<Renameat>::operator()(int olddirfd, const char *old_path,
                int newdirfd, const char *new_path) {
        auto ret = sys(PRISM_SYS_RENAMEAT, olddirfd, old_path, newdirfd, new_path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Symlinkat>::operator()(const char *target_path, int dirfd,
                const char *link_path) {
        auto ret = sys(PRISM_SYS_SYMLINKAT, target_path, dirfd, link_path);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Linkat>::operator()(int olddirfd, const char *old_path,
                int newdirfd, const char *new_path, int flags) {
        auto ret = sys(PRISM_SYS_LINKAT, olddirfd, old_path, newdirfd, new_path, flags);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Fchmodat>::operator()(int dirfd, const char *path, mode_t mode, int flags) {
        auto ret = sys(PRISM_SYS_FCHMODAT, dirfd, path, mode, flags);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Uname>::operator()(struct utsname *buf) {
        auto ret = sys(PRISM_SYS_UNAME, buf);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<GetHostname>::operator()(char *buffer, size_t bufsize) {
        /* Phase 4.4 (bash): the node name is uname's, set by sethostname or
         * the kernel command line's hostname=.  Like glibc: ENAMETOOLONG
         * when it does not fit with its NUL. */
        struct utsname u;
        auto ret = sys(PRISM_SYS_UNAME, &u);
        if(int e = sc_error(ret); e)
                return e;
        size_t n = strlen(u.nodename);
        if(n >= bufsize)
                return ENAMETOOLONG;
        memcpy(buffer, u.nodename, n + 1);
        return 0;
}

int Sysdeps<SetHostname>::operator()(const char *buffer, size_t bufsize) {
        auto ret = sys(PRISM_SYS_SETHOSTNAME, buffer, bufsize);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

// ITIMER_REAL only (the kernel answers EINVAL for the other two clocks);
// alarm() is setitimer(ITIMER_REAL) underneath.
int Sysdeps<SetItimer>::operator()(int which, const struct itimerval *new_value,
                struct itimerval *old_value) {
        auto ret = sys(PRISM_SYS_SETITIMER, which, new_value, old_value);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<GetItimer>::operator()(int which, struct itimerval *curr_value) {
        auto ret = sys(PRISM_SYS_GETITIMER, which, curr_value);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

// ---------------------------------------------------------------- processes

pid_t Sysdeps<GetPid>::operator()() {
        return static_cast<pid_t>(sys(PRISM_SYS_GETPID));
}

pid_t Sysdeps<GetPpid>::operator()() {
        return static_cast<pid_t>(sys(PRISM_SYS_GETPPID));
}

/* There are no users yet: the fixed root identity, real and effective
 * the same number (the kernel's getuid / getgid pair). */
uid_t Sysdeps<GetUid>::operator()() {
        return static_cast<uid_t>(sys(PRISM_SYS_GETUID));
}

uid_t Sysdeps<GetEuid>::operator()() {
        return static_cast<uid_t>(sys(PRISM_SYS_GETEUID));
}

gid_t Sysdeps<GetGid>::operator()() {
        return static_cast<gid_t>(sys(PRISM_SYS_GETGID));
}

gid_t Sysdeps<GetEgid>::operator()() {
        return static_cast<gid_t>(sys(PRISM_SYS_GETEGID));
}

int Sysdeps<GetResuid>::operator()(uid_t *ruid, uid_t *euid, uid_t *suid) {
        auto ret = sys(PRISM_SYS_GETRESUID, ruid, euid, suid);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<GetResgid>::operator()(gid_t *rgid, gid_t *egid, gid_t *sgid) {
        auto ret = sys(PRISM_SYS_GETRESGID, rgid, egid, sgid);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<GetGroups>::operator()(size_t size, gid_t *list, int *ret) {
        /* Phase 3.5: the kernel's supplementary group list (syscall 84). */
        auto r = sys(PRISM_SYS_GETGROUPS, size, list);
        if(int e = sc_error(r); e)
                return e;
        *ret = static_cast<int>(r);
        return 0;
}

int Sysdeps<Brk>::operator()(void **out) {
        /* The query half of sbrk (phase 3.4, found by relinking binutils
         * against the new library): libiberty's xmalloc asks sbrk(0) at
         * startup to tally its allocations, and the kernel's brk (21)
         * answers exactly that -- the current break, unchanged.  Growing
         * through sbrk stays ENOMEM: mlibc's allocator owns the heap
         * through mmap, and the tag only ever promises the query. */
        auto ret = sys(PRISM_SYS_BRK, 0);
        if(int e = sc_error(ret); e)
                return e;
        *out = reinterpret_cast<void *>(static_cast<uintptr_t>(ret));
        return 0;
}

int Sysdeps<Umask>::operator()(mode_t mode, mode_t *old) {
        auto ret = sys(PRISM_SYS_UMASK, mode);
        if(int e = sc_error(ret); e)
                return e;
        *old = static_cast<mode_t>(ret);
        return 0;
}

void Sysdeps<Yield>::operator()() {
        sys(PRISM_SYS_YIELD);
}

int Sysdeps<Fork>::operator()(pid_t *child) {
        auto ret = sys(PRISM_SYS_FORK);
        if(int e = sc_error(ret); e)
                return e;
        *child = static_cast<pid_t>(ret);
        return 0;
}

int Sysdeps<Execve>::operator()(const char *path, char *const argv[], char *const envp[]) {
        auto ret = sys(PRISM_SYS_EXECVE, path, argv, envp);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Waitpid>::operator()(pid_t pid, int *status, int flags, struct rusage *ru,
                pid_t *ret_pid) {
        /* pid semantics match: -1 (and 0) wait on any child, a positive pid
         * on that child; WNOHANG is the flag the kernel knows.  wait4()
         * rides the same tag with its rusage pointer -- the kernel's 66
         * (phase 3.4) fills the child's ru_utime / ru_stime from the PCB's
         * own user / sys tick pair, and a plain waitpid passes none: two
         * call sites, not a chosen number, exactly the lstat/stat rule. */
        auto ret = ru
                        ? sys(PRISM_SYS_WAIT4, pid, status, flags, ru)
                        : sys(PRISM_SYS_WAIT, pid, status, flags);
        if(int e = sc_error(ret); e)
                return e;
        *ret_pid = static_cast<pid_t>(ret);
        return 0;
}

int Sysdeps<GetRusage>::operator()(int scope, struct rusage *usage) {
        /* RUSAGE_SELF / RUSAGE_CHILDREN / RUSAGE_THREAD -- the kernel's 67
         * answers all three (THREAD is SELF: the counters are the caller's own), the
         * tick-split pair straight out of the PCB. */
        auto ret = sys(PRISM_SYS_GETRUSAGE, scope, usage);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Kill>::operator()(pid_t pid, int sig) {
        auto ret = sys(PRISM_SYS_KILL, pid, sig);
        if(int e = sc_error(ret); e)
                return e;
        return 0;
}

int Sysdeps<Sigtimedwait>::operator()(const sigset_t *__restrict set,
                siginfo_t *__restrict info,
                const struct timespec *__restrict timeout, int *out_signal) {
    uint64_t kset = 0;
    memcpy(&kset, set, sizeof(kset));
    kset = mask_to_kernel(kset);
    long r = __do_syscall4(72, (long)&kset, (long)info, (long)timeout, 8);
    if (r < 0) return -r;           // errno positif
    *out_signal = (int)r;
    return 0;
}

int Sysdeps<Reboot>::operator()(int cmd) {
    long r = __do_syscall1(57, cmd);
    return r < 0 ? -r : 0;
}

// ------------------------------------------------------------------ signals

int Sysdeps<Sigaction>::operator()(int signum, const struct sigaction *act,
                struct sigaction *oldact) {
        /* The kernel exchanges four u64 words -- handler, flags, restorer,
         * 8-byte mask (the x86-64 Linux rt_sigaction shape); SA_RESTORER
         * plants our restorer so a handler's `ret` lands in x86_64/signal.S.
         * SA_SIGINFO (rsi / rdx = siginfo / ucontext) and SA_ONSTACK (see
         * Sigaltstack below) ride through in sa_flags untouched. */
#ifdef SIGCANCEL
        /* Thread cancellation rides on SIGCANCEL (signal 32, past the 31 the
         * kernel tracks) with SA_SIGINFO and tgkill.  ENOSYS is the answer
         * mlibc's PthreadSignalInstaller accepts as "cancellation not
         * supported" -- any other error trips its __ensure at load time. */
        if(signum == SIGCANCEL)
                return ENOSYS;
#endif
        ksigaction kact = {}, kold = {};
        if(act) {
                kact.handler = reinterpret_cast<uintptr_t>(act->sa_handler);
                kact.flags = static_cast<uint64_t>(
                                static_cast<unsigned long>(static_cast<unsigned int>(act->sa_flags)));
                kact.flags |= SA_RESTORER;
                kact.restorer = reinterpret_cast<uintptr_t>(&__mlibc_signal_restore);
                memcpy(&kact.mask, &act->sa_mask, sizeof(kact.mask));
                kact.mask = mask_to_kernel(kact.mask);
        }

        auto ret = sys(PRISM_SYS_SIGACTION, signum, act ? &kact : nullptr,
                        oldact ? &kold : nullptr);
        if(int e = sc_error(ret); e)
                return e;

        if(oldact) {
                oldact->sa_handler = reinterpret_cast<void (*)(int)>(kold.handler);
                oldact->sa_flags = static_cast<int>(kold.flags);
                oldact->sa_restorer = reinterpret_cast<void (*)(void)>(kold.restorer);
                memset(&oldact->sa_mask, 0, sizeof(oldact->sa_mask));
                {
                        uint64_t m = mask_from_kernel(kold.mask);
                        memcpy(&oldact->sa_mask, &m, sizeof(m));
                }
        }
        return 0;
}

int Sysdeps<Sigprocmask>::operator()(int how, const sigset_t *__restrict set,
                sigset_t *__restrict retrieve) {
        return prism_sigmask(how, set, retrieve);
}

int Sysdeps<Sigaltstack>::operator()(const stack_t *ss, stack_t *oss) {
        /* stack_t is the kernel's layout too (ss_sp, ss_flags + padding,
         * ss_size: 24 bytes), so both pointers go through as they are. */
        auto ret = sys(PRISM_SYS_SIGALTSTACK, ss, oss);
        return sc_error(ret);
}

int Sysdeps<Ftruncate>::operator()(int fd, size_t size) {
        auto ret = sys(PRISM_SYS_FTRUNCATE, fd, size);
        return sc_error(ret);
}

int Sysdeps<Truncate>::operator()(const char *path, off_t length) {
        auto ret = sys(PRISM_SYS_TRUNCATE, path, length);
        return sc_error(ret);
}

/* mlibc's fallocate(fd, offset, size) has no mode word: it is the plain
 * allocation, mode 0 of the kernel's four-argument call. */
int Sysdeps<Fallocate>::operator()(int fd, off_t offset, size_t size) {
        auto ret = sys(PRISM_SYS_FALLOCATE, fd, 0, offset, size);
        return sc_error(ret);
}

/* posix_fadvise: a hint the kernel has no use for (no readahead tuning, no
 * page-cache policy to steer); success is the honest answer, and callers
 * that insist on a hard error are not a thing -- the call has no failure
 * mode a program acts on.  A bad fd is still EBADF on Linux, but a hint on
 * a closed descriptor changes nothing either way. */
int Sysdeps<Fadvise>::operator()(int fd, off_t offset, off_t length, int advice) {
        (void)fd; (void)offset; (void)length; (void)advice;
        return 0;
}

/* madvise: a hint (MADV_DONTNEED / FREE / WILLNEED ...) the kernel has no
 * use for: pages are neither reclaimed lazily nor prefetched, and the
 * contents of a MADV_DONTNEED range are NOT zeroed here (callers such as
 * gcc's ggc-page only use it to hand pages back before unmapping or
 * reusing them, and treat the memory as dead). */
int Sysdeps<Madvise>::operator()(void *addr, size_t length, int advice) {
        (void)addr; (void)length; (void)advice;
        return 0;
}

/* sysinfo: the kernel has no such call, but procfs has /proc/meminfo
 * ("MemTotal:  N kB", "MemFree:  N kB").  Only the memory fields are
 * filled (in kB: mem_unit = 1024); uptime, load and process count stay 0,
 * and sysconf() reads nothing else. */
/* No libc calls in here: this file is also linked into ld.so, which is
 * built -nostdlib (strstr / strlen / memset would be undefined there), and
 * a plain zeroing loop may be turned into a memset call -- so the fields
 * are assigned one by one. */
static unsigned long meminfo_kb(const char *text, const char *key) {
        const char *line = text;
        while(*line) {
                const char *p = line, *k = key;
                while(*k && *p == *k) {
                        p++;
                        k++;
                }
                if(!*k) {
                        while(*p == ' ' || *p == '\t')
                                p++;
                        unsigned long v = 0;
                        while(*p >= '0' && *p <= '9')
                                v = v * 10 + static_cast<unsigned long>(*p++ - '0');
                        return v;
                }
                const char *e = line;
                while(*e && *e != '\n')
                        e++;
                line = *e ? e + 1 : e;
        }
        return 0;
}

int Sysdeps<Sysinfo>::operator()(struct sysinfo *info) {
        char buf[256];
        auto fd = sys(PRISM_SYS_OPEN, "/proc/meminfo", O_RDONLY);
        if(int e = sc_error(fd); e)
                return e;
        auto n = sys(PRISM_SYS_READ, static_cast<int>(fd), buf, sizeof(buf) - 1);
        sys(PRISM_SYS_CLOSE, static_cast<int>(fd));
        if(int e = sc_error(n); e)
                return e;
        buf[n] = 0;
        info->uptime = 0;
        info->loads[0] = info->loads[1] = info->loads[2] = 0;
        info->totalram = meminfo_kb(buf, "MemTotal:");
        info->freeram = meminfo_kb(buf, "MemFree:");
        info->sharedram = 0;
        info->bufferram = 0;
        info->totalswap = 0;
        info->freeswap = 0;
        info->procs = 0;
        info->totalhigh = 0;
        info->freehigh = 0;
        info->mem_unit = 1024;
        return 0;
}

/* getloadavg(): /proc/loadavg holds the three averages as decimals
 * ("0.00 0.00 0.00 ...").  Parsed by hand -- this file is linked into
 * ld.so too (no libc strtod). */
static double parse_load(const char *&p) {
        double v = 0.0;
        while(*p == ' ' || *p == '\t')
                p++;
        while(*p >= '0' && *p <= '9') {
                v = v * 10.0 + (*p - '0');
                p++;
        }
        if(*p == '.') {
                double scale = 0.1;
                p++;
                while(*p >= '0' && *p <= '9') {
                        v += (*p - '0') * scale;
                        scale *= 0.1;
                        p++;
                }
        }
        return v;
}

int Sysdeps<GetLoadavg>::operator()(double *samples) {
        char buf[128];
        auto fd = sys(PRISM_SYS_OPEN, "/proc/loadavg", O_RDONLY);
        if(int e = sc_error(fd); e)
                return e;
        auto n = sys(PRISM_SYS_READ, static_cast<int>(fd), buf, sizeof(buf) - 1);
        sys(PRISM_SYS_CLOSE, static_cast<int>(fd));
        if(int e = sc_error(n); e)
                return e;
        if(n <= 0)
                return EIO;
        buf[n] = 0;
        const char *p = buf;
        for(int i = 0; i < 3; i++)
                samples[i] = parse_load(p);
        return 0;
}

int Sysdeps<MemfdCreate>::operator()(const char *name, int flags, int *fd) {
        auto ret = sys(PRISM_SYS_MEMFD_CREATE, name, flags);
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

/* ---- limits, locking, CPU affinity (kernel syscalls 117..123) ---- */

/* struct rlimit is two u64 words (soft, hard) on both sides. */
int Sysdeps<GetRlimit>::operator()(int resource, struct rlimit *limit) {
        auto ret = sys(PRISM_SYS_GETRLIMIT, resource, limit);
        return sc_error(ret);
}

int Sysdeps<SetRlimit>::operator()(int resource, const struct rlimit *limit) {
        auto ret = sys(PRISM_SYS_SETRLIMIT, resource, limit);
        return sc_error(ret);
}

int Sysdeps<Mlock>::operator()(const void *addr, size_t length) {
        auto ret = sys(PRISM_SYS_MLOCK, addr, length);
        return sc_error(ret);
}

int Sysdeps<Munlock>::operator()(const void *addr, size_t length) {
        auto ret = sys(PRISM_SYS_MUNLOCK, addr, length);
        return sc_error(ret);
}

/* The kernel has one CPU: it writes an 8-byte mask (CPU 0) and returns the
 * byte count.  The libc contract is a whole cpu_set_t, so the rest of the
 * caller's buffer is cleared here (CPU_COUNT would read stale bytes). */
int Sysdeps<GetAffinity>::operator()(pid_t pid, size_t cpusetsize, cpu_set_t *mask) {
        auto ret = sys(PRISM_SYS_SCHED_GETAFFINITY, pid, cpusetsize, mask);
        if(int e = sc_error(ret); e)
                return e;
        size_t done = static_cast<size_t>(ret);
        if(done < cpusetsize)
                memset(reinterpret_cast<char *>(mask) + done, 0, cpusetsize - done);
        return 0;
}

int Sysdeps<SetAffinity>::operator()(pid_t pid, size_t cpusetsize, const cpu_set_t *mask) {
        auto ret = sys(PRISM_SYS_SCHED_SETAFFINITY, pid, cpusetsize, mask);
        return sc_error(ret);
}

/* ---- event descriptors (kernel syscalls 124, 126..129) ----
 * The EFD_* / TFD_* / SFD_* flag values mlibc's headers define are the
 * port's O_NONBLOCK / O_CLOEXEC; the kernel accepts those and the Linux
 * spellings alike, so the flags travel unchanged. */

int Sysdeps<EventfdCreate>::operator()(unsigned int initval, int flags, int *fd) {
        auto ret = sys(PRISM_SYS_EVENTFD2, initval, flags);
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<InotifyCreate>::operator()(int flags, int *fd) {
        auto ret = sys(PRISM_SYS_INOTIFY_INIT1, flags);
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<InotifyAddWatch>::operator()(int ifd, const char *path, uint32_t mask, int *wd) {
        auto ret = sys(PRISM_SYS_INOTIFY_ADD_WATCH, ifd, path, mask);
        if(int e = sc_error(ret); e)
                return e;
        *wd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<InotifyRmWatch>::operator()(int ifd, int wd) {
        return sc_error(sys(PRISM_SYS_INOTIFY_RM_WATCH, ifd, wd));
}

int Sysdeps<TimerfdCreate>::operator()(int clockid, int flags, int *fd) {
        auto ret = sys(PRISM_SYS_TIMERFD_CREATE, clockid, flags);
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

/* struct itimerspec is it_interval then it_value, two 16-byte timespecs on
 * both sides; the old value pointer may be null. */
int Sysdeps<TimerfdSettime>::operator()(int fd, int flags, const struct itimerspec *value,
                struct itimerspec *oldvalue) {
        auto ret = sys(PRISM_SYS_TIMERFD_SETTIME, fd, flags, value, oldvalue);
        return sc_error(ret);
}

int Sysdeps<TimerfdGettime>::operator()(int fd, struct itimerspec *its) {
        auto ret = sys(PRISM_SYS_TIMERFD_GETTIME, fd, its);
        return sc_error(ret);
}

/* mlibc's signalfd(fd, mask, flags) hands the caller's fd in through *fd
 * (-1 makes a new descriptor, another value re-masks that signalfd) and
 * takes the descriptor back out of it.  The mask is shifted like every mask
 * crossing the boundary (mlibc bit N-1 = kernel bit N). */
int Sysdeps<SignalfdCreate>::operator()(const sigset_t *mask, int flags, int *fd) {
        if(!mask)
                return EFAULT;
        uint64_t kset = 0;
        memcpy(&kset, mask, sizeof(kset));
        kset = mask_to_kernel(kset);
        auto ret = sys(PRISM_SYS_SIGNALFD4, *fd, &kset, 8, flags);
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<ThreadSigmask>::operator()(int how, const sigset_t *__restrict set,
                sigset_t *__restrict retrieve) {
        /* The kernel's blocked mask is per thread (phase 4.2), so the
         * thread-wide call and the process-wide one are the same word. */
        return prism_sigmask(how, set, retrieve);
}

/* ---- AF_UNIX stream sockets (kernel syscalls 90..102, user/fd/unix.rs) ----
 *
 * The kernel takes the Linux x86-64 layouts this port's abi-bits already
 * define (sockaddr_un, msghdr with 32-bit iovlen / controllen, the 16-byte
 * cmsghdr), so the words pass through untouched.  Only getsockname /
 * getpeername / accept differ in shape: the kernel's length is one in/out
 * word, mlibc's sysdeps split it into a maximum and an actual size. */

int Sysdeps<Socket>::operator()(int family, int type, int protocol, int *fd) {
        auto ret = sys(PRISM_SYS_SOCKET, family, type, protocol);
        if(int e = sc_error(ret); e)
                return e;
        *fd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Socketpair>::operator()(int domain, int type_and_flags, int proto, int *fds) {
        auto ret = sys(PRISM_SYS_SOCKETPAIR, domain, type_and_flags, proto, fds);
        return sc_error(ret);
}

int Sysdeps<Bind>::operator()(int fd, const struct sockaddr *addr_ptr, socklen_t addr_length) {
        auto ret = sys(PRISM_SYS_BIND, fd, addr_ptr, addr_length);
        return sc_error(ret);
}

int Sysdeps<Listen>::operator()(int fd, int backlog) {
        auto ret = sys(PRISM_SYS_LISTEN, fd, backlog);
        return sc_error(ret);
}

int Sysdeps<Accept>::operator()(int fd, int *newfd, struct sockaddr *addr_ptr,
                socklen_t *addr_length, int flags) {
        /* mlibc's flags are the Linux SOCK_* ones, which abi-bits/socket.h
         * defines and the kernel reads as such. */
        auto ret = sys(PRISM_SYS_ACCEPT4, fd, addr_ptr, addr_length, flags);
        if(int e = sc_error(ret); e)
                return e;
        *newfd = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Connect>::operator()(int fd, const struct sockaddr *addr_ptr, socklen_t addr_length) {
        auto ret = sys(PRISM_SYS_CONNECT, fd, addr_ptr, addr_length);
        return sc_error(ret);
}

int Sysdeps<MsgSend>::operator()(int fd, const struct msghdr *hdr, int flags, ssize_t *length) {
        auto ret = sys(PRISM_SYS_SENDMSG, fd, hdr, flags);
        if(int e = sc_error(ret); e)
                return e;
        *length = static_cast<ssize_t>(ret);
        return 0;
}

int Sysdeps<MsgRecv>::operator()(int fd, struct msghdr *hdr, int flags, ssize_t *length) {
        auto ret = sys(PRISM_SYS_RECVMSG, fd, hdr, flags);
        if(int e = sc_error(ret); e)
                return e;
        *length = static_cast<ssize_t>(ret);
        return 0;
}

int Sysdeps<Shutdown>::operator()(int sockfd, int how) {
        auto ret = sys(PRISM_SYS_SHUTDOWN, sockfd, how);
        return sc_error(ret);
}

int Sysdeps<Sockname>::operator()(int fd, struct sockaddr *addr_ptr,
                socklen_t max_addr_length, socklen_t *actual_length) {
        socklen_t len = max_addr_length;
        auto ret = sys(PRISM_SYS_GETSOCKNAME, fd, addr_ptr, &len);
        if(int e = sc_error(ret); e)
                return e;
        *actual_length = len;
        return 0;
}

int Sysdeps<Peername>::operator()(int fd, struct sockaddr *addr_ptr,
                socklen_t max_addr_length, socklen_t *actual_length) {
        socklen_t len = max_addr_length;
        auto ret = sys(PRISM_SYS_GETPEERNAME, fd, addr_ptr, &len);
        if(int e = sc_error(ret); e)
                return e;
        *actual_length = len;
        return 0;
}

int Sysdeps<GetSockopt>::operator()(int fd, int layer, int number,
                void *__restrict buffer, socklen_t *__restrict size) {
        auto ret = sys(PRISM_SYS_GETSOCKOPT, fd, layer, number, buffer, size);
        return sc_error(ret);
}

int Sysdeps<SetSockopt>::operator()(int fd, int layer, int number,
                const void *buffer, socklen_t size) {
        auto ret = sys(PRISM_SYS_SETSOCKOPT, fd, layer, number, buffer, size);
        return sc_error(ret);
}

/* IPv4 always is (the interface has a static default before any lease).
 * IPv6 is once a global address has a route: connecting a datagram socket
 * asks the kernel exactly that, and sends nothing. */
int Sysdeps<InetConfigured>::operator()(bool *ipv4, bool *ipv6) {
        struct sockaddr_in6 sin6 = {};
        sin6.sin6_family = AF_INET6;
        sin6.sin6_port = 0x3500; /* 53, big-endian */
        sin6.sin6_addr.s6_addr[0] = 0x20;
        *ipv4 = true;
        *ipv6 = false;
        auto fd = sys(PRISM_SYS_SOCKET, AF_INET6, SOCK_DGRAM | SOCK_CLOEXEC, 0);
        if(sc_error(fd))
                return 0;
        *ipv6 = !sc_error(sys(PRISM_SYS_CONNECT, fd, &sin6, sizeof(sin6)));
        sys(PRISM_SYS_CLOSE, fd);
        return 0;
}

/* ---- System V shared memory (kernel syscalls 141..144) ---- */

int Sysdeps<Shmget>::operator()(int *shm_id, key_t key, size_t size, int shmflg) {
        auto ret = sys(PRISM_SYS_SHMGET, key, size, shmflg);
        if(int e = sc_error(ret); e)
                return e;
        *shm_id = static_cast<int>(ret);
        return 0;
}

int Sysdeps<Shmat>::operator()(void **seg_start, int shmid, const void *shmaddr, int shmflg) {
        auto ret = sys(PRISM_SYS_SHMAT, shmid, shmaddr, shmflg);
        if(int e = sc_error(ret); e)
                return e;
        *seg_start = reinterpret_cast<void *>(ret);
        return 0;
}

int Sysdeps<Shmdt>::operator()(const void *shmaddr) {
        auto ret = sys(PRISM_SYS_SHMDT, shmaddr);
        return sc_error(ret);
}

/* IPC_STAT / SHM_STAT answer 0 or an index, so the result rides back in *idx. */
int Sysdeps<Shmctl>::operator()(int *idx, int shmid, int cmd, struct shmid_ds *buf) {
        auto ret = sys(PRISM_SYS_SHMCTL, shmid, cmd, buf);
        if(int e = sc_error(ret); e)
                return e;
        *idx = static_cast<int>(ret);
        return 0;
}

} // namespace mlibc