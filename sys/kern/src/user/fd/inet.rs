// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// AF_INET and AF_INET6 sockets: the syscall half (net/ holds the stack, net/tcp_core.rs
// the TCP state machine).  Three kinds:
//
//   SOCK_STREAM            TCP: connect, bind, listen, accept, send, recv.
//   SOCK_DGRAM             UDP: bind, connect, sendto, recvfrom.
//   SOCK_DGRAM + IPPROTO_ICMP / IPPROTO_ICMPV6
//                          a "ping socket" (as on Linux): send an ICMP echo
//                          request message, receive the echo replies that
//                          carry the same identifier.  No raw sockets.
//
// An AF_INET6 socket also speaks IPv4 through mapped addresses
// (::ffff:a.b.c.d) unless IPV6_V6ONLY is set, as on Linux.
//
// The socket syscalls 90-102 land here first (`sys_socket` ... `sys_setsockopt`
// below) and are handed to user/fd/unix.rs when the descriptor is an AF_UNIX
// socket.  A blocked call parks until a packet comes, 10 ms at most, `net::pump()`s
// and re-checks; signals interrupt it (EINTR), O_NONBLOCK
// and MSG_DONTWAIT turn it into EAGAIN, SO_RCVTIMEO / SO_SNDTIMEO bound it.
// A blocking connect() is bounded by TCP's own retransmission limit (~40 s).
//
// Also here: the SIOCGIF* ioctls `ifconfig` uses (any socket descriptor
// answers them) and the root-only SIOCSIFADDR / SIOCSIFNETMASK / SIOCADDRT.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use super::{copy_in, copy_out, park_once, uptime_ms, unix, FileDesc, Kind};
use super::{EAGAIN, EINTR, EMFILE};
use crate::fs::vfs::{O_NONBLOCK, O_READ, O_WRITE};
use crate::net::net_core::{Ip, Ip4};
use crate::net::tcp_core::{self, Family, Read};
use crate::net::{self, IfInfo};
use crate::user::process;
use crate::user::signal;
use crate::user::usermode::{EBADF, EFAULT, EINVAL};

const EPERM: i64 = 1;
const ENOTTY: i64 = 25;
const EPIPE: i64 = 32;
const ENOTSOCK: i64 = 88;
const EDESTADDRREQ: i64 = 89;
const EMSGSIZE: i64 = 90;
const ENOPROTOOPT: i64 = 92;
const EPROTONOSUPPORT: i64 = 93;
const ESOCKTNOSUPPORT: i64 = 94;
const EOPNOTSUPP: i64 = 95;
const EAFNOSUPPORT: i64 = 97;
const EADDRNOTAVAIL: i64 = 99;
const ENETUNREACH: i64 = 101;
const EISCONN: i64 = 106;
const ENOTCONN: i64 = 107;
const EHOSTUNREACH: i64 = 113;
const EALREADY: i64 = 114;
const EINPROGRESS: i64 = 115;

const AF_INET: u16 = 2;
const AF_UNSPEC: u16 = 0;
const AF_INET6: u16 = 10;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MSG_PEEK: u64 = 0x0002;
const MSG_TRUNC: i32 = 0x0020;
const MSG_DONTWAIT: u64 = 0x0040;
const MSG_WAITALL: u64 = 0x0100;
const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_OOB: u64 = 0x0001;

const SOL_SOCKET: u64 = 1;
const SO_REUSEADDR: u64 = 2;
const SO_TYPE: u64 = 3;
const SO_ERROR: u64 = 4;
const SO_BROADCAST: u64 = 6;
const SO_SNDBUF: u64 = 7;
const SO_RCVBUF: u64 = 8;
const SO_KEEPALIVE: u64 = 9;
const SO_OOBINLINE: u64 = 10;
const SO_PRIORITY: u64 = 12;
const SO_LINGER: u64 = 13;
const SO_RCVTIMEO: u64 = 20;
const SO_SNDTIMEO: u64 = 21;
const SO_BINDTODEVICE: u64 = 25;
const SO_ACCEPTCONN: u64 = 30;
const SO_PROTOCOL: u64 = 38;
const SO_DOMAIN: u64 = 39;
const IPPROTO_IP: u64 = 0;
const IPPROTO_TCP: u64 = 6;
const IPPROTO_IPV6: u64 = 41;
const IPV6_UNICAST_HOPS: u64 = 16;
const IPV6_V6ONLY: u64 = 26;
const IPV6_TCLASS: u64 = 67;
const IP_TOS: u64 = 1;
const IP_TTL: u64 = 2;
const TCP_NODELAY: u64 = 1;
const TCP_MAXSEG: u64 = 2;

const OPT_REUSE: u32 = 1;
const OPT_KEEPALIVE: u32 = 2;
const OPT_BROADCAST: u32 = 4;
const OPT_NODELAY: u32 = 8;
const OPT_OOBINLINE: u32 = 16;

const FIONREAD: u64 = 0x541B;
const FIONBIO: u64 = 0x5421;
const SIOCADDRT: u64 = 0x890B;
const SIOCDELRT: u64 = 0x890C;
const SIOCGIFCONF: u64 = 0x8912;
const SIOCGIFFLAGS: u64 = 0x8913;
const SIOCSIFFLAGS: u64 = 0x8914;
const SIOCGIFADDR: u64 = 0x8915;
const SIOCSIFADDR: u64 = 0x8916;
const SIOCGIFDSTADDR: u64 = 0x8917;
const SIOCGIFBRDADDR: u64 = 0x8919;
const SIOCGIFNETMASK: u64 = 0x891B;
const SIOCSIFNETMASK: u64 = 0x891C;
const SIOCGIFMETRIC: u64 = 0x891D;
const SIOCGIFMTU: u64 = 0x8921;
const SIOCGIFHWADDR: u64 = 0x8927;
const SIOCGIFINDEX: u64 = 0x8933;
const IFREQ: usize = 40;
const IFF_UP: u16 = 0x1;
const IFF_BROADCAST: u16 = 0x2;
const IFF_LOOPBACK: u16 = 0x8;
const IFF_RUNNING: u16 = 0x40;
const IFF_MULTICAST: u16 = 0x1000;
const RTF_GATEWAY: u16 = 0x2;

const IOV_MAX: usize = 1024;
/// Bytes gathered from an iovec per send (a blocking TCP send loops until
/// everything went; this only bounds the kernel copy).
const SEND_MAX: usize = 256 * 1024;
/// How long an ARP lookup for the first packet to a neighbour may take.
const ARP_WAIT_MS: u64 = 1_500;
/// How long the first use of IPv6 may wait for autoconfiguration to finish.
const AUTOCONF_WAIT_MS: u64 = 3_000;

// ------------------------------------------------------------------ the socket

#[derive(Clone, Copy)]
enum Proto {
    Tcp(usize),
    Udp(usize),
    Icmp(usize),
}

/// What a `Kind::Inet` description points at.
pub(crate) struct InetSock {
    proto: Proto,
    /// AF_INET6: addresses are read and written as sockaddr_in6.
    v6: bool,
    v6only: bool,
    /// The peer: set by connect (TCP, UDP, ICMP) or by accept.
    peer: Option<(Ip, u16)>,
    /// A TCP connect() was started and its outcome not yet collected.
    connecting: bool,
    rcv_ms: Option<u64>,
    snd_ms: Option<u64>,
    shut_rd: bool,
    opts: u32,
}

impl Drop for InetSock {
    fn drop(&mut self) {
        match self.proto {
            Proto::Tcp(id) => net::tcp_close(id),
            Proto::Udp(id) => net::udp_close(id),
            Proto::Icmp(id) => net::icmp_close(id),
        }
    }
}

impl InetSock {
    fn new(proto: Proto, v6: bool) -> InetSock {
        InetSock { proto, v6, v6only: false, peer: None, connecting: false, rcv_ms: None, snd_ms: None, shut_rd: false, opts: 0 }
    }
}

fn new_desc(sock: InetSock, extra: u32) -> Rc<FileDesc> {
    Rc::new(FileDesc::new(Kind::Inet(Rc::new(RefCell::new(sock))), O_READ | O_WRITE | extra))
}

fn install(desc: Rc<FileDesc>, cloexec: bool) -> i64 {
    let Some(cur) = process::current() else { return -EFAULT };
    match cur.fds.install(desc, cloexec) {
        Some(fd) => fd as i64,
        None => -EMFILE,
    }
}

fn is_inet(fd: u64) -> bool {
    process::current().and_then(|c| c.fds.get(fd as usize)).map_or(false, |d| matches!(d.kind, Kind::Inet(_)))
}

fn sock_of(fd: u64) -> Result<(Rc<FileDesc>, Rc<RefCell<InetSock>>), i64> {
    let Some(cur) = process::current() else { return Err(-EFAULT) };
    let Some(d) = cur.fds.get(fd as usize) else { return Err(-EBADF) };
    let s = match &d.kind {
        Kind::Inet(s) => s.clone(),
        _ => return Err(-ENOTSOCK),
    };
    Ok((d, s))
}

fn proto_of(s: &Rc<RefCell<InetSock>>) -> Proto {
    s.borrow().proto
}

fn is_root() -> bool {
    process::current().map_or(false, |p| p.cred.euid == 0)
}

pub(super) fn proc_name() -> String {
    String::from("socket:[inet]")
}

// ---------------------------------------------------------------- waiting

struct Wait {
    start: u64,
    nonblock: bool,
    timeout: Option<u64>,
}

impl Wait {
    fn new(d: &Rc<FileDesc>, flags: u64, timeout: Option<u64>) -> Wait {
        Wait { start: uptime_ms(), nonblock: d.flags() & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0, timeout }
    }

    /// One round of waiting: Ok to look again, Err(errno) to give up.
    fn round(&self) -> Result<(), i64> {
        if !self.nonblock && signal::interrupt_pending() {
            return Err(-EINTR);
        }
        if self.nonblock {
            return Err(-EAGAIN);
        }
        if let Some(t) = self.timeout {
            if uptime_ms().saturating_sub(self.start) >= t {
                return Err(-EAGAIN);
            }
        }
        LOOKED.store(true, Ordering::Relaxed);
        park_once();
        net::pump();
        Ok(())
    }
}

/// Make sure a packet to `ip` can leave: a route exists, and the next hop's
/// MAC is known.
fn ensure_route(ip: Ip) -> Result<(), i64> {
    net::pump();
    if net::route_ready(ip) && net::route_exists(ip).is_ok() {
        return Ok(());
    }
    let start = uptime_ms();
    let mut routed_at = None;
    let mut next_probe = 0;
    loop {
        let t = uptime_ms().saturating_sub(start);
        match net::route_exists(ip) {
            Ok(()) => {
                let since = t - *routed_at.get_or_insert(t);
                if net::route_ready(ip) {
                    return Ok(());
                }
                if since >= ARP_WAIT_MS {
                    return Err(-EHOSTUNREACH);
                }
                if since >= next_probe {
                    net::arp_probe(ip);
                    next_probe += 500;
                }
            }
            Err(configuring) => {
                if !configuring || t >= AUTOCONF_WAIT_MS {
                    return Err(-ENETUNREACH);
                }
            }
        }
        if signal::interrupt_pending() {
            return Err(-EINTR);
        }
        LOOKED.store(true, Ordering::Relaxed);
        park_once();
        net::pump();
    }
}

// --------------------------------------------------- sockaddr_in, sockaddr_in6

const MAPPED: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];

fn sa_family(ptr: u64) -> Result<u16, i64> {
    let mut b = [0u8; 2];
    if !copy_in(ptr, 0, &mut b) {
        return Err(-EFAULT);
    }
    Ok(u16::from_le_bytes(b))
}

/// The address and port in a sockaddr of the socket's own family.
fn read_sa(ptr: u64, len: u64, v6: bool) -> Result<(Ip, u16), i64> {
    if len < 16 {
        return Err(-EINVAL);
    }
    if sa_family(ptr)? != if v6 { AF_INET6 } else { AF_INET } {
        return Err(-EAFNOSUPPORT);
    }
    let mut b = [0u8; 24];
    let n = if v6 { 24 } else { 16 };
    if len < n as u64 {
        return Err(-EINVAL);
    }
    if !copy_in(ptr, 0, &mut b[..n]) {
        return Err(-EFAULT);
    }
    let port = u16::from_be_bytes([b[2], b[3]]);
    if !v6 {
        return Ok((Ip::V4([b[4], b[5], b[6], b[7]]), port));
    }
    if b[8..20] == MAPPED {
        return Ok((Ip::V4([b[20], b[21], b[22], b[23]]), port));
    }
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[8..24]);
    Ok((Ip::V6(a), port))
}

/// A destination: the unspecified address means "this machine".
fn dest(ip: Ip) -> Ip {
    match ip {
        Ip::V4([0, 0, 0, 0]) => Ip::V4([127, 0, 0, 1]),
        ip if ip.is_unspecified() => Ip::V6(net::ip6_core::LOOPBACK6),
        ip => ip,
    }
}

fn sin_bytes(ip: Ip4, port: u16) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[4..8].copy_from_slice(&ip);
    b
}

/// The sockaddr a socket of family `v6` reports for `ip` : 16 or 28 bytes.
fn sa_bytes(ip: Ip, port: u16, v6: bool) -> ([u8; 28], usize) {
    let mut b = [0u8; 28];
    match ip {
        Ip::V4(a) if !v6 => {
            b[..16].copy_from_slice(&sin_bytes(a, port));
            return (b, 16);
        }
        Ip::V4(a) => {
            if a != [0; 4] {
                b[8..20].copy_from_slice(&MAPPED);
                b[20..24].copy_from_slice(&a);
            }
        }
        Ip::V6(a) => {
            b[8..24].copy_from_slice(&a);
            if net::ip6_core::is_link_local(&a) {
                b[24] = 2; // sin6_scope_id: net0
            }
        }
    }
    b[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
    b[2..4].copy_from_slice(&port.to_be_bytes());
    (b, 28)
}

/// Write a sockaddr to `addr` (truncated to the caller's `*lenp`) and store
/// the full length, like accept / getsockname / recvfrom.
fn put_sa(addr: u64, lenp: u64, ip: Ip, port: u16, v6: bool) -> i64 {
    if addr == 0 {
        return 0;
    }
    let (full, size) = sa_bytes(ip, port, v6);
    let mut lb = [0u8; 4];
    if !copy_in(lenp, 0, &mut lb) {
        return -EFAULT;
    }
    let n = (u32::from_le_bytes(lb) as usize).min(size);
    if !copy_out(addr, 0, &full[..n]) || !copy_out(lenp, 0, &(size as u32).to_le_bytes()) {
        return -EFAULT;
    }
    0
}

fn net_errno(e: i32) -> i64 {
    -(e as i64)
}

// ---------------------------------------------------------------------- socket

fn inet_socket(ty: u64, proto: u64, v6: bool) -> i64 {
    if ty & !(0xf | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return -EINVAL;
    }
    let family = if v6 { Family::Dual } else { Family::V4 };
    let p = match (ty & 0xf, proto) {
        (1, 0) | (1, 6) => Proto::Tcp(net::tcp_new(family)),
        (2, 0) | (2, 17) => Proto::Udp(net::udp_new(family)),
        (2, 1) if !v6 => Proto::Icmp(net::icmp_new(false)),
        (2, 58) if v6 => Proto::Icmp(net::icmp_new(true)),
        (3, _) | (5, _) => return -ESOCKTNOSUPPORT, // raw / seqpacket: not here
        (1, _) | (2, _) => return -EPROTONOSUPPORT,
        _ => return -EINVAL,
    };
    let nb = if ty & SOCK_NONBLOCK != 0 { O_NONBLOCK } else { 0 };
    install(new_desc(InetSock::new(p, v6), nb), ty & SOCK_CLOEXEC != 0)
}

/// `socket(domain, type, protocol)` (syscall 90).
pub fn sys_socket(domain: u64, ty: u64, proto: u64) -> i64 {
    match domain {
        d if d == AF_INET as u64 => inet_socket(ty, proto, false),
        d if d == AF_INET6 as u64 => inet_socket(ty, proto, true),
        _ => unix::sys_socket(domain, ty, proto),
    }
}

/// `bind(fd, addr, len)` (syscall 92).
pub fn sys_bind(fd: u64, addr: u64, len: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_bind(fd, addr, len);
    }
    let (_d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let (ip, port) = match read_sa(addr, len, s.borrow().v6) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let any = ip.is_unspecified() || ip == Ip::V4([255; 4]);
    if !any && !net::is_local_addr(ip) {
        return -EADDRNOTAVAIL;
    }
    let ip = if any { None } else { Some(ip) };
    match proto_of(&s) {
        Proto::Tcp(id) => net::tcp_bind(id, ip, port).map_or_else(net_errno, |_| 0),
        Proto::Udp(id) => net::udp_bind(id, ip, port).map_or_else(net_errno, |_| 0),
        Proto::Icmp(_) => 0,
    }
}

/// `listen(fd, backlog)` (syscall 93).
pub fn sys_listen(fd: u64, backlog: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_listen(fd, backlog);
    }
    let (_d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match proto_of(&s) {
        Proto::Tcp(id) => net::tcp_listen(id, backlog.min(128) as usize).map_or_else(net_errno, |_| 0),
        _ => -EOPNOTSUPP,
    }
}

/// `accept4(fd, addr, lenp, flags)` (syscall 94).
pub fn sys_accept(fd: u64, addr: u64, lenp: u64, flags: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_accept(fd, addr, lenp, flags);
    }
    let (d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return -EINVAL;
    }
    let Proto::Tcp(id) = proto_of(&s) else { return -EOPNOTSUPP };
    let w = Wait::new(&d, 0, s.borrow().rcv_ms);
    loop {
        net::pump();
        match net::tcp_accept(id) {
            Err(e) => return net_errno(e),
            Ok(Some(cid)) => {
                let info = net::tcp_info(cid);
                let peer = info.map(|i| (i.rip, i.rport));
                let v6 = s.borrow().v6;
                let mut sock = InetSock::new(Proto::Tcp(cid), v6);
                sock.peer = peer;
                let nb = if flags & SOCK_NONBLOCK != 0 { O_NONBLOCK } else { 0 };
                let newfd = install(new_desc(sock, nb), flags & SOCK_CLOEXEC != 0);
                if newfd < 0 {
                    return newfd; // the connection is dropped (reset) with the description
                }
                if let Some((ip, port)) = peer {
                    let r = put_sa(addr, lenp, ip, port, v6);
                    if r < 0 {
                        if let Some(cur) = process::current() {
                            cur.fds.close(newfd as usize);
                        }
                        return r;
                    }
                }
                return newfd;
            }
            Ok(None) => {}
        }
        if let Err(e) = w.round() {
            return e;
        }
    }
}

/// The outcome of a TCP connect so far: None while it is still going.
fn connect_result(id: usize) -> Option<i64> {
    let i = net::tcp_info(id)?;
    if let Some(e) = i.err {
        return Some(net_errno(e));
    }
    match i.state {
        tcp_core::State::SynSent | tcp_core::State::SynRcvd => None,
        tcp_core::State::Closed => Some(-(tcp_core::ECONNREFUSED as i64)),
        _ => Some(0),
    }
}

/// `connect(fd, addr, len)` (syscall 95).
pub fn sys_connect(fd: u64, addr: u64, len: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_connect(fd, addr, len);
    }
    let (d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let v6 = s.borrow().v6;
    if len >= 2 && sa_family(addr) == Ok(AF_UNSPEC) {
        // AF_UNSPEC dissolves the association of a datagram socket.
        return match proto_of(&s) {
            Proto::Tcp(_) => -EAFNOSUPPORT,
            Proto::Udp(id) => {
                s.borrow_mut().peer = None;
                net::udp_connect(id, None).map_or_else(net_errno, |_| 0)
            }
            Proto::Icmp(_) => {
                s.borrow_mut().peer = None;
                0
            }
        };
    }
    let (ip, port) = match read_sa(addr, len, v6) {
        Ok((ip, port)) => (dest(ip), port),
        Err(e) => return e,
    };
    if !ip.is_v6() && s.borrow().v6only {
        return -ENETUNREACH;
    }
    let id = match proto_of(&s) {
        Proto::Tcp(id) => id,
        p => {
            // No packet leaves, but the route must exist: this is how a
            // resolver asks which addresses are usable.
            net::pump();
            if net::route_exists(ip).is_err() {
                return -ENETUNREACH;
            }
            if let Proto::Udp(id) = p {
                if let Err(e) = net::udp_connect(id, Some((ip, port))) {
                    return net_errno(e);
                }
            }
            s.borrow_mut().peer = Some((ip, port));
            return 0;
        }
    };
    let nonblock = d.flags() & O_NONBLOCK != 0;
    if s.borrow().connecting {
        // The second call of a non-blocking connect: report how it went.
        return match connect_result(id) {
            Some(r) => {
                s.borrow_mut().connecting = false;
                r
            }
            None => -EALREADY,
        };
    }
    if s.borrow().peer.is_some() {
        return -EISCONN;
    }
    if nonblock {
        // The SYN waits for the neighbour lookup in the stack, not here.
        net::pump();
        if net::route_exists(ip).is_err() {
            return -ENETUNREACH;
        }
    } else if let Err(e) = ensure_route(ip) {
        return e;
    }
    if let Err(e) = net::tcp_connect(id, ip, port) {
        return net_errno(e);
    }
    {
        let mut b = s.borrow_mut();
        b.peer = Some((ip, port));
        b.connecting = true;
    }
    if nonblock {
        return -EINPROGRESS;
    }
    // Blocking: wait for the handshake (TCP's retransmit limit bounds it).
    let w = Wait { start: uptime_ms(), nonblock: false, timeout: s.borrow().snd_ms };
    loop {
        net::pump();
        if let Some(r) = connect_result(id) {
            s.borrow_mut().connecting = false;
            return r;
        }
        if let Err(e) = w.round() {
            if e == -EAGAIN {
                return -EINPROGRESS; // SO_SNDTIMEO expired: the attempt goes on
            }
            return e;
        }
    }
}

// --------------------------------------------------------------- data transfer

fn send_tcp(id: usize, data: &[u8], w: &Wait, nosignal: bool) -> i64 {
    let mut done = 0usize;
    loop {
        net::pump();
        match net::tcp_write(id, &data[done..]) {
            Ok(n) => {
                done += n;
                if done == data.len() {
                    return done as i64;
                }
            }
            Err(e) => {
                if done > 0 {
                    return done as i64;
                }
                if e == tcp_core::EPIPE {
                    return if nosignal { -EPIPE } else { signal::pipe_sigpipe() };
                }
                return net_errno(e);
            }
        }
        if let Err(e) = w.round() {
            return if done > 0 { done as i64 } else { e };
        }
    }
}

/// Send `data` on `s`; `name` is the destination of a sendto / sendmsg.
fn send_any(d: &Rc<FileDesc>, s: &Rc<RefCell<InetSock>>, name: Option<(Ip, u16)>, data: &[u8], flags: u64) -> i64 {
    let (proto, peer, snd) = {
        let b = s.borrow();
        (b.proto, b.peer, b.snd_ms)
    };
    match proto {
        Proto::Tcp(id) => {
            if data.is_empty() {
                return 0;
            }
            let w = Wait::new(d, flags, snd);
            send_tcp(id, data, &w, flags & MSG_NOSIGNAL != 0)
        }
        Proto::Udp(id) => {
            let Some((ip, port)) = name.or(peer) else { return -EDESTADDRREQ };
            let ip = dest(ip);
            if let Err(e) = ensure_route(ip) {
                return e;
            }
            net::udp_send(id, ip, port, data).map_or_else(net_errno, |n| n as i64)
        }
        Proto::Icmp(id) => {
            let Some((ip, _)) = name.or(peer) else { return -EDESTADDRREQ };
            let ip = dest(ip);
            if let Err(e) = ensure_route(ip) {
                return e;
            }
            net::icmp_send(id, ip, data).map_or_else(net_errno, |n| n as i64)
        }
    }
}

/// Receive from `s`: (source, data).  TCP returns at most `max` bytes (empty
/// = end of stream); a datagram is cut to `max` and `.2` says it was.
fn recv_any(d: &Rc<FileDesc>, s: &Rc<RefCell<InetSock>>, max: usize, flags: u64) -> Result<(Option<(Ip, u16)>, Vec<u8>, bool), i64> {
    let (proto, rcv, shut) = {
        let b = s.borrow();
        (b.proto, b.rcv_ms, b.shut_rd)
    };
    let w = Wait::new(d, flags, rcv);
    let peek = flags & MSG_PEEK != 0;
    match proto {
        Proto::Tcp(id) => {
            if shut {
                return Ok((None, Vec::new(), false));
            }
            let mut got: Vec<u8> = Vec::new();
            loop {
                net::pump();
                match if peek { net::tcp_peek(id, max) } else { net::tcp_read(id, max - got.len()) } {
                    Read::Data(v) => {
                        got.extend(v);
                        if peek || flags & MSG_WAITALL == 0 || got.len() >= max {
                            return Ok((None, got, false));
                        }
                        continue; // WAITALL: keep filling without sleeping first
                    }
                    Read::Eof => return Ok((None, got, false)),
                    Read::Err(e) => {
                        return if got.is_empty() { Err(net_errno(e)) } else { Ok((None, got, false)) };
                    }
                    Read::WouldBlock => {}
                }
                if let Err(e) = w.round() {
                    return if got.is_empty() { Err(e) } else { Ok((None, got, false)) };
                }
            }
        }
        Proto::Udp(_) | Proto::Icmp(_) => loop {
            net::pump();
            let dg = match proto {
                Proto::Udp(id) => net::udp_recv(id, peek).map_err(net_errno)?.map(|(ip, port, v)| ((ip, port), v)),
                Proto::Icmp(id) => net::icmp_recv(id).map(|(ip, v)| ((ip, 0), v)),
                Proto::Tcp(_) => unreachable!(),
            };
            if let Some((from, mut v)) = dg {
                let cut = v.len() > max;
                v.truncate(max);
                return Ok((Some(from), v, cut));
            }
            w.round()?;
        },
    }
}

struct MsgHdr {
    name: u64,
    namelen: usize,
    iov: u64,
    iovlen: usize,
}

fn read_u64(ptr: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    copy_in(ptr, 0, &mut b).then(|| u64::from_le_bytes(b))
}

fn read_u32(ptr: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    copy_in(ptr, 0, &mut b).then(|| u32::from_le_bytes(b))
}

// struct msghdr: name@0 namelen@8 iov@16 iovlen@24 control@32 controllen@40 flags@48.
fn read_msghdr(msg: u64) -> Result<MsgHdr, i64> {
    let (Some(name), Some(namelen), Some(iov), Some(iovlen)) =
        (read_u64(msg), read_u32(msg + 8), read_u64(msg + 16), read_u32(msg + 24))
    else {
        return Err(-EFAULT);
    };
    if iovlen as usize > IOV_MAX {
        return Err(-EMSGSIZE);
    }
    Ok(MsgHdr { name, namelen: namelen as usize, iov, iovlen: iovlen as usize })
}

fn read_iov(h: &MsgHdr) -> Result<Vec<(u64, usize)>, i64> {
    let mut v = Vec::with_capacity(h.iovlen);
    for i in 0..h.iovlen {
        let at = h.iov + (i as u64) * 16;
        let (Some(base), Some(len)) = (read_u64(at), read_u64(at + 8)) else { return Err(-EFAULT) };
        v.push((base, len as usize));
    }
    Ok(v)
}

/// `sendmsg(fd, msghdr *, flags)` (syscall 96); sendto() reaches here through libc.
pub fn sys_sendmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_sendmsg(fd, msg, flags);
    }
    let (d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if flags & MSG_OOB != 0 {
        return -EOPNOTSUPP;
    }
    let h = match read_msghdr(msg) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let name = if h.name != 0 && h.namelen >= 16 {
        match read_sa(h.name, h.namelen as u64, s.borrow().v6) {
            Ok((ip, _)) if !ip.is_v6() && s.borrow().v6only => return -ENETUNREACH,
            Ok(v) => Some(v),
            Err(e) => return e,
        }
    } else {
        None
    };
    let iov = match read_iov(&h) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let mut data: Vec<u8> = Vec::new();
    for (base, len) in iov {
        let take = len.min(SEND_MAX - data.len());
        if take == 0 {
            continue;
        }
        let at = data.len();
        data.resize(at + take, 0);
        if !copy_in(base, 0, &mut data[at..]) {
            return -EFAULT;
        }
    }
    send_any(&d, &s, name, &data, flags)
}

/// `recvmsg(fd, msghdr *, flags)` (syscall 97); recvfrom() reaches here too.
pub fn sys_recvmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_recvmsg(fd, msg, flags);
    }
    let (d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if flags & MSG_OOB != 0 || (flags & MSG_PEEK != 0 && matches!(proto_of(&s), Proto::Icmp(_))) {
        return -EOPNOTSUPP;
    }
    let h = match read_msghdr(msg) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let iov = match read_iov(&h) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let total = iov.iter().fold(0usize, |a, (_, l)| a.saturating_add(*l)).min(1 << 20);
    let (from, data, cut) = if total == 0 {
        (None, Vec::new(), false)
    } else {
        match recv_any(&d, &s, total, flags) {
            Ok(v) => v,
            Err(e) => return e,
        }
    };
    let mut at = 0usize;
    for (base, len) in iov {
        if at >= data.len() {
            break;
        }
        let n = len.min(data.len() - at);
        if !copy_out(base, 0, &data[at..at + n]) {
            return -EFAULT;
        }
        at += n;
    }
    // The source address of a datagram; a stream has none.
    let mut namelen = 0u32;
    if let Some((ip, port)) = from {
        if h.name != 0 {
            let (full, size) = sa_bytes(ip, port, s.borrow().v6);
            let n = h.namelen.min(size);
            if !copy_out(h.name, 0, &full[..n]) {
                return -EFAULT;
            }
            namelen = size as u32;
        }
    }
    let out_flags: i32 = if cut { MSG_TRUNC } else { 0 };
    if !copy_out(msg, 8, &namelen.to_le_bytes())
        || !copy_out(msg, 40, &0u32.to_le_bytes())
        || !copy_out(msg, 48, &out_flags.to_le_bytes())
    {
        return -EFAULT;
    }
    data.len() as i64
}

/// `read(2)` on an AF_INET socket.
pub(super) fn read(s: &Rc<RefCell<InetSock>>, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    if len == 0 {
        return 0;
    }
    match recv_any(desc, s, len.min(1 << 20), 0) {
        Ok((_, data, _)) => {
            if !data.is_empty() && !copy_out(buf, 0, &data) {
                return -EFAULT;
            }
            data.len() as i64
        }
        Err(e) => e,
    }
}

/// `write(2)` on an AF_INET socket.
pub(crate) fn write(s: &Rc<RefCell<InetSock>>, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    let len = len.min(SEND_MAX);
    let mut data = alloc::vec![0u8; len];
    if len > 0 && !copy_in(buf, 0, &mut data) {
        return -EFAULT;
    }
    send_any(desc, s, None, &data, 0)
}

// ------------------------------------------------- shutdown / names / options

/// `shutdown(fd, how)` (syscall 98).
pub fn sys_shutdown(fd: u64, how: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_shutdown(fd, how);
    }
    let (_d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if how > 2 {
        return -EINVAL;
    }
    let Proto::Tcp(id) = proto_of(&s) else {
        return if s.borrow().peer.is_some() { 0 } else { -ENOTCONN };
    };
    if s.borrow().peer.is_none() {
        return -ENOTCONN;
    }
    if how == 0 || how == 2 {
        s.borrow_mut().shut_rd = true;
    }
    if how == 1 || how == 2 {
        net::tcp_shutdown_write(id);
    }
    0
}

/// `getsockname(fd, addr, lenp)` (syscall 99).
pub fn sys_getsockname(fd: u64, addr: u64, lenp: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_getsockname(fd, addr, lenp);
    }
    let (_d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let v6 = s.borrow().v6;
    let any = if v6 { Ip::V6([0; 16]) } else { Ip::V4([0; 4]) };
    let (ip, port) = match proto_of(&s) {
        Proto::Tcp(id) => net::tcp_info(id).map_or((any, 0), |i| (i.lip, i.lport)),
        Proto::Udp(id) => {
            let peer = s.borrow().peer;
            let local = net::udp_addr(id).or_else(|| peer.and_then(|(p, _)| net::local_addr_for(p)));
            (local.unwrap_or(any), net::udp_port(id))
        }
        Proto::Icmp(_) => (any, 0),
    };
    put_sa(addr, lenp, ip, port, v6)
}

/// `getpeername(fd, addr, lenp)` (syscall 100).
pub fn sys_getpeername(fd: u64, addr: u64, lenp: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_getpeername(fd, addr, lenp);
    }
    let (_d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let (peer, v6) = (s.borrow().peer, s.borrow().v6);
    match peer {
        Some((ip, port)) => put_sa(addr, lenp, ip, port, v6),
        None => -ENOTCONN,
    }
}

/// Store an int-sized option value in the caller's buffer (`*lenp` bytes max).
fn put_opt(val: u64, lenp: u64, bytes: &[u8]) -> i64 {
    let Some(have) = read_u32(lenp) else { return -EFAULT };
    let n = (have as usize).min(bytes.len());
    if !copy_out(val, 0, &bytes[..n]) || !copy_out(lenp, 0, &(n as u32).to_le_bytes()) {
        return -EFAULT;
    }
    0
}

fn timeval_bytes(ms: Option<u64>) -> [u8; 16] {
    let ms = ms.unwrap_or(0);
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&(ms / 1000).to_le_bytes());
    b[8..16].copy_from_slice(&((ms % 1000) * 1000).to_le_bytes());
    b
}

/// `getsockopt(fd, level, name, val, lenp)` (syscall 101).
pub fn sys_getsockopt(fd: u64, level: u64, name: u64, val: u64, lenp: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_getsockopt(fd, level, name, val, lenp);
    }
    let (_d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let proto = proto_of(&s);
    let int = |v: i32| put_opt(val, lenp, &v.to_le_bytes());
    let opts = s.borrow().opts;
    let flag = |bit: u32| int((opts & bit != 0) as i32);
    match (level, name) {
        (SOL_SOCKET, SO_TYPE) => int(if matches!(proto, Proto::Tcp(_)) { 1 } else { 2 }),
        (SOL_SOCKET, SO_DOMAIN) => int(if s.borrow().v6 { AF_INET6 } else { AF_INET } as i32),
        (SOL_SOCKET, SO_PROTOCOL) => int(match proto {
            Proto::Tcp(_) => 6,
            Proto::Udp(_) => 17,
            Proto::Icmp(_) if s.borrow().v6 => 58,
            Proto::Icmp(_) => 1,
        }),
        (SOL_SOCKET, SO_ACCEPTCONN) => int(match proto {
            Proto::Tcp(id) => net::tcp_info(id).map_or(false, |i| i.listening) as i32,
            _ => 0,
        }),
        (SOL_SOCKET, SO_ERROR) => {
            // The pending error of a connect, or of a connection that broke.
            let mut e = 0i64;
            if let Proto::Udp(id) = proto {
                e = net::udp_take_err(id).map_or(0, net_errno);
            }
            if let Proto::Tcp(id) = proto {
                let connecting = s.borrow().connecting;
                if connecting {
                    if let Some(r) = connect_result(id) {
                        s.borrow_mut().connecting = false;
                        e = r;
                    }
                } else if let Some(i) = net::tcp_info(id) {
                    if let Some(code) = i.err {
                        e = net_errno(code);
                    }
                }
            }
            int((-e) as i32)
        }
        (SOL_SOCKET, SO_REUSEADDR) => flag(OPT_REUSE),
        (SOL_SOCKET, SO_KEEPALIVE) => flag(OPT_KEEPALIVE),
        (SOL_SOCKET, SO_BROADCAST) => flag(OPT_BROADCAST),
        (SOL_SOCKET, SO_OOBINLINE) => flag(OPT_OOBINLINE),
        (SOL_SOCKET, SO_SNDBUF) => int(tcp_core::SND_CAP as i32),
        (SOL_SOCKET, SO_RCVBUF) => int(tcp_core::RCV_CAP as i32),
        (SOL_SOCKET, SO_LINGER) => put_opt(val, lenp, &[0u8; 8]),
        (SOL_SOCKET, SO_RCVTIMEO) => put_opt(val, lenp, &timeval_bytes(s.borrow().rcv_ms)),
        (SOL_SOCKET, SO_SNDTIMEO) => put_opt(val, lenp, &timeval_bytes(s.borrow().snd_ms)),
        (SOL_SOCKET, SO_PRIORITY) => int(0),
        (IPPROTO_TCP, TCP_NODELAY) => flag(OPT_NODELAY),
        (IPPROTO_TCP, TCP_MAXSEG) => int(tcp_core::MSS as i32),
        (IPPROTO_IP, IP_TTL) => int(64),
        (IPPROTO_IP, IP_TOS) => int(0),
        (IPPROTO_IPV6, IPV6_V6ONLY) => int(s.borrow().v6only as i32),
        (IPPROTO_IPV6, IPV6_UNICAST_HOPS) => int(64),
        (IPPROTO_IPV6, IPV6_TCLASS) => int(0),
        _ => -ENOPROTOOPT,
    }
}

/// `setsockopt(fd, level, name, val, len)` (syscall 102).  Timeouts and the
/// boolean options are kept; the tuning knobs libraries like to set are
/// accepted and ignored.
pub fn sys_setsockopt(fd: u64, level: u64, name: u64, val: u64, len: u64) -> i64 {
    if !is_inet(fd) {
        return unix::sys_setsockopt(fd, level, name, val, len);
    }
    let (_d, s) = match sock_of(fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let int = || if len >= 4 { read_u32(val).map(|v| v as i32) } else { None };
    let set_bit = |bit: u32| -> i64 {
        let Some(v) = int() else { return -EFAULT };
        let mut b = s.borrow_mut();
        if v != 0 {
            b.opts |= bit;
        } else {
            b.opts &= !bit;
        }
        0
    };
    let timeout = || -> Result<Option<u64>, i64> {
        if len < 16 {
            return Err(-EINVAL);
        }
        let (Some(sec), Some(usec)) = (read_u64(val), read_u64(val + 8)) else { return Err(-EFAULT) };
        let ms = sec.saturating_mul(1000).saturating_add(usec / 1000);
        Ok(if ms == 0 { None } else { Some(ms) })
    };
    match (level, name) {
        (SOL_SOCKET, SO_REUSEADDR) => set_bit(OPT_REUSE),
        (SOL_SOCKET, SO_KEEPALIVE) => set_bit(OPT_KEEPALIVE),
        (SOL_SOCKET, SO_BROADCAST) => set_bit(OPT_BROADCAST),
        (SOL_SOCKET, SO_OOBINLINE) => set_bit(OPT_OOBINLINE),
        (SOL_SOCKET, SO_RCVTIMEO) => match timeout() {
            Ok(t) => {
                s.borrow_mut().rcv_ms = t;
                0
            }
            Err(e) => e,
        },
        (SOL_SOCKET, SO_SNDTIMEO) => match timeout() {
            Ok(t) => {
                s.borrow_mut().snd_ms = t;
                0
            }
            Err(e) => e,
        },
        (SOL_SOCKET, SO_SNDBUF) | (SOL_SOCKET, SO_RCVBUF) | (SOL_SOCKET, SO_LINGER) | (SOL_SOCKET, SO_PRIORITY) | (SOL_SOCKET, SO_BINDTODEVICE) => 0,
        (IPPROTO_TCP, TCP_NODELAY) => set_bit(OPT_NODELAY),
        // CORK, KEEPIDLE, KEEPINTVL, KEEPCNT, USER_TIMEOUT, QUICKACK, FASTOPEN:
        (IPPROTO_TCP, 3) | (IPPROTO_TCP, 4) | (IPPROTO_TCP, 5) | (IPPROTO_TCP, 6) | (IPPROTO_TCP, 12) | (IPPROTO_TCP, 18) | (IPPROTO_TCP, 23) => 0,
        // TOS, TTL, MTU_DISCOVER, RECVERR, PKTINFO:
        (IPPROTO_IP, 1) | (IPPROTO_IP, 2) | (IPPROTO_IP, 10) | (IPPROTO_IP, 11) | (IPPROTO_IP, 8) => 0,
        (IPPROTO_IPV6, _) if !s.borrow().v6 => -ENOPROTOOPT,
        (IPPROTO_IPV6, IPV6_V6ONLY) => {
            let Some(v) = int() else { return -EFAULT };
            let bound = match proto_of(&s) {
                Proto::Tcp(id) => net::tcp_info(id).map_or(false, |i| i.lport != 0),
                Proto::Udp(id) => net::udp_port(id) != 0,
                Proto::Icmp(_) => false,
            };
            if bound {
                return -EINVAL; // too late, as on Linux
            }
            s.borrow_mut().v6only = v != 0;
            let family = if v != 0 { Family::V6Only } else { Family::Dual };
            match proto_of(&s) {
                Proto::Tcp(id) => net::tcp_set_family(id, family),
                Proto::Udp(id) => net::udp_set_family(id, family),
                Proto::Icmp(_) => {}
            }
            0
        }
        // UNICAST_HOPS, MTU_DISCOVER, RECVERR, RECVPKTINFO, RECVHOPLIMIT, TCLASS:
        (IPPROTO_IPV6, 16) | (IPPROTO_IPV6, 23) | (IPPROTO_IPV6, 25) | (IPPROTO_IPV6, 49) | (IPPROTO_IPV6, 51) | (IPPROTO_IPV6, 67) => 0,
        _ => -ENOPROTOOPT,
    }
}

// ----------------------------------------------------------------- readiness

/// The system call under way asked about a network socket: if it parks, a
/// packet ends the wait.  Left over from a call that did not park, it costs one
/// needless wake-up.
pub(super) static LOOKED: AtomicBool = AtomicBool::new(false);

/// (readable, writable, error, hangup) for poll / select / epoll.
pub(super) fn ready(s: &Rc<RefCell<InetSock>>) -> (bool, bool, bool, bool) {
    LOOKED.store(true, Ordering::Relaxed);
    net::pump();
    let (proto, shut) = {
        let b = s.borrow();
        (b.proto, b.shut_rd)
    };
    match proto {
        Proto::Tcp(id) => match net::tcp_info(id) {
            None => (false, false, true, true),
            Some(i) if i.listening => (i.readable, false, false, false),
            Some(i) => (i.readable || shut, i.writable, i.err.is_some(), i.hup),
        },
        Proto::Udp(id) => (net::udp_readable(id), true, false, false),
        Proto::Icmp(id) => (net::icmp_readable(id), true, false, false),
    }
}

// --------------------------------------------------------------------- ioctl

fn ifr_name(arg: u64) -> Result<String, i64> {
    let mut b = [0u8; 16];
    if !copy_in(arg, 0, &mut b) {
        return Err(-EFAULT);
    }
    let end = b.iter().position(|&c| c == 0).unwrap_or(16);
    Ok(String::from_utf8_lossy(&b[..end]).into_owned())
}

fn find_if(name: &str) -> Option<IfInfo> {
    net::interfaces().into_iter().find(|i| i.name == name)
}

fn put_ifr_ip(arg: u64, ip: Ip4) -> i64 {
    let sa = sin_bytes(ip, 0);
    if copy_out(arg, 16, &sa) { 0 } else { -EFAULT }
}

fn read_ifr_ip(arg: u64) -> Result<Ip4, i64> {
    let mut sa = [0u8; 16];
    if !copy_in(arg, 16, &mut sa) {
        return Err(-EFAULT);
    }
    if u16::from_le_bytes([sa[0], sa[1]]) != AF_INET {
        return Err(-EAFNOSUPPORT);
    }
    Ok([sa[4], sa[5], sa[6], sa[7]])
}

fn if_flags(i: &IfInfo) -> u16 {
    if i.loopback {
        IFF_UP | IFF_LOOPBACK | IFF_RUNNING
    } else {
        IFF_UP | IFF_BROADCAST | IFF_RUNNING | IFF_MULTICAST
    }
}

fn ifconf(arg: u64) -> i64 {
    let (Some(len), Some(buf)) = (read_u32(arg), read_u64(arg + 8)) else { return -EFAULT };
    let list = net::interfaces();
    if buf == 0 {
        return if copy_out(arg, 0, &((list.len() * IFREQ) as u32).to_le_bytes()) { 0 } else { -EFAULT };
    }
    let room = len as usize / IFREQ;
    let mut written = 0usize;
    for i in list.iter().take(room) {
        let mut r = [0u8; IFREQ];
        let nb = i.name.as_bytes();
        r[..nb.len().min(15)].copy_from_slice(&nb[..nb.len().min(15)]);
        r[16..32].copy_from_slice(&sin_bytes(i.ip, 0));
        if !copy_out(buf, written * IFREQ, &r) {
            return -EFAULT;
        }
        written += 1;
    }
    if copy_out(arg, 0, &((written * IFREQ) as u32).to_le_bytes()) { 0 } else { -EFAULT }
}

/// SIOCADDRT / SIOCDELRT: only the default route (destination 0.0.0.0) is
/// meaningful here; it sets or clears the gateway.
fn route_ioctl(req: u64, arg: u64) -> i64 {
    if !is_root() {
        return -EPERM;
    }
    let mut rt = [0u8; 64];
    if !copy_in(arg, 0, &mut rt) {
        return -EFAULT;
    }
    let dst = [rt[12], rt[13], rt[14], rt[15]];
    let gw = [rt[28], rt[29], rt[30], rt[31]];
    let flags = u16::from_le_bytes([rt[56], rt[57]]);
    if dst != [0; 4] {
        return -EOPNOTSUPP; // host and network routes: not here
    }
    if req == SIOCADDRT {
        if flags & RTF_GATEWAY == 0 || gw == [0; 4] {
            return -EINVAL;
        }
        net::set_config(None, None, Some(gw));
    } else {
        net::set_config(None, None, Some([0; 4]));
    }
    0
}

/// ioctls a socket descriptor answers; None = not ours (-ENOTTY).
pub(super) fn ioctl(s: &Rc<RefCell<InetSock>>, desc: &Rc<FileDesc>, req: u64, arg: u64) -> Option<i64> {
    let r = match req {
        FIONREAD => {
            net::pump();
            let n = match proto_of(s) {
                Proto::Tcp(id) => net::tcp_info(id).map_or(0, |i| i.unread),
                Proto::Udp(id) => net::udp_next_len(id),
                Proto::Icmp(_) => 0,
            } as i32;
            if copy_out(arg, 0, &n.to_le_bytes()) { 0 } else { -EFAULT }
        }
        FIONBIO => {
            let Some(v) = read_u32(arg) else { return Some(-EFAULT) };
            let f = desc.flags();
            desc.flags.set(if v != 0 { f | O_NONBLOCK } else { f & !O_NONBLOCK });
            0
        }
        SIOCGIFCONF => ifconf(arg),
        SIOCADDRT | SIOCDELRT => route_ioctl(req, arg),
        SIOCGIFFLAGS | SIOCGIFADDR | SIOCGIFDSTADDR | SIOCGIFBRDADDR | SIOCGIFNETMASK | SIOCGIFMETRIC | SIOCGIFMTU
        | SIOCGIFHWADDR | SIOCGIFINDEX | SIOCSIFADDR | SIOCSIFNETMASK | SIOCSIFFLAGS => {
            let name = match ifr_name(arg) {
                Ok(n) => n,
                Err(e) => return Some(e),
            };
            let Some(i) = find_if(&name) else { return Some(-19) }; // ENODEV
            match req {
                SIOCGIFFLAGS => {
                    if copy_out(arg, 16, &if_flags(&i).to_le_bytes()) { 0 } else { -EFAULT }
                }
                SIOCGIFADDR => put_ifr_ip(arg, i.ip),
                SIOCGIFDSTADDR => put_ifr_ip(arg, if i.loopback { i.ip } else { [0; 4] }),
                SIOCGIFBRDADDR => {
                    let b = [i.ip[0] | !i.mask[0], i.ip[1] | !i.mask[1], i.ip[2] | !i.mask[2], i.ip[3] | !i.mask[3]];
                    put_ifr_ip(arg, if i.loopback { [0; 4] } else { b })
                }
                SIOCGIFNETMASK => put_ifr_ip(arg, i.mask),
                SIOCGIFMETRIC => {
                    if copy_out(arg, 16, &0u32.to_le_bytes()) { 0 } else { -EFAULT }
                }
                SIOCGIFMTU => {
                    let mtu: u32 = if i.loopback { 65536 } else { 1500 };
                    if copy_out(arg, 16, &mtu.to_le_bytes()) { 0 } else { -EFAULT }
                }
                SIOCGIFINDEX => {
                    let idx: u32 = if i.loopback { 1 } else { 2 };
                    if copy_out(arg, 16, &idx.to_le_bytes()) { 0 } else { -EFAULT }
                }
                SIOCGIFHWADDR => {
                    let mut sa = [0u8; 16];
                    let fam: u16 = if i.loopback { 772 } else { 1 }; // ARPHRD_LOOPBACK / ARPHRD_ETHER
                    sa[0..2].copy_from_slice(&fam.to_le_bytes());
                    sa[2..8].copy_from_slice(&i.mac);
                    if copy_out(arg, 16, &sa) { 0 } else { -EFAULT }
                }
                SIOCSIFFLAGS => {
                    if is_root() { 0 } else { -EPERM }
                }
                SIOCSIFADDR | SIOCSIFNETMASK => {
                    if !is_root() {
                        return Some(-EPERM);
                    }
                    let ip = match read_ifr_ip(arg) {
                        Ok(v) => v,
                        Err(e) => return Some(e),
                    };
                    if i.loopback {
                        0 // lo is fixed
                    } else if req == SIOCSIFADDR {
                        net::set_config(Some(ip), None, None);
                        0
                    } else {
                        net::set_config(None, Some(ip), None);
                        0
                    }
                }
                _ => -ENOTTY,
            }
        }
        _ => return None,
    };
    Some(r)
}
