/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/* What java.base's network code finds on Linux in headers it does not name, and
 * the ioctls of sys/kern/src/user/fd/inet.rs that the C library does not. */
#ifndef PRISMOS_NET_H
#define PRISMOS_NET_H
#include <arpa/inet.h>
#include <net/if.h>
#include <netinet/in.h>
#include <sys/ioctl.h>

#ifndef SIOCGIFADDR
#define SIOCGIFADDR 0x8915
#endif
#ifndef SIOCGIFBRDADDR
#define SIOCGIFBRDADDR 0x8919
#endif
#ifndef SIOCGIFNETMASK
#define SIOCGIFNETMASK 0x891B
#endif
#ifndef SIOCGIFHWADDR
#define SIOCGIFHWADDR 0x8927
#endif
#endif
