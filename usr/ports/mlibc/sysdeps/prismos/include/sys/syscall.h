#ifndef _SYS_SYSCALL_H
#define _SYS_SYSCALL_H

/*
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * The numbers syscall(2) takes on PrismOS: the kernel's own, not Linux's
 * (docs/SYSCALLS.md).  Only the calls whose arguments and results are exactly
 * Linux's have a name here, so that a program testing `#ifdef SYS_xxx` never
 * reaches a call that behaves differently.  Left out on purpose: SYS_futex
 * (a wait is capped at 10 s), SYS_open* (other O_* values).
 */

#define SYS_getpid 2
#define SYS_getrandom 73
#define SYS_gettid 105
#define SYS_tgkill 108

#define __NR_getpid SYS_getpid
#define __NR_getrandom SYS_getrandom
#define __NR_gettid SYS_gettid
#define __NR_tgkill SYS_tgkill

#endif /* _SYS_SYSCALL_H */
