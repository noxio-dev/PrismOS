/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/* PrismOS's futex system call: sys/kern/src/user/futex.rs. */
#ifndef PRISM_LINUX_FUTEX_H
#define PRISM_LINUX_FUTEX_H
#define SYS_futex 37
#define FUTEX_WAIT_PRIVATE (0 | 128)
#define FUTEX_WAKE_PRIVATE (1 | 128)
#endif
