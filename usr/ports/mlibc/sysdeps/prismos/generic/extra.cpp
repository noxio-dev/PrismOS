/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * The PrismOS sysdeps, second half: the calls mlibc 7.0.0 left to the port
 * (kernel syscalls 147..166) and the ones built in user space over calls the
 * kernel already had.  Compiled into libc only: ld.so has no use for them.
 */

#include <errno.h>
#include <limits.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netinet/in.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/random.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/statfs.h>
#include <sys/statvfs.h>
#include <sys/times.h>
#include <sys/uio.h>
#include <sys/wait.h>

#include <mlibc/all-sysdeps.hpp>
#include <mlibc/tcb.hpp>
#include <prismos/syscall.h>

/* <sys/ioctl.h> only has the first few of the family. */
#ifndef SIOCGIFBRDADDR
#define SIOCGIFBRDADDR 0x8919
#endif
#ifndef SIOCGIFNETMASK
#define SIOCGIFNETMASK 0x891B
#endif

namespace {

inline prism_sc_word_t scw(int x) { return x; }
inline prism_sc_word_t scw(unsigned int x) { return x; }
inline prism_sc_word_t scw(long x) { return x; }
inline prism_sc_word_t scw(unsigned long x) { return x; }
inline prism_sc_word_t scw(const void *x) { return reinterpret_cast<prism_sc_word_t>(x); }

template<typename... T>
long sys(long nr, T... args) {
	prism_sc_word_t w[] = {scw(args)..., 0, 0, 0, 0, 0, 0};
	return __do_syscall6(nr, w[0], w[1], w[2], w[3], w[4], w[5]);
}

/* -errno in [-4095, -1] is an error, anything else a result. */
inline int err(long ret) {
	return static_cast<unsigned long>(ret) > -4096UL ? static_cast<int>(-ret) : 0;
}

/* The answer of a call that returns a byte count. */
inline int counted(long ret, ssize_t *out) {
	if(int e = err(ret); e)
		return e;
	*out = ret;
	return 0;
}

constexpr size_t copyChunk = 16384;

} // namespace

namespace mlibc {

/* ---- positional and vectored I/O ---- */

int Sysdeps<Pread>::operator()(int fd, void *buf, size_t n, off_t off, ssize_t *bytes_read) {
	return counted(sys(PRISM_SYS_PREAD, fd, buf, n, off), bytes_read);
}

int Sysdeps<Pwrite>::operator()(int fd, const void *buf, size_t n, off_t off, ssize_t *bytes_written) {
	return counted(sys(PRISM_SYS_PWRITE, fd, buf, n, off), bytes_written);
}

/* No kernel readv.  One read() per iovec would block on the second one when a
 * pipe or a socket holds less than was asked, and would split datagrams, so
 * the usual sizes take a single read() through a buffer.  Past 64 KiB each
 * further read() is made only once poll() says it will not block. */
int Sysdeps<Readv>::operator()(int fd, const struct iovec *iovs, int iovc, ssize_t *bytes_read) {
	if(iovc < 0 || iovc > IOV_MAX)
		return EINVAL;
	size_t total = 0;
	int used = 0, last = 0;
	for(int i = 0; i < iovc; i++) {
		if(iovs[i].iov_len > static_cast<size_t>(SSIZE_MAX) - total)
			return EINVAL;
		total += iovs[i].iov_len;
		if(iovs[i].iov_len) {
			used++;
			last = i;
		}
	}
	if(used <= 1)
		return counted(sys(PRISM_SYS_READ, fd, used ? iovs[last].iov_base : nullptr, total), bytes_read);

	if(total <= 65536) {
		char small[4096];
		char *buf = small;
		if(total > sizeof(small)) {
			void *p = mmap(nullptr, total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
			if(p == MAP_FAILED)
				return ENOMEM;
			buf = static_cast<char *>(p);
		}
		int e = counted(sys(PRISM_SYS_READ, fd, buf, total), bytes_read);
		if(!e) {
			size_t left = *bytes_read;
			const char *from = buf;
			for(int i = 0; left && i < iovc; i++) {
				size_t k = iovs[i].iov_len < left ? iovs[i].iov_len : left;
				memcpy(iovs[i].iov_base, from, k);
				from += k;
				left -= k;
			}
		}
		if(buf != small)
			munmap(buf, total);
		return e;
	}

	ssize_t done = 0;
	for(int i = 0; i < iovc; i++) {
		if(!iovs[i].iov_len)
			continue;
		if(done) {
			struct pollfd p = {fd, POLLIN, 0};
			if(sys(PRISM_SYS_POLL, &p, 1, 0) <= 0)
				break;
		}
		long r = sys(PRISM_SYS_READ, fd, iovs[i].iov_base, iovs[i].iov_len);
		if(int e = err(r); e) {
			if(done)
				break;
			return e;
		}
		done += r;
		if(static_cast<size_t>(r) < iovs[i].iov_len)
			break;
	}
	*bytes_read = done;
	return 0;
}

namespace {

/* The loop behind sendfile() and copy_file_range().  A null offset means the
 * descriptor's own position; whatever was read but could not be written is
 * given back, so the input never loses a byte. */
int copy_loop(int in, off_t *in_off, int out, off_t *out_off, size_t count, ssize_t *copied) {
	char buf[copyChunk];
	size_t done = 0;
	int e = 0;
	while(done < count) {
		size_t want = count - done < sizeof(buf) ? count - done : sizeof(buf);
		long r = in_off ? sys(PRISM_SYS_PREAD, in, buf, want, *in_off + static_cast<off_t>(done))
				: sys(PRISM_SYS_READ, in, buf, want);
		if((e = err(r)) || !r)
			break;
		long put = 0;
		while(put < r) {
			long w = out_off ? sys(PRISM_SYS_PWRITE, out, buf + put, static_cast<size_t>(r - put),
						*out_off + static_cast<off_t>(done) + put)
					 : sys(PRISM_SYS_WRITE, out, buf + put, static_cast<size_t>(r - put));
			if((e = err(w)) || !w)
				break;
			put += w;
		}
		done += put;
		if(put < r) {
			if(!in_off)
				sys(PRISM_SYS_LSEEK, in, put - r, SEEK_CUR);
			break;
		}
	}
	if(e && !done)
		return e;
	if(in_off)
		*in_off += done;
	if(out_off)
		*out_off += done;
	*copied = done;
	return 0;
}

} // namespace

int Sysdeps<Sendfile>::operator()(int outfd, int infd, off_t *offset, size_t count, ssize_t *out) {
	/* The input must be a file (Linux: something mmap-able). */
	if(err(sys(PRISM_SYS_LSEEK, infd, 0L, SEEK_CUR)) == ESPIPE)
		return EINVAL;
	return copy_loop(infd, offset, outfd, nullptr, count, out);
}

int Sysdeps<CopyFileRange>::operator()(int fd_in, off_t *off_in, int fd_out, off_t *off_out,
		size_t count, unsigned int flags, ssize_t *bytes_copied) {
	if(flags)
		return EINVAL;
	if(err(sys(PRISM_SYS_LSEEK, fd_in, 0L, SEEK_CUR)) || err(sys(PRISM_SYS_LSEEK, fd_out, 0L, SEEK_CUR)))
		return EINVAL;
	return copy_loop(fd_in, off_in, fd_out, off_out, count, bytes_copied);
}

int Sysdeps<Flock>::operator()(int fd, int options) { return err(sys(PRISM_SYS_FLOCK, fd, options)); }

int Sysdeps<Fstatfs>::operator()(int fd, struct statfs *buf) {
	return err(sys(PRISM_SYS_FSTATFS, fd, buf));
}

int Sysdeps<Fstatvfs>::operator()(int fd, struct statvfs *out) {
	struct statfs s;
	if(int e = err(sys(PRISM_SYS_FSTATFS, fd, &s)); e)
		return e;
	memset(out, 0, sizeof(*out));
	out->f_bsize = s.f_bsize;
	out->f_frsize = s.f_frsize ? s.f_frsize : s.f_bsize;
	out->f_blocks = s.f_blocks;
	out->f_bfree = s.f_bfree;
	out->f_bavail = s.f_bavail;
	out->f_files = s.f_files;
	out->f_ffree = s.f_ffree;
	out->f_favail = s.f_ffree;
	memcpy(&out->f_fsid, &s.f_fsid, sizeof(out->f_fsid));
	out->f_flag = s.f_flags;
	out->f_namemax = s.f_namelen;
	return 0;
}

int Sysdeps<Mknodat>::operator()(int dirfd, const char *path, int mode, int dev) {
	return err(sys(PRISM_SYS_MKNODAT, dirfd, path, mode, dev));
}

int Sysdeps<Mkfifoat>::operator()(int dirfd, const char *path, mode_t mode) {
	return err(sys(PRISM_SYS_MKNODAT, dirfd, path, static_cast<int>((mode & 07777) | S_IFIFO), 0));
}

int Sysdeps<Chroot>::operator()(const char *path) { return err(sys(PRISM_SYS_CHROOT, path)); }

int Sysdeps<Msync>::operator()(void *addr, size_t length, int flags) {
	return err(sys(PRISM_SYS_MSYNC, addr, length, flags));
}

/* ---- signals: signal N is bit N-1 here, bit N in the kernel ---- */

int Sysdeps<Sigsuspend>::operator()(const sigset_t *set) {
	uint64_t k;
	memcpy(&k, set, sizeof(k));
	k <<= 1;
	return err(sys(PRISM_SYS_SIGSUSPEND, &k));
}

int Sysdeps<Pause>::operator()() {
	sigset_t cur;
	if(int e = sysdep<Sigprocmask>(SIG_BLOCK, nullptr, &cur); e)
		return e;
	return sysdep<Sigsuspend>(&cur);
}

int Sysdeps<Sigpending>::operator()(sigset_t *set) {
	uint64_t k = 0;
	if(int e = err(sys(PRISM_SYS_SIGPENDING, &k)); e)
		return e;
	k >>= 1;
	memset(set, 0, sizeof(*set));
	memcpy(set, &k, sizeof(k));
	return 0;
}

int Sysdeps<Sigqueue>::operator()(pid_t pid, int sig, const union sigval val) {
	return err(sys(PRISM_SYS_SIGQUEUE, pid, sig, val.sival_ptr));
}

/* ---- processes ---- */

int Sysdeps<Waitid>::operator()(idtype_t idtype, id_t id, siginfo_t *info, int options) {
	return err(sys(PRISM_SYS_WAITID, static_cast<int>(idtype), id, info, options));
}

int Sysdeps<Times>::operator()(struct tms *tms, clock_t *out) {
	auto ticks = [](const struct timeval &t) -> clock_t { return t.tv_sec * 100 + t.tv_usec / 10000; };
	if(tms) {
		struct rusage self, kids;
		if(int e = sysdep<GetRusage>(RUSAGE_SELF, &self); e)
			return e;
		if(int e = sysdep<GetRusage>(RUSAGE_CHILDREN, &kids); e)
			return e;
		tms->tms_utime = ticks(self.ru_utime);
		tms->tms_stime = ticks(self.ru_stime);
		tms->tms_cutime = ticks(kids.ru_utime);
		tms->tms_cstime = ticks(kids.ru_stime);
	}
	time_t s;
	long ns;
	if(int e = sysdep<ClockGet>(CLOCK_MONOTONIC, &s, &ns); e)
		return e;
	*out = s * 100 + ns / 10000000; /* sysconf(_SC_CLK_TCK) is 100 */
	return 0;
}

int Sysdeps<GetPriority>::operator()(int which, id_t who, int *value) {
	long r = sys(PRISM_SYS_GETPRIORITY, which, who);
	if(int e = err(r); e)
		return e;
	*value = 20 - static_cast<int>(r);
	return 0;
}

int Sysdeps<SetPriority>::operator()(int which, id_t who, int prio) {
	return err(sys(PRISM_SYS_SETPRIORITY, which, who, prio));
}

int Sysdeps<Nice>::operator()(int nice, int *new_nice) {
	int cur;
	if(int e = sysdep<GetPriority>(PRIO_PROCESS, 0, &cur); e)
		return e;
	long want = static_cast<long>(cur) + nice;
	want = want < -20 ? -20 : want > 19 ? 19 : want;
	if(int e = sysdep<SetPriority>(PRIO_PROCESS, 0, static_cast<int>(want)); e)
		return e == EACCES ? EPERM : e;
	*new_nice = static_cast<int>(want);
	return 0;
}

int Sysdeps<SetReuid>::operator()(uid_t r, uid_t e) { return err(sys(PRISM_SYS_SETREUID, r, e)); }
int Sysdeps<SetRegid>::operator()(gid_t r, gid_t e) { return err(sys(PRISM_SYS_SETREGID, r, e)); }
int Sysdeps<SetResuid>::operator()(uid_t r, uid_t e, uid_t s) { return err(sys(PRISM_SYS_SETRESUID, r, e, s)); }
int Sysdeps<SetResgid>::operator()(gid_t r, gid_t e, gid_t s) { return err(sys(PRISM_SYS_SETRESGID, r, e, s)); }

/* ---- scheduling: one CPU, one policy (SCHED_OTHER) ---- */

namespace {

int check_pid(pid_t pid) {
	if(pid < 0)
		return EINVAL;
	return pid ? err(sys(PRISM_SYS_KILL, pid, 0)) : 0;
}

/* SCHED_OTHER / BATCH / IDLE take priority 0 and change nothing; the
 * real-time policies are refused the way an unprivileged Linux process is. */
int check_policy(int policy, const struct sched_param *param) {
	switch(policy) {
	case SCHED_OTHER: case SCHED_BATCH: case SCHED_IDLE:
		return param->sched_priority ? EINVAL : 0;
	case SCHED_FIFO: case SCHED_RR:
		return EPERM;
	default:
		return EINVAL;
	}
}

} // namespace

int Sysdeps<GetScheduler>::operator()(pid_t pid, int *policy) {
	*policy = SCHED_OTHER;
	return check_pid(pid);
}

int Sysdeps<SetScheduler>::operator()(pid_t pid, int policy, const struct sched_param *param) {
	if(int e = check_pid(pid); e)
		return e;
	return check_policy(policy, param);
}

int Sysdeps<GetParam>::operator()(pid_t pid, struct sched_param *param) {
	memset(param, 0, sizeof(*param));
	return check_pid(pid);
}

int Sysdeps<SetParam>::operator()(pid_t pid, const struct sched_param *param) {
	if(int e = check_pid(pid); e)
		return e;
	return check_policy(SCHED_OTHER, param);
}

int Sysdeps<GetSchedparam>::operator()(void *, int *policy, struct sched_param *param) {
	*policy = SCHED_OTHER;
	memset(param, 0, sizeof(*param));
	return 0;
}

int Sysdeps<SetSchedparam>::operator()(void *, int policy, const struct sched_param *param) {
	return check_policy(policy, param);
}

int Sysdeps<GetMaxPriority>::operator()(int policy, int *out) {
	switch(policy) {
	case SCHED_FIFO: case SCHED_RR: *out = 99; return 0;
	case SCHED_OTHER: case SCHED_BATCH: case SCHED_IDLE: *out = 0; return 0;
	default: return EINVAL;
	}
}

int Sysdeps<GetMinPriority>::operator()(int policy, int *out) {
	if(int e = sysdep<GetMaxPriority>(policy, out); e)
		return e;
	*out = *out ? 1 : 0;
	return 0;
}

int Sysdeps<Getcpu>::operator()(int *cpu) {
	*cpu = 0;
	return 0;
}

/* The kernel's affinity calls look a pid or a tid up in the same table. */
int Sysdeps<GetThreadaffinity>::operator()(pid_t tid, size_t cpusetsize, cpu_set_t *mask) {
	return sysdep<GetAffinity>(tid, cpusetsize, mask);
}

int Sysdeps<SetThreadaffinity>::operator()(pid_t tid, size_t cpusetsize, const cpu_set_t *mask) {
	return sysdep<SetAffinity>(tid, cpusetsize, mask);
}

/* ---- clocks and timers ---- */

int Sysdeps<ClockSet>::operator()(int clock, time_t secs, long nanos) {
	struct timespec ts = {};
	ts.tv_sec = secs;
	ts.tv_nsec = nanos;
	return err(sys(PRISM_SYS_CLOCK_SETTIME, clock, &ts));
}

/* A timer_t is the kernel's id.  SIGEV_THREAD would need a helper thread per
 * timer, which this port does not have: ENOTSUP. */
int Sysdeps<TimerCreate>::operator()(clockid_t clk, struct sigevent *__restrict evp, timer_t *__restrict res) {
	struct {
		uint64_t value;
		int32_t notify, signo;
		uint64_t tid;
	} ev = {};
	if(evp) {
		if(evp->sigev_notify == SIGEV_THREAD)
			return ENOTSUP;
		memcpy(&ev.value, &evp->sigev_value, sizeof(ev.value));
		ev.notify = evp->sigev_notify;
		ev.signo = evp->sigev_signo;
		if(evp->sigev_notify == SIGEV_THREAD_ID)
			ev.tid = evp->sigev_notify_thread_id;
	}
	uint64_t id = 0;
	if(int e = err(sys(PRISM_SYS_TIMER_CREATE, clk, evp ? &ev : nullptr, &id)); e)
		return e;
	*res = reinterpret_cast<timer_t>(id);
	return 0;
}

int Sysdeps<TimerSettime>::operator()(timer_t t, int flags, const struct itimerspec *__restrict val,
		struct itimerspec *__restrict old) {
	return err(sys(PRISM_SYS_TIMER_SETTIME, t, flags, val, old));
}

int Sysdeps<TimerGettime>::operator()(timer_t t, struct itimerspec *val) {
	return err(sys(PRISM_SYS_TIMER_GETTIME, t, val));
}

int Sysdeps<TimerDelete>::operator()(timer_t t) { return err(sys(PRISM_SYS_TIMER_DELETE, t)); }

int Sysdeps<TimerGetoverrun>::operator()(timer_t t, int *out) {
	long r = sys(PRISM_SYS_TIMER_GETOVERRUN, t);
	if(int e = err(r); e)
		return e;
	*out = static_cast<int>(r);
	return 0;
}

/* ---- network interfaces, over the SIOCGIF* ioctls ---- */

namespace {

struct InetSocket {
	int fd;
	InetSocket() : fd(socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0)) {}
	~InetSocket() {
		if(fd >= 0)
			close(fd);
	}
	bool ask(unsigned long req, const char *name, struct ifreq *r) const {
		memset(r, 0, sizeof(*r));
		strlcpy(r->ifr_name, name, IFNAMSIZ);
		return ioctl(fd, req, r) == 0;
	}
};

constexpr int maxIfs = 32;

/* The interfaces, in the kernel's order; returns how many, -1 on error. */
int list_ifs(const InetSocket &s, struct ifreq (&ifs)[maxIfs]) {
	if(s.fd < 0)
		return -1;
	struct ifconf c = {};
	c.ifc_len = sizeof(ifs);
	c.ifc_req = ifs;
	if(ioctl(s.fd, SIOCGIFCONF, &c))
		return -1;
	return c.ifc_len / static_cast<int>(sizeof(struct ifreq));
}

struct IfEntry {
	struct ifaddrs ifa;
	char name[IFNAMSIZ];
	struct sockaddr_storage addr, mask, broad;
};

IfEntry *append(struct ifaddrs ***tail, const char *name, unsigned flags) {
	auto e = static_cast<IfEntry *>(calloc(1, sizeof(IfEntry)));
	if(!e)
		return nullptr;
	strlcpy(e->name, name, sizeof(e->name));
	e->ifa.ifa_name = e->name;
	e->ifa.ifa_flags = flags;
	**tail = &e->ifa;
	*tail = &e->ifa.ifa_next;
	return e;
}

unsigned if_flags_of(const InetSocket &s, const char *name) {
	struct ifreq r;
	return s.ask(SIOCGIFFLAGS, name, &r) ? static_cast<unsigned short>(r.ifr_flags) : 0;
}

/* The IPv6 addresses: /proc/if_inet6, one "address index prefix scope flags
 * name" line each, all hexadecimal. */
bool append_inet6(const InetSocket &s, struct ifaddrs ***tail) {
	FILE *f = fopen("/proc/if_inet6", "re");
	if(!f)
		return true;
	char line[256];
	bool ok = true;
	while(ok && fgets(line, sizeof(line), f)) {
		char hex[33], name[17];
		unsigned idx, plen, scope, fl;
		if(sscanf(line, "%32s %x %x %x %x %16s", hex, &idx, &plen, &scope, &fl, name) != 6
				|| strlen(hex) != 32 || plen > 128)
			continue;
		auto e = append(tail, name, if_flags_of(s, name));
		if(!e) {
			ok = false;
			break;
		}
		auto a = reinterpret_cast<struct sockaddr_in6 *>(&e->addr);
		auto m = reinterpret_cast<struct sockaddr_in6 *>(&e->mask);
		a->sin6_family = m->sin6_family = AF_INET6;
		for(int i = 0; i < 16; i++) {
			char two[3] = {hex[2 * i], hex[2 * i + 1], 0};
			a->sin6_addr.s6_addr[i] = static_cast<uint8_t>(strtoul(two, nullptr, 16));
			int bits = static_cast<int>(plen) - 8 * i;
			m->sin6_addr.s6_addr[i] = bits >= 8 ? 0xff : bits <= 0 ? 0 : static_cast<uint8_t>(0xff00 >> bits);
		}
		if(a->sin6_addr.s6_addr[0] == 0xfe && (a->sin6_addr.s6_addr[1] & 0xc0) == 0x80)
			a->sin6_scope_id = idx;
		e->ifa.ifa_addr = reinterpret_cast<struct sockaddr *>(a);
		e->ifa.ifa_netmask = reinterpret_cast<struct sockaddr *>(m);
	}
	fclose(f);
	return ok;
}

} // namespace

int Sysdeps<Getifaddrs>::operator()(struct ifaddrs **out) {
	InetSocket s;
	struct ifreq ifs[maxIfs];
	int n = list_ifs(s, ifs);
	if(n < 0)
		return errno;
	struct ifaddrs *head = nullptr, **tail = &head;
	bool ok = true;
	for(int i = 0; ok && i < n; i++) {
		unsigned flags = if_flags_of(s, ifs[i].ifr_name);
		auto e = append(&tail, ifs[i].ifr_name, flags);
		if(!(ok = e != nullptr))
			break;
		auto in = reinterpret_cast<struct sockaddr_in *>(&ifs[i].ifr_addr);
		if(!in->sin_addr.s_addr)
			continue; /* no address yet: the interface alone, ifa_addr null */
		memcpy(&e->addr, in, sizeof(*in));
		e->ifa.ifa_addr = reinterpret_cast<struct sockaddr *>(&e->addr);
		struct ifreq r;
		if(s.ask(SIOCGIFNETMASK, ifs[i].ifr_name, &r)) {
			memcpy(&e->mask, &r.ifr_netmask, sizeof(*in));
			e->ifa.ifa_netmask = reinterpret_cast<struct sockaddr *>(&e->mask);
		}
		if((flags & IFF_BROADCAST) && s.ask(SIOCGIFBRDADDR, ifs[i].ifr_name, &r)) {
			memcpy(&e->broad, &r.ifr_broadaddr, sizeof(*in));
			e->ifa.ifa_broadaddr = reinterpret_cast<struct sockaddr *>(&e->broad);
			e->ifa.ifa_dstaddr = e->ifa.ifa_broadaddr; /* a union elsewhere */
		}
	}
	if(!ok || !append_inet6(s, &tail)) {
		sysdep<Freeifaddrs>(head);
		return ENOMEM;
	}
	*out = head;
	return 0;
}

void Sysdeps<Freeifaddrs>::operator()(struct ifaddrs *ifa) {
	while(ifa) {
		auto next = ifa->ifa_next;
		free(ifa); /* the first member of its IfEntry */
		ifa = next;
	}
}

int Sysdeps<IfNametoindex>::operator()(const char *name, unsigned int *ret) {
	InetSocket s;
	struct ifreq r;
	if(s.fd < 0 || !s.ask(SIOCGIFINDEX, name, &r))
		return errno;
	*ret = r.ifr_ifindex;
	return 0;
}

int Sysdeps<IfIndextoname>::operator()(unsigned int index, char *name) {
	InetSocket s;
	struct ifreq ifs[maxIfs], r;
	int n = list_ifs(s, ifs);
	if(n < 0)
		return errno;
	for(int i = 0; i < n; i++) {
		if(s.ask(SIOCGIFINDEX, ifs[i].ifr_name, &r) && static_cast<unsigned>(r.ifr_ifindex) == index) {
			memcpy(name, ifs[i].ifr_name, IF_NAMESIZE);
			return 0;
		}
	}
	return ENXIO;
}

int Sysdeps<IfNameindex>::operator()(struct if_nameindex **out) {
	InetSocket s;
	struct ifreq ifs[maxIfs], r;
	int n = list_ifs(s, ifs);
	if(n < 0)
		return errno;
	/* One block: the array, then the names. */
	auto list = static_cast<struct if_nameindex *>(calloc(n + 1, sizeof(struct if_nameindex) + IF_NAMESIZE));
	if(!list)
		return ENOBUFS;
	auto names = reinterpret_cast<char *>(list + n + 1);
	int k = 0;
	for(int i = 0; i < n; i++) {
		if(!s.ask(SIOCGIFINDEX, ifs[i].ifr_name, &r))
			continue;
		list[k].if_index = r.ifr_ifindex;
		list[k].if_name = names + k * IF_NAMESIZE;
		memcpy(list[k].if_name, ifs[i].ifr_name, IF_NAMESIZE);
		k++;
	}
	*out = list;
	return 0;
}

void Sysdeps<IfFreeNameindex>::operator()(struct if_nameindex *list) { free(list); }

} // namespace mlibc

/* ---- functions mlibc 7.0.0 does not have ---- */

/* syscall(): PrismOS numbers (<sys/syscall.h>), not Linux's. */
extern "C" long syscall(long nr, ...) {
	va_list ap;
	va_start(ap, nr);
	long a[6];
	for(auto &x : a)
		x = va_arg(ap, long);
	va_end(ap);
	/* Not __do_syscall_ret(): libc.a holds ld.so's copy of syscall.cpp too,
	 * which lacks it, and a static link would pull both. */
	long r = __do_syscall6(nr, a[0], a[1], a[2], a[3], a[4], a[5]);
	if(int e = err(r); e) {
		errno = e;
		return -1;
	}
	return r;
}

/* arc4random(): straight from the kernel's generator, no state to protect
 * across fork.  It cannot fail (getrandom only does on a bad pointer). */
extern "C" void arc4random_buf(void *buf, size_t n) {
	auto p = static_cast<unsigned char *>(buf);
	while(n) {
		long r = sys(PRISM_SYS_GETRANDOM, p, n, 0);
		if(r == -EINTR)
			continue;
		if(r <= 0)
			abort();
		p += r;
		n -= r;
	}
}

extern "C" uint32_t arc4random(void) {
	uint32_t v;
	arc4random_buf(&v, sizeof(v));
	return v;
}

extern "C" uint32_t arc4random_uniform(uint32_t bound) {
	if(bound < 2)
		return 0;
	/* Reject the first 2^32 mod bound values: the rest split evenly. */
	uint32_t min = -bound % bound, v;
	do
		v = arc4random();
	while(v < min);
	return v % bound;
}
