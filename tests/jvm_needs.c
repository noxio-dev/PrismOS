/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * What a Java virtual machine asks of the kernel and the C library, checked
 * without one (jvm_needs_test.py runs it on PrismOS).  Prints PASS or FAIL per
 * check; the exit status is the number of failures.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <link.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>

#define GiB (1ul << 30)
#define RESERVE (MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE)

static int failures;
static void check(const char *name, int ok)
{
	printf("%s %s\n", ok ? "PASS" : "FAIL", name);
	fflush(stdout);
	failures += !ok;
}

static double now(void)
{
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec + t.tv_nsec / 1e9;
}

static void heap(void)
{
	/* reserved at once, used a piece at a time */
	char *h = mmap(NULL, 8 * GiB, PROT_NONE, RESERVE, -1, 0);
	check("reserve 8 GiB", h != MAP_FAILED);
	if (h == MAP_FAILED)
		return;
	char *part = h + 5 * GiB;
	check("commit inside", mmap(part, 64 << 20, PROT_READ | PROT_WRITE, RESERVE | MAP_FIXED, -1, 0) == part);
	part[0] = 1, part[(64 << 20) - 1] = 2;
	check("uncommit", mmap(part, 64 << 20, PROT_NONE, RESERVE | MAP_FIXED, -1, 0) == part);
	mmap(part, 4096, PROT_READ | PROT_WRITE, RESERVE | MAP_FIXED, -1, 0);
	check("committed again: zeros", part[0] == 0);
	double t = now();
	int bad = mprotect(h, 8 * GiB, PROT_READ | PROT_WRITE) | mprotect(h, 8 * GiB, PROT_NONE);
	check("protect 8 GiB", !bad && now() - t < 0.1);
	t = now();
	check("release 8 GiB", !munmap(h, 8 * GiB) && now() - t < 0.1);

	char *hint = h + 100 * GiB;
	char *a = mmap(hint, 1 << 20, PROT_READ, RESERVE, -1, 0);
	char *b = mmap(hint, 1 << 20, PROT_READ, RESERVE, -1, 0);
	check("a free address is given", a == hint);
	check("a taken one is not", b != MAP_FAILED && b != hint);
}

/* a null check that the compiled code leaves to the processor, a stack banging,
 * a safepoint poll: the handler looks at the address and moves the thread on */
static volatile uintptr_t fault_at;
static void on_fault(int sig, siginfo_t *si, void *p)
{
	ucontext_t *uc = p;
	(void)sig;
	fault_at = (uintptr_t)si->si_addr;
	uc->uc_mcontext.gregs[REG_RIP] += 2;	/* over `mov (%rax), %eax` */
	uc->uc_mcontext.gregs[REG_RBX] = 77;
}

static long poll_at(void *p)
{
	long rbx = 0;
	__asm__ volatile("mov (%%rax), %%eax" : "+b"(rbx), "+a"(p) : : "memory");
	return rbx;
}

static void faults(void)
{
	static char alt[64 << 10];
	stack_t ss = { .ss_sp = alt, .ss_size = sizeof(alt) };
	struct sigaction sa = { .sa_sigaction = on_fault, .sa_flags = SA_SIGINFO | SA_ONSTACK | SA_RESTART };
	sigaltstack(&ss, NULL);
	sigaction(SIGSEGV, &sa, NULL);
	sigaction(SIGBUS, &sa, NULL);
	fault_at = 1;
	check("null access: caught, moved on", poll_at((void *)8) == 77 && fault_at == 8);
	char *page = mmap(NULL, 4096, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	mprotect(page, 4096, PROT_NONE);
	check("polling page", poll_at(page) == 77 && fault_at == (uintptr_t)page);
	mprotect(page, 4096, PROT_READ);
	check("polling page, allowed", poll_at(page) == 0);
	double t = now();
	mprotect(page, 4096, PROT_NONE);
	for (int i = 0; i < 100000; i++)
		poll_at(page);
	printf("     a fault and back: %.1f us\n", (now() - t) * 10);
}

static void code(void)
{
	/* the code cache: written and run at the same time */
	unsigned char *c = mmap(NULL, 48 << 20, PROT_NONE, RESERVE, -1, 0);
	mmap(c, 1 << 20, PROT_READ | PROT_WRITE | PROT_EXEC, RESERVE | MAP_FIXED, -1, 0);
	int sum = 0;
	for (int i = 0; i < 1000; i++) {
		unsigned char ret[] = { 0xb8, i, i >> 8, 0, 0, 0xc3 };	/* mov $i, %eax; ret */
		memcpy(c, ret, sizeof(ret));
		sum += ((int (*)(void))c)();
	}
	check("code written while it runs", sum == 499500);
}

static pthread_mutex_t m = PTHREAD_MUTEX_INITIALIZER;
static double wait_for(double s)
{
	pthread_cond_t c;
	pthread_condattr_t a;
	struct timespec until;
	pthread_condattr_init(&a);
	pthread_condattr_setclock(&a, CLOCK_MONOTONIC);
	pthread_cond_init(&c, &a);
	double from = now(), to = from + s;
	until.tv_sec = (long)to, until.tv_nsec = (long)((to - (long)to) * 1e9);
	pthread_mutex_lock(&m);
	int r = pthread_cond_timedwait(&c, &m, &until);
	pthread_mutex_unlock(&m);
	return r == ETIMEDOUT ? now() - from : -1;
}

static void *sleeper(void *p)
{
	*(double *)p = wait_for(12);
	return NULL;
}

static volatile int stopped;
static void on_stop(int sig) { (void)sig; stopped++; }
static void *spin(void *p)
{
	while (!stopped)
		;
	return p;
}

static void *own_stack(void *p)
{
	pthread_attr_t a;
	void *lo;
	size_t size, guard;
	char here;
	*(int *)p = !pthread_getattr_np(pthread_self(), &a) && !pthread_attr_getstack(&a, &lo, &size)
		&& !pthread_attr_getguardsize(&a, &guard) && size >= (1 << 20) && &here > (char *)lo && &here < (char *)lo + size;
	/* the JVM protects the end of the stack by itself */
	*(int *)p += 2 * !mprotect((char *)(((uintptr_t)lo + 4095) & -4096), 16384, PROT_NONE);
	mprotect((char *)(((uintptr_t)lo + 4095) & -4096), 16384, PROT_READ | PROT_WRITE);
	return NULL;
}

static void threads(void)
{
	pthread_t t, many[200];
	double slept = 0;
	int own = 0, started = 0;
	pthread_attr_t a;
	pthread_create(&t, NULL, sleeper, &slept);

	double d = wait_for(0.0005);
	check("a wait of 0.5 ms", d >= 0.0005 && d < 0.05);
	pthread_attr_init(&a);
	pthread_attr_setstacksize(&a, 1 << 20);
	pthread_attr_setguardsize(&a, 0);
	pthread_t own_t;
	pthread_create(&own_t, &a, own_stack, &own);
	pthread_join(own_t, NULL);
	check("a thread knows its stack", own & 1);
	check("and protects its end", own & 2);

	for (int i = 0; i < 200; i++)
		started += !pthread_create(&many[i], &a, spin, NULL);
	signal(SIGUSR2, on_stop);
	check("200 threads", started == 200);
	check("a signal to one of them", !pthread_kill(many[100], SIGUSR2));
	for (int i = 0; i < started; i++)
		pthread_join(many[i], NULL);
	struct timespec cpu;
	check("a thread's processor time", !clock_gettime(CLOCK_THREAD_CPUTIME_ID, &cpu));
	pthread_join(t, NULL);
	printf("     12 s: %.3f\n", slept);
	check("a wait of 12 s", slept >= 12 && slept < 12.5);
}

static int count(struct dl_phdr_info *i, size_t n, void *p) { (void)i, (void)n; ++*(int *)p; return 0; }

static void libraries(void)
{
	Dl_info i;
	int n = 0;
	check("dladdr", dladdr((void *)printf, &i) && i.dli_sname && strstr(i.dli_sname, "printf") && i.dli_fbase);
	dl_iterate_phdr(count, &n);
	check("dl_iterate_phdr", n >= 2);
	check("RTLD_DEFAULT", dlsym(RTLD_DEFAULT, "malloc") != NULL);
	FILE *f = fopen("/proc/self/maps", "r");
	char line[512];
	int stack = 0;
	while (f && fgets(line, sizeof(line), f)) {
		unsigned long lo, hi;
		if (sscanf(line, "%lx-%lx", &lo, &hi) == 2 && (unsigned long)&stack >= lo && (unsigned long)&stack < hi)
			stack = 1;
	}
	check("/proc/self/maps has the stack", stack);
	check("pages and processors", sysconf(_SC_PHYS_PAGES) > 0 && sysconf(_SC_AVPHYS_PAGES) > 0
	      && sysconf(_SC_NPROCESSORS_ONLN) > 0 && sysconf(_SC_NPROCESSORS_CONF) > 0);
}

int main(void)
{
	heap();
	faults();
	code();
	threads();
	libraries();
	printf("jvm_needs: %d fail%s\n", failures, "ed");
	return failures;
}
