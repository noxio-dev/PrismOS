// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Networking: the kernel half that ties the pure protocol cores (`net_core`:
// Ethernet / ARP / IPv4 / ICMP / UDP, `ip6_core`: IPv6 / NDP / SLAAC,
// `tcp_core`: TCP over either; all host-tested by tests/net_host.rs) to the network card
// (`hw/netdev.rs`, whatever its driver) and to the socket layer (`user/fd/inet.rs`).
//
// One lock (`NET`) guards all state: the interface, the TCP table, the UDP
// and ICMP socket tables and the loopback queue.  There is no network
// thread: `pump()` pulls frames from the NIC, runs the timers and
// pushes pending segments out, and every blocking socket operation calls it
// in its wait loop (so does poll / select readiness); the scheduler's idle
// loop calls it too (`background_pump`), so that leases, router advertisements and
// neighbours are answered while nobody uses the network.  Nothing here ever
// sleeps; waiting is the caller's business (it parks, `pump`s and re-checks).
//
// A card with an interrupt calls `kick()` from it, and so does a packet to
// ourselves: the processes parked on a socket run at once.  Without one they
// look again every 10 ms.
//
// A packet whose next hop is not resolved yet waits in `waitq` for the ARP or
// neighbour answer, up to WAIT_MS, then its sender is told "unreachable".
//
// IPv6 configures itself (`noipv6` on the command line turns it off): a
// link-local address, then one address per prefix a router advertises.
//
// DHCP: unless the command line has `ip=` (or `nodhcp`), `init` starts a DHCP
// client (`dhcp_core`, pulled by `pump` like everything else).  The static
// default below stays in force until a lease comes in.
//
// Two interfaces: `lo` (127.0.0.0/8 and the machine's own address, delivered
// through an in-memory queue) and `net0` (the network card; 10.0.2.15/24 via
// 10.0.2.2 -- QEMU's user-mode network -- unless the kernel command line says
// `ip=`, `netmask=`, `gw=`; `ifconfig` can change them at run time).

pub mod dhcp_core;
pub mod ip6_core;
pub mod net_core;
pub mod tcp_core;

use crate::hw::netdev;
use crate::lib::spin::SpinLock;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use dhcp_core::Dhcp;
use ip6_core::{Event6, Ip6, Stack6, PROTO_ICMP6};
use net_core::*;
use tcp_core::{bind_conflict, Family, Info, Out, Read, Tcp};

pub const EMSGSIZE: i32 = 90;
pub const EADDRINUSE: i32 = 98;
pub const ENETUNREACH: i32 = 101;
pub const EINVAL: i32 = 22;

const UDP_QUEUE_MAX: usize = 64;
const ICMP_QUEUE_MAX: usize = 64;
const WAITQ_MAX: usize = 64;
/// How long a packet waits for its next hop, and how often it asks.
const WAIT_MS: u64 = 3_000;
const ASK_MS: u64 = 1_000;

struct UdpSock {
    port: u16,
    family: Family,
    /// The address given to bind (None: any).
    addr: Option<Ip>,
    /// Set by connect: only its datagrams are received.
    peer: Option<(Ip, u16)>,
    /// An ICMP error about something a connected socket sent.
    err: Option<i32>,
    queue: VecDeque<(Ip, u16, Vec<u8>)>,
}

struct IcmpSock {
    v6: bool,
    ident: Option<u16>,
    queue: VecDeque<(Ip, Vec<u8>)>,
}

struct Waiting {
    since: u64,
    asked: u64,
    proto: u8,
    src: Ip,
    dst: Ip,
    payload: Vec<u8>,
}

struct NetState {
    stack: Option<Stack>,
    stack6: Option<Stack6>,
    tcp: Tcp,
    udp: Vec<Option<UdpSock>>,
    icmp: Vec<Option<IcmpSock>>,
    /// (protocol, source, destination, IP payload) waiting to be delivered locally.
    loopq: VecDeque<(u8, Ip, Ip, Vec<u8>)>,
    waitq: Vec<Waiting>,
    /// The DHCP client, while one runs (no `ip=` on the command line, and `ifconfig` has not set an address by hand).
    dhcp: Option<Dhcp>,
    /// The last DHCP message could not leave: no cable, or a link not up yet.
    no_link: bool,
    /// DHCP messages logged as not used.
    dhcp_logged: u8,
    /// The DNS server of the lease (all zeros: none).
    dns: Ip4,
}

static NET: SpinLock<NetState> = SpinLock::new(NetState {
    stack: None,
    stack6: None,
    tcp: Tcp::new(),
    udp: Vec::new(),
    icmp: Vec::new(),
    loopq: VecDeque::new(),
    waitq: Vec::new(),
    dhcp: None,
    no_link: false,
    dhcp_logged: 0,
    dns: [0; 4],
});

fn now_ms() -> u64 {
    crate::arch::clock::now_ns() / 1_000_000
}

fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    crate::random::fill(&mut b);
    u32::from_le_bytes(b)
}

// ------------------------------------------------------------------- config

/// Parse "a.b.c.d".
pub fn parse_ip(s: &str) -> Option<Ip4> {
    let mut out = [0u8; 4];
    let mut it = s.split('.');
    for o in out.iter_mut() {
        *o = it.next()?.parse().ok()?;
    }
    if it.next().is_some() {
        return None;
    }
    Some(out)
}

/// In a virtual machine?  (arm64 only runs in QEMU's so far.)
fn in_vm() -> bool {
    #[cfg(target_arch = "x86_64")]
    return crate::arch::vm::detect().is_some();
    #[cfg(not(target_arch = "x86_64"))]
    true
}

/// The kernel command line, once `init` has allowed the network.
static OPTIONS: SpinLock<Option<alloc::string::String>> = SpinLock::new(None);

/// Allow network cards.  `cmdline` carries the optional `ip=` / `netmask=` /
/// `gw=` / `nodhcp` / `noipv6`, applied to the card that comes.
pub fn init(cmdline: &str) {
    *OPTIONS.lock() = Some(cmdline.into());
}

/// False with `nonet` on the command line.
pub fn enabled() -> bool {
    OPTIONS.lock().is_some()
}

/// Bring the interface up on the card just registered (`hw/netdev.rs`).
pub fn attach(driver: &str, mac: Mac) {
    let cmdline = OPTIONS.lock().clone().unwrap_or_default();
    // QEMU's user-mode network; anywhere else the address would be nonsense.
    let vm = in_vm();
    let mut ip = if vm { [10, 0, 2, 15] } else { [0; 4] };
    let mut mask = if vm { [255, 255, 255, 0] } else { [0; 4] };
    let mut gw = if vm { [10, 0, 2, 2] } else { [0; 4] };
    let mut use_dhcp = true;
    let mut use_v6 = true;
    for o in cmdline.split_whitespace() {
        if o == "nodhcp" {
            use_dhcp = false;
        } else if o == "noipv6" {
            use_v6 = false;
        } else if let Some(v) = o.strip_prefix("ip=").and_then(parse_ip) {
            use_dhcp = false; // a static address was asked for
            ip = v;
            if !vm {
                mask = [255, 255, 255, 0];
            }
        } else if let Some(v) = o.strip_prefix("netmask=").and_then(parse_ip) {
            mask = v;
        } else if let Some(v) = o.strip_prefix("gw=").and_then(parse_ip) {
            gw = v;
        }
    }
    let mut g = NET.lock();
    let mut stack = Stack::new(mac, ip, mask, gw);
    // The static default stays in force until (unless) a lease comes in.
    if use_dhcp {
        let mut d = Dhcp::new(mac, now_ms() as u32);
        d.host = crate::lib::uts::nodename().into_bytes();
        let out = d.start(now_ms());
        stack.dhcp_open = true;
        for f in out.frames {
            if !netdev::send(&f) {
                d.unsent(now_ms());
                g.no_link = true;
            }
        }
        g.dhcp = Some(d);
    }
    g.stack = Some(stack);
    if use_v6 {
        let mut s6 = Stack6::new(mac, now_ms());
        for f in s6.poll(now_ms()) {
            netdev::send(&f);
        }
        g.stack6 = Some(s6);
    }
    drop(g);
    crate::kmod::say(&alloc::format!(
        "Attaching net: {} {}.{}.{}.{}/{}.{}.{}.{} gw {}.{}.{}.{}.",
        driver, ip[0], ip[1], ip[2], ip[3], mask[0], mask[1], mask[2], mask[3], gw[0], gw[1], gw[2], gw[3]
    ));
}

/// The card goes away: the interface with its addresses, its lease and what
/// waited for an answer.  Sockets stay; what they send finds no route.
pub fn detach() {
    let mut g = NET.lock();
    g.stack = None;
    g.stack6 = None;
    g.dhcp = None;
    g.dns = [0; 4];
    g.waitq.clear();
}

/// The DNS server DHCP handed out, if any.
pub fn dns_server() -> Option<Ip4> {
    let d = NET.lock().dns;
    if d == [0; 4] { None } else { Some(d) }
}

/// /proc/resolv.conf (what /etc/resolv.conf points to): the DNS server of the
/// DHCP lease, then those of the IPv6 router advertisements.  Without any
/// (static `ip=`, `nodhcp`, no answer yet, lease lost) it falls back to
/// 10.0.2.3, where QEMU's user-mode network answers, the address of the
/// static default configuration.
pub fn resolv_conf_str() -> alloc::string::String {
    use alloc::format;
    use alloc::string::String;
    let g = NET.lock();
    let mut out = String::new();
    if g.dns != [0; 4] {
        let d = g.dns;
        out += &format!("nameserver {}.{}.{}.{}\n", d[0], d[1], d[2], d[3]);
    }
    for d in g.stack6.iter().flat_map(|s| s.dns()) {
        out += &format!("nameserver {}\n", fmt6(&d));
    }
    if out.is_empty() && !in_vm() {
        return String::from("# No DHCP lease (yet).\n");
    }
    if out.is_empty() {
        return String::from(
            "# No DHCP lease (yet): QEMU's user-mode network answers DNS on 10.0.2.3.\nnameserver 10.0.2.3\n",
        );
    }
    String::from("# Generated by the kernel (DHCP lease, router advertisements).\n") + &out
}

/// An IPv6 address in its usual text form.
pub fn fmt6(a: &Ip6) -> core::net::Ipv6Addr {
    core::net::Ipv6Addr::from(*a)
}

/// (address, prefix length, tentative, deprecated) of net0's IPv6 addresses.
pub fn addrs6() -> Vec<(Ip6, u8, bool, bool)> {
    let now = now_ms();
    let g = NET.lock();
    g.stack6.iter().flat_map(|s| s.addrs.iter()).map(|a| (a.ip, a.plen, a.tentative, a.deprecated(now))).collect()
}

fn hex6(a: &Ip6) -> alloc::string::String {
    alloc::format!("{:032x}", u128::from_be_bytes(*a))
}

/// /proc/if_inet6, in the layout of Linux's /proc/net/if_inet6: address,
/// interface index, prefix length, scope, flags, name.
pub fn if_inet6_str() -> alloc::string::String {
    use alloc::format;
    let mut out = format!("{} 01 80 10 80       lo\n", hex6(&ip6_core::LOOPBACK6));
    for (ip, plen, tentative, deprecated) in addrs6() {
        let scope = if ip6_core::is_link_local(&ip) { 0x20 } else if ip[0] == 0xfe && ip[1] >= 0xc0 { 0x40 } else { 0 };
        let flags = if tentative { 0x40 } else { 0x80 } | if deprecated { 0x20 } else { 0 };
        out += &format!("{} 02 {:02x} {:02x} {:02x}     net0\n", hex6(&ip), plen, scope, flags);
    }
    out
}

/// /proc/ipv6_route, in the layout of Linux's /proc/net/ipv6_route.
pub fn route6_str() -> alloc::string::String {
    use alloc::format;
    let zero = hex6(&ip6_core::UNSPEC);
    let mut out = alloc::string::String::new();
    let g = NET.lock();
    if let Some(s) = g.stack6.as_ref() {
        let mut line = |dst: &Ip6, plen: u8, via: &Ip6, flags: u32, dev: &str| {
            out += &format!("{} {:02x} {} 00 {} 00000100 00000000 00000000 {:08x} {:>8}\n", hex6(dst), plen, zero, hex6(via), flags, dev);
        };
        for (p, l) in s.prefixes() {
            line(&p, l, &ip6_core::UNSPEC, 1, "net0");
        }
        let mut ll = ip6_core::UNSPEC;
        ll[..2].copy_from_slice(&[0xfe, 0x80]);
        line(&ll, 64, &ip6_core::UNSPEC, 1, "net0");
        if let Some(r) = s.router() {
            line(&ip6_core::UNSPEC, 0, &r, 3, "net0");
        }
    }
    drop(g);
    out + &format!("{} 80 {} 00 {} 00000000 00000000 00000000 00000001       lo\n", hex6(&ip6_core::LOOPBACK6), zero, zero)
}

/// /proc/neigh: "address mac" of every resolved neighbour, both families.
pub fn neigh_str() -> alloc::string::String {
    use alloc::format;
    let mac = |m: &Mac| format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5]);
    let g = NET.lock();
    let mut out = alloc::string::String::new();
    for (ip, m) in g.stack.iter().flat_map(|s| s.neighbours()) {
        out += &format!("{}.{}.{}.{} {}\n", ip[0], ip[1], ip[2], ip[3], mac(m));
    }
    for n in g.stack6.iter().flat_map(|s| s.neigh.iter()) {
        out += &format!("{} {}\n", fmt6(&n.ip), mac(&n.mac));
    }
    out
}

/// Is a DHCP client running (and has it a lease: `Some(true)`)?
pub fn dhcp_state() -> Option<bool> {
    NET.lock().dhcp.as_ref().map(|d| d.lease().is_some())
}

pub fn up() -> bool {
    NET.lock().stack.is_some()
}

/// (mac, ip, netmask, gateway) of net0.
pub fn config() -> Option<(Mac, Ip4, Ip4, Ip4)> {
    NET.lock().stack.as_ref().map(|s| (s.mac, s.ip, s.mask, s.gateway))
}

/// Change net0's address / mask / gateway (`None` keeps the old one).
pub fn set_config(ip: Option<Ip4>, mask: Option<Ip4>, gw: Option<Ip4>) -> bool {
    let mut g = NET.lock();
    // A hand-made configuration wins over the lease.
    g.dhcp = None;
    let Some(s) = g.stack.as_mut() else { return false };
    s.dhcp_open = false;
    if let Some(v) = ip {
        s.ip = v;
    }
    if let Some(v) = mask {
        s.mask = v;
    }
    if let Some(v) = gw {
        s.gateway = v;
    }
    true
}

/// One interface as `ifconfig` and /proc/net/dev see it.
pub struct IfInfo {
    pub name: &'static str,
    pub mac: Mac,
    pub ip: Ip4,
    pub mask: Ip4,
    pub loopback: bool,
}

pub fn interfaces() -> Vec<IfInfo> {
    let mut v = alloc::vec![IfInfo { name: "lo", mac: [0; 6], ip: [127, 0, 0, 1], mask: [255, 0, 0, 0], loopback: true }];
    if let Some((mac, ip, mask, _)) = config() {
        v.push(IfInfo { name: "net0", mac, ip, mask, loopback: false });
    }
    v
}

pub fn gateway() -> Option<Ip4> {
    config().map(|c| c.3)
}

/// /proc/route, in the layout of Linux's /proc/net/route (addresses are the
/// little-endian hex of the network-order bytes): the connected network of
/// net0 and the default route through the gateway, if one is set.
pub fn route_str() -> alloc::string::String {
    use alloc::format;
    let mut out = alloc::string::String::from("Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n");
    let hex = |a: Ip4| format!("{:08X}", u32::from_le_bytes(a));
    if let Some((_, ip, mask, gw)) = config() {
        let net = [ip[0] & mask[0], ip[1] & mask[1], ip[2] & mask[2], ip[3] & mask[3]];
        if gw != [0; 4] {
            out.push_str(&format!("net0\t00000000\t{}\t0003\t0\t0\t0\t00000000\t0\t0\t0\n", hex(gw)));
        }
        out.push_str(&format!("net0\t{}\t00000000\t0001\t0\t0\t0\t{}\t0\t0\t0\n", hex(net), hex(mask)));
    }
    out.push_str("lo\t0000007F\t00000000\t0001\t0\t0\t0\t000000FF\t0\t0\t0\n");
    out
}

// ------------------------------------------------------------------ plumbing

fn is_local(st: &NetState, dst: Ip) -> bool {
    match dst {
        Ip::V4(d) => d[0] == 127 || st.stack.as_ref().map_or(false, |s| s.ip == d),
        Ip::V6(d) => d == ip6_core::LOOPBACK6 || st.stack6.as_ref().map_or(false, |s| s.has(&d)),
    }
}

/// The source address for `dst`; None: no route.
fn src_for(st: &NetState, dst: Ip) -> Option<Ip> {
    match dst {
        Ip::V4(d) if d[0] == 127 => Some(Ip::V4([127, 0, 0, 1])),
        // No address yet: nowhere to go.
        Ip::V4(_) => st.stack.as_ref().filter(|s| s.ip != [0; 4]).map(|s| Ip::V4(s.ip)),
        Ip::V6(_) if is_local(st, dst) => Some(dst),
        Ip::V6(d) => {
            let s = st.stack6.as_ref()?;
            s.next_hop(&d)?;
            s.src_for(&d, now_ms()).map(Ip::V6)
        }
    }
}

fn frame_ip(st: &mut NetState, proto: u8, src: Ip, dst: Ip, payload: &[u8]) -> Result<Vec<Vec<u8>>, SendError> {
    match (src, dst) {
        (_, Ip::V4(d)) => st.stack.as_mut().ok_or(SendError::NoRoute)?.send_ip(proto, d, payload).map(|f| alloc::vec![f]),
        (Ip::V6(s), Ip::V6(d)) => st.stack6.as_mut().ok_or(SendError::NoRoute)?.send_ip(now_ms(), proto, &s, &d, payload),
        _ => Err(SendError::NoRoute),
    }
}

/// Send one IP packet: into the loopback queue when the destination is this
/// machine, else framed and handed to the NIC.  An unresolved next hop is
/// asked for and the packet waits for the answer.
fn xmit_ip(st: &mut NetState, proto: u8, src: Ip, dst: Ip, payload: Vec<u8>) {
    if is_local(st, dst) {
        st.loopq.push_back((proto, src, dst, payload));
        kick();
        return;
    }
    match frame_ip(st, proto, src, dst, &payload) {
        Ok(frames) => {
            for f in frames {
                netdev::send(&f);
            }
        }
        Err(SendError::NeedArp(req)) => {
            let now = now_ms();
            if !st.waitq.iter().any(|w| w.dst == dst) {
                netdev::send(&req);
            }
            if st.waitq.len() < WAITQ_MAX {
                st.waitq.push(Waiting { since: now, asked: now, proto, src, dst, payload });
            }
        }
        Err(SendError::TooBig) => {
            let mtu = st.stack6.as_ref().map_or(1500, |s| s.mtu);
            send_failed(st, proto, dst, &payload, Some(mtu));
        }
        Err(SendError::NoRoute) => send_failed(st, proto, dst, &payload, None),
    }
}

/// A packet could not leave: tell its socket what a router would have.
fn send_failed(st: &mut NetState, proto: u8, dst: Ip, p: &[u8], mtu: Option<usize>) {
    if p.len() >= 8 && (proto == PROTO_TCP || proto == PROTO_UDP) {
        let seq = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
        icmp_error(st, &Icmp { dst, proto, sport: be16(p, 0), dport: be16(p, 2), seq, mtu, refused: false });
    }
}

fn icmp_error(st: &mut NetState, e: &Icmp) {
    match e.proto {
        PROTO_TCP => st.tcp.icmp(e),
        PROTO_UDP if e.mtu.is_none() => {
            let hit = |s: &&mut UdpSock| s.port == e.sport && s.peer == Some((e.dst, e.dport));
            if let Some(s) = st.udp.iter_mut().flatten().find(hit) {
                s.err = Some(if e.refused { tcp_core::ECONNREFUSED } else { tcp_core::EHOSTUNREACH });
            }
        }
        _ => {}
    }
}

/// Send the waiting packets whose next hop answered; ask again for the
/// others, give up on the old ones.
fn run_waitq(st: &mut NetState) {
    if st.waitq.is_empty() {
        return;
    }
    let now = now_ms();
    let mut asked: Vec<Ip> = Vec::new();
    for mut w in core::mem::take(&mut st.waitq) {
        if resolved(st, w.dst) {
            xmit_ip(st, w.proto, w.src, w.dst, w.payload);
        } else if now.saturating_sub(w.since) >= WAIT_MS {
            send_failed(st, w.proto, w.dst, &w.payload, None);
        } else {
            if now.saturating_sub(w.asked) >= ASK_MS {
                w.asked = now;
                if !asked.contains(&w.dst) {
                    asked.push(w.dst);
                    ask(st, w.dst);
                }
            }
            st.waitq.push(w);
        }
    }
}

fn xmit_tcp(st: &mut NetState, outs: Vec<Out>) {
    for o in outs {
        xmit_ip(st, PROTO_TCP, o.src, o.dst, o.bytes);
    }
}

fn flush_tcp(st: &mut NetState) {
    let outs = st.tcp.poll(now_ms());
    xmit_tcp(st, outs);
}

/// An echo reply (the ICMP message as received or rebuilt) for the ping
/// socket that uses its identifier.
fn deliver_echo_reply(st: &mut NetState, from: Ip, msg: Vec<u8>) {
    let id = be16(&msg, 4);
    for s in st.icmp.iter_mut().flatten() {
        if s.v6 == from.is_v6() && s.ident == Some(id) && s.queue.len() < ICMP_QUEUE_MAX {
            s.queue.push_back((from, msg.clone()));
        }
    }
}

fn deliver_udp(st: &mut NetState, from: Ip, to: Ip, sport: u16, dport: u16, data: Vec<u8>) {
    // The most specific socket: connected to the sender, then bound to the
    // address, then the wildcard.
    let score = |s: &UdpSock| {
        let ok = s.port == dport && s.family.takes(to) && s.addr.map_or(true, |a| a == to) && s.peer.map_or(true, |p| p == (from, sport));
        ok.then_some((s.peer.is_some(), s.addr.is_some()))
    };
    if let Some(s) = st.udp.iter_mut().flatten().filter(|s| score(s).is_some()).max_by_key(|s| score(s)) {
        if s.queue.len() < UDP_QUEUE_MAX {
            s.queue.push_back((from, sport, data));
        }
    }
}

/// A packet for this machine: from the loopback queue, or an IPv6 one off
/// the wire.
fn deliver_local(st: &mut NetState, proto: u8, src: Ip, dst: Ip, payload: &[u8]) {
    match proto {
        PROTO_TCP => {
            let outs = st.tcp.input(now_ms(), src, dst, payload);
            xmit_tcp(st, outs);
        }
        PROTO_UDP => {
            if let Some((sport, dport, data)) = parse_udp(src, dst, payload) {
                deliver_udp(st, src, dst, sport, dport, data.to_vec());
            }
        }
        PROTO_ICMP if !dst.is_v6() => {
            if let Some((ty, _c, id, seq, data)) = parse_icmp(payload) {
                if ty == ICMP_ECHO_REQUEST {
                    let m = build_icmp_echo(ICMP_ECHO_REPLY, id, seq, data);
                    xmit_ip(st, PROTO_ICMP, dst, src, m);
                } else if ty == ICMP_ECHO_REPLY {
                    deliver_echo_reply(st, src, payload.to_vec());
                }
            }
        }
        PROTO_ICMP6 if payload.len() >= 8 => match (payload[0], src, dst) {
            // Requests off the wire are answered by ip6_core; this one is ours.
            (ip6_core::ICMP6_ECHO_REQUEST, Ip::V6(s), Ip::V6(d)) => {
                let m = ip6_core::build_icmp6(ip6_core::ICMP6_ECHO_REPLY, &d, &s, &payload[4..]);
                xmit_ip(st, PROTO_ICMP6, dst, src, m);
            }
            (ip6_core::ICMP6_ECHO_REPLY, ..) => deliver_echo_reply(st, src, payload.to_vec()),
            _ => {}
        },
        _ => {}
    }
}

fn input_v6(st: &mut NetState, frame: &[u8]) {
    let Some(s) = st.stack6.as_mut() else { return };
    let out = s.input(now_ms(), frame);
    for f in out.frames {
        netdev::send(&f);
    }
    match out.event {
        Some(Event6::Data { proto, from, to, data }) => deliver_local(st, proto, Ip::V6(from), Ip::V6(to), &data),
        Some(Event6::Error(e)) => icmp_error(st, &e),
        None => {}
    }
}

fn input_v4(st: &mut NetState, frame: &[u8]) {
    let Some(s) = st.stack.as_mut() else { return };
    let me = Ip::V4(s.ip);
    let out = s.input(frame);
    for f in out.frames {
        netdev::send(&f);
    }
    match out.event {
        Some(Event::EchoReply { from, id, seq, data }) => {
            deliver_echo_reply(st, Ip::V4(from), build_icmp_echo(ICMP_ECHO_REPLY, id, seq, &data))
        }
        Some(Event::Udp { dport: dhcp_core::DHCP_CLIENT_PORT, data, .. }) if st.dhcp.is_some() => {
            let out = st.dhcp.as_mut().unwrap().input(now_ms(), &data);
            apply_dhcp(st, out);
        }
        Some(Event::Udp { from, sport, dport, data }) => deliver_udp(st, Ip::V4(from), me, sport, dport, data),
        Some(Event::Tcp { from, to, data }) => {
            let outs = st.tcp.input(now_ms(), from, to, &data);
            xmit_tcp(st, outs);
        }
        Some(Event::Error(e)) => icmp_error(st, &e),
        None => {}
    }
}

/// Pull everything the NIC has, run the loopback queue and the timers.
/// Bounded work per call; call it from every wait loop.
pub fn pump() {
    pump_some();
}

/// `pump`, answering whether anything came in.
fn pump_some() -> bool {
    WORK.store(false, Ordering::Relaxed);
    let mut any = false;
    let mut g = NET.lock();
    let st = &mut *g;
    st.tcp.rng = Some(random_u32);
    // Without a NIC only the loopback queue and the TCP timers run.
    for _ in 0..256 {
        if st.stack.is_none() {
            break;
        }
        let Some(mut frame) = netdev::recv() else { break };
        any = true;
        // A tag that only carries a priority (VLAN 0): as if it were not there.
        if frame.len() >= 18 && frame[12..14] == [0x81, 0] && frame[14] & 0xF == 0 && frame[15] == 0 {
            frame.drain(12..16);
        }
        let asking = st.dhcp.as_ref().map(|d| d.state());
        match parse_eth(&frame).map(|f| f.2) {
            Some(ip6_core::ETHERTYPE_IPV6) => input_v6(st, &frame),
            _ => input_v4(st, &frame),
        }
        if asking.is_some_and(|s| s != dhcp_core::State::Bound) && asking == st.dhcp.as_ref().map(|d| d.state()) {
            unused_dhcp(st, &frame);
        }
    }
    for _ in 0..256 {
        let Some((proto, src, dst, payload)) = st.loopq.pop_front() else { break };
        any = true;
        deliver_local(st, proto, src, dst, &payload);
    }
    if let Some(d) = st.dhcp.as_mut() {
        let out = d.poll(now_ms());
        let asked = !out.frames.is_empty();
        apply_dhcp(st, out);
        // Once, some 12 s after the link came up.
        if asked && st.dhcp.as_ref().is_some_and(|d| d.state() == dhcp_core::State::Selecting && d.tries() == 3) {
            crate::kmod::say("net0: no answer from a DHCP server yet, still asking");
            netdev::report();
        }
    }
    if let Some(s) = st.stack6.as_mut() {
        for f in s.poll(now_ms()) {
            netdev::send(&f);
        }
    }
    run_waitq(st);
    flush_tcp(st);
    drop(g);
    if any {
        wake_waiters(); // what came may be for somebody else
    }
    any
}

// ------------------------------------------------------------------ waking up

/// Something waits for `pump`: a frame announced by an interrupt, or a packet
/// to ourselves.
static WORK: AtomicBool = AtomicBool::new(false);

/// Processes parked on a socket, to be woken by `kick`.  A process that dies
/// parked is dropped at the next one.
static WAITERS: SpinLock<Vec<u64>> = SpinLock::new(Vec::new());

/// There is work: wake whoever waits for the network.  From an interrupt too.
pub fn kick() {
    WORK.store(true, Ordering::Release);
    wake_waiters();
}

fn wake_waiters() {
    let _g = crate::arch::irq::IrqGuard::new();
    let mut w = WAITERS.lock();
    w.retain(|p| crate::user::process::has_live(*p));
    for p in w.iter() {
        crate::user::process::wake_parked(*p);
    }
}

/// The process is about to sleep until something happens on a socket.
pub fn wait_begin(pid: u64) {
    let _g = crate::arch::irq::IrqGuard::new();
    WAITERS.lock().push(pid);
}

pub fn wait_end(pid: u64) {
    let _g = crate::arch::irq::IrqGuard::new();
    WAITERS.lock().retain(|p| *p != pid);
}

/// End of a device's interrupt, which may have called `kick`.  `from_user`: it
/// interrupted ring 3, so no kernel lock is held.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub fn after_interrupt(from_user: bool) {
    if from_user && WORK.load(Ordering::Acquire) {
        pump();
    }
    crate::user::process::on_wake(from_user);
}

/// `pump` from the scheduler -- its idle loop, and the tick when it interrupts
/// user code -- when there is work, and every 50 ms for the timers and the cards
/// without an interrupt.  True when it did something: a sleeper may be ready.
pub fn background_pump() -> bool {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = now_ms();
    if WORK.load(Ordering::Acquire) || now.saturating_sub(LAST.load(Ordering::Relaxed)) >= 50 {
        LAST.store(now, Ordering::Relaxed);
        return pump_some() || WORK.load(Ordering::Acquire);
    }
    false
}

/// Transmit what the DHCP client produced and apply a lease change to net0.
/// Log a DHCP message for a client that is of no use to us (the first few).
fn unused_dhcp(st: &mut NetState, f: &[u8]) {
    let hlen = f.get(14).map_or(0, |b| (b & 0xF) as usize * 4);
    let Some(m) = f.get(14 + hlen + 8..) else { return };
    if f[12..14] != [8, 0] || f[23] != 17 || f[14 + hlen + 2..14 + hlen + 4] != [0, 68] || m.len() < 34 || st.dhcp_logged >= 4 {
        return;
    }
    st.dhcp_logged += 1;
    let ours = st.stack.as_ref().is_some_and(|s| m[28..34] == s.mac);
    crate::kmod::say(&alloc::format!(
        "net0: DHCP message from {}.{}.{}.{} not used ({} bytes, {})",
        f[26], f[27], f[28], f[29], m.len(), if ours { "for us" } else { "for another machine" }
    ));
}

fn apply_dhcp(st: &mut NetState, out: dhcp_core::Output) {
    for f in out.frames {
        if !netdev::send(&f) {
            st.no_link = true;
            if let Some(d) = st.dhcp.as_mut() {
                d.unsent(now_ms());
            }
        } else if core::mem::take(&mut st.no_link) {
            // The link just came up: what IPv6 asked before is lost as well.
            if let (Some(s6), Some(s)) = (st.stack6.as_mut(), st.stack.as_ref()) {
                *s6 = Stack6::new(s.mac, now_ms());
            }
        }
    }
    match out.event {
        Some(dhcp_core::Event::Bound(l)) => {
            let (i, g) = (l.ip, l.gateway);
            crate::kmod::say(&alloc::format!(
                "net0: {}.{}.{}.{} from DHCP, gateway {}.{}.{}.{}",
                i[0], i[1], i[2], i[3], g[0], g[1], g[2], g[3]
            ));
            if let Some(s) = st.stack.as_mut() {
                s.ip = l.ip;
                s.mask = l.mask;
                s.gateway = l.gateway;
            }
            st.dns = l.dns;
        }
        Some(dhcp_core::Event::Lost) => {
            // No address to speak from until the next lease; keep the old one
            // configured rather than strand the sockets, DISCOVER is out.
            st.dns = [0; 4];
        }
        None => {}
    }
}

// ------------------------------------------------------------------ routing

fn resolved(st: &NetState, dst: Ip) -> bool {
    match dst {
        Ip::V4(d) => st.stack.as_ref().map_or(false, |s| s.arp_lookup(s.next_hop(d)).is_some()),
        Ip::V6(d) => st.stack6.as_ref().map_or(false, |s| s.resolved(&d)),
    }
}

fn ask(st: &NetState, dst: Ip) {
    let req = match dst {
        Ip::V4(d) => st.stack.as_ref().map(|s| s.arp_request(s.next_hop(d))),
        Ip::V6(d) => st.stack6.as_ref().and_then(|s| s.probe(&d, now_ms())),
    };
    if let Some(f) = req {
        netdev::send(&f);
    }
}

/// Can a packet to `dst` leave right now (the next hop's MAC is known, or
/// the destination is this machine)?
pub fn route_ready(dst: Ip) -> bool {
    let g = NET.lock();
    is_local(&g, dst) || resolved(&g, dst)
}

/// Is there a way to `dst` at all?  `Err(true)`: not yet, IPv6 is still
/// configuring itself.
pub fn route_exists(dst: Ip) -> Result<(), bool> {
    let g = NET.lock();
    if src_for(&g, dst).is_some() {
        return Ok(());
    }
    Err(dst.is_v6() && g.stack6.as_ref().map_or(false, |s| s.configuring()))
}

/// Is `ip` one of this machine's own addresses (loopback, or net0's)?
pub fn is_local_addr(ip: Ip) -> bool {
    is_local(&NET.lock(), ip)
}

/// The source address a socket gets when talking to `dst`.
pub fn local_addr_for(dst: Ip) -> Option<Ip> {
    src_for(&NET.lock(), dst)
}

/// Ask who has the next hop of `dst`.
pub fn arp_probe(dst: Ip) {
    let g = NET.lock();
    if !is_local(&g, dst) {
        ask(&g, dst);
    }
}

// ---------------------------------------------------------------------- TCP

pub fn tcp_new(family: Family) -> usize {
    NET.lock().tcp.new_sock_in(family)
}

/// Bind to `port` (0: a free one) of `addr` (None: every address).
pub fn tcp_bind(id: usize, addr: Option<Ip>, port: u16) -> Result<(), i32> {
    NET.lock().tcp.bind_addr(id, addr, port)
}

pub fn tcp_set_family(id: usize, family: Family) {
    NET.lock().tcp.set_family(id, family)
}

pub fn tcp_listen(id: usize, backlog: usize) -> Result<(), i32> {
    NET.lock().tcp.listen(id, backlog)
}

pub fn tcp_connect(id: usize, dst: Ip, dport: u16) -> Result<(), i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    st.tcp.rng = Some(random_u32);
    let lip = src_for(st, dst).ok_or(ENETUNREACH)?;
    let outs = st.tcp.connect(id, now_ms(), lip, dst, dport)?;
    xmit_tcp(st, outs);
    Ok(())
}

pub fn tcp_accept(id: usize) -> Result<Option<usize>, i32> {
    NET.lock().tcp.accept(id)
}

pub fn tcp_write(id: usize, data: &[u8]) -> Result<usize, i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    let n = st.tcp.write(id, data)?;
    flush_tcp(st);
    Ok(n)
}

pub fn tcp_read(id: usize, max: usize) -> Read {
    let mut g = NET.lock();
    let st = &mut *g;
    let r = st.tcp.read(id, max);
    flush_tcp(st); // a window update, if the read opened room
    r
}

pub fn tcp_peek(id: usize, max: usize) -> Read {
    NET.lock().tcp.peek(id, max)
}

pub fn tcp_shutdown_write(id: usize) {
    let mut g = NET.lock();
    let st = &mut *g;
    st.tcp.shutdown_write(id);
    flush_tcp(st);
}

pub fn tcp_close(id: usize) {
    let mut g = NET.lock();
    let st = &mut *g;
    let outs = st.tcp.close(id);
    xmit_tcp(st, outs);
    flush_tcp(st);
}

pub fn tcp_info(id: usize) -> Option<Info> {
    NET.lock().tcp.info(id)
}

// ---------------------------------------------------------------------- UDP

fn slot<T>(v: &mut Vec<Option<T>>, item: T) -> usize {
    if let Some(i) = v.iter().position(|x| x.is_none()) {
        v[i] = Some(item);
        i
    } else {
        v.push(Some(item));
        v.len() - 1
    }
}

pub fn udp_new(family: Family) -> usize {
    slot(&mut NET.lock().udp, UdpSock { port: 0, family, addr: None, peer: None, err: None, queue: VecDeque::new() })
}

fn udp_sock(st: &mut NetState, id: usize) -> Result<&mut UdpSock, i32> {
    st.udp.get_mut(id).and_then(|s| s.as_mut()).ok_or(EINVAL)
}

pub fn udp_set_family(id: usize, family: Family) {
    if let Ok(s) = udp_sock(&mut NET.lock(), id) {
        s.family = family;
    }
}

/// A free port, at random: a forged answer (DNS above all) has to guess it.
fn alloc_udp_port(st: &NetState) -> u16 {
    loop {
        let p = 32768 + (random_u32() % 28_000) as u16;
        if !st.udp.iter().flatten().any(|s| s.port == p) {
            return p;
        }
    }
}

/// Bind to `port` (0: pick a free one) of `addr` (None: every address);
/// returns the port.
pub fn udp_bind(id: usize, addr: Option<Ip>, port: u16) -> Result<u16, i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    let port = if port == 0 { alloc_udp_port(st) } else { port };
    let family = udp_sock(st, id)?.family;
    if st
        .udp
        .iter()
        .enumerate()
        .any(|(i, s)| i != id && s.as_ref().map_or(false, |s| s.port == port && bind_conflict(family, addr, s.family, s.addr)))
    {
        return Err(EADDRINUSE);
    }
    let s = udp_sock(st, id)?;
    s.port = port;
    s.addr = addr;
    Ok(port)
}

/// Set (or clear) the peer; what others sent before is dropped.
pub fn udp_connect(id: usize, peer: Option<(Ip, u16)>) -> Result<(), i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    if udp_sock(st, id)?.port == 0 {
        let p = alloc_udp_port(st);
        udp_sock(st, id)?.port = p;
    }
    let s = udp_sock(st, id)?;
    s.peer = peer;
    s.err = None;
    if let Some(p) = peer {
        s.queue.retain(|q| (q.0, q.1) == p);
    }
    Ok(())
}

pub fn udp_port(id: usize) -> u16 {
    udp_sock(&mut NET.lock(), id).map_or(0, |s| s.port)
}

/// The address the socket is bound to, if one was given.
pub fn udp_addr(id: usize) -> Option<Ip> {
    udp_sock(&mut NET.lock(), id).ok()?.addr
}

pub fn udp_send(id: usize, dst: Ip, dport: u16, data: &[u8]) -> Result<usize, i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    let max = match dst {
        Ip::V4(_) => MAX_IP_PAYLOAD - 8,
        Ip::V6(_) => st.stack6.as_ref().map_or(1500, |s| s.mtu) - ip6_core::HDR6 - 8,
    };
    if data.len() > max {
        return Err(EMSGSIZE);
    }
    let mut src = src_for(st, dst).ok_or(ENETUNREACH)?;
    let s = udp_sock(st, id)?;
    if let Some(e) = s.err.take() {
        return Err(e);
    }
    if let Some(a) = s.addr {
        if a.is_v6() != dst.is_v6() {
            return Err(EINVAL);
        }
        src = a;
    }
    if s.port == 0 {
        let p = alloc_udp_port(st);
        udp_sock(st, id)?.port = p;
    }
    let sport = udp_sock(st, id)?.port;
    let seg = build_udp(src, dst, sport, dport, data);
    xmit_ip(st, PROTO_UDP, src, dst, seg);
    Ok(data.len())
}

/// The next datagram (left in the queue for `peek`); `Ok(None)`: nothing yet.
pub fn udp_recv(id: usize, peek: bool) -> Result<Option<(Ip, u16, Vec<u8>)>, i32> {
    let mut g = NET.lock();
    let s = udp_sock(&mut g, id)?;
    if peek && !s.queue.is_empty() {
        return Ok(s.queue.front().cloned());
    }
    if let Some(d) = s.queue.pop_front() {
        return Ok(Some(d));
    }
    s.err.take().map_or(Ok(None), Err)
}

/// The size of the next datagram (FIONREAD).
pub fn udp_next_len(id: usize) -> usize {
    udp_sock(&mut NET.lock(), id).ok().and_then(|s| s.queue.front()).map_or(0, |d| d.2.len())
}

/// The pending error, cleared (SO_ERROR).
pub fn udp_take_err(id: usize) -> Option<i32> {
    udp_sock(&mut NET.lock(), id).ok()?.err.take()
}

pub fn udp_readable(id: usize) -> bool {
    NET.lock().udp.get(id).and_then(|s| s.as_ref()).map_or(false, |s| !s.queue.is_empty() || s.err.is_some())
}

pub fn udp_close(id: usize) {
    if let Some(s) = NET.lock().udp.get_mut(id) {
        *s = None;
    }
}

// --------------------------------------------------------------------- ICMP

pub fn icmp_new(v6: bool) -> usize {
    slot(&mut NET.lock().icmp, IcmpSock { v6, ident: None, queue: VecDeque::new() })
}

/// Send the echo request in `msg` (an ICMP message, header included).  The
/// socket then receives the replies carrying the same identifier.
pub fn icmp_send(id: usize, dst: Ip, msg: &[u8]) -> Result<usize, i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    if msg.len() < 8 || msg[0] != if dst.is_v6() { ip6_core::ICMP6_ECHO_REQUEST } else { ICMP_ECHO_REQUEST } {
        return Err(EINVAL);
    }
    if msg.len() > if dst.is_v6() { 1500 - ip6_core::HDR6 } else { MAX_IP_PAYLOAD } {
        return Err(EMSGSIZE);
    }
    let src = src_for(st, dst).ok_or(ENETUNREACH)?;
    let ident = u16::from_be_bytes([msg[4], msg[5]]);
    let seq = u16::from_be_bytes([msg[6], msg[7]]);
    st.icmp.get_mut(id).and_then(|s| s.as_mut()).ok_or(EINVAL)?.ident = Some(ident);
    match (src, dst) {
        (Ip::V6(s), Ip::V6(d)) => {
            let m = ip6_core::build_echo6(ip6_core::ICMP6_ECHO_REQUEST, &s, &d, ident, seq, &msg[8..]);
            xmit_ip(st, PROTO_ICMP6, src, dst, m);
        }
        _ => xmit_ip(st, PROTO_ICMP, src, dst, build_icmp_echo(ICMP_ECHO_REQUEST, ident, seq, &msg[8..])),
    }
    Ok(msg.len())
}

pub fn icmp_recv(id: usize) -> Option<(Ip, Vec<u8>)> {
    NET.lock().icmp.get_mut(id)?.as_mut()?.queue.pop_front()
}

pub fn icmp_readable(id: usize) -> bool {
    NET.lock().icmp.get(id).and_then(|s| s.as_ref()).map_or(false, |s| !s.queue.is_empty())
}

pub fn icmp_close(id: usize) {
    if let Some(s) = NET.lock().icmp.get_mut(id) {
        *s = None;
    }
}

// --------------------------------------------------------- kernel shell ping

#[derive(Debug, PartialEq, Eq)]
pub enum PingError {
    NoInterface,
    /// The next hop never answered ARP.
    Unreachable,
    TooBig,
}

/// Send one echo request to `dst` and wait up to `timeout_ms` for its reply
/// (kernel shell; busy-waits).  Ok(Some(round trip in microseconds)), or
/// Ok(None) on timeout.
pub fn ping(dst: Ip4, id: u16, seq: u16, payload: &[u8], timeout_ms: u64) -> Result<Option<u64>, PingError> {
    use crate::hw::hal;
    let dst = Ip::V4(dst);
    if !up() {
        return Err(PingError::NoInterface);
    }
    if payload.len() + 8 > MAX_IP_PAYLOAD {
        return Err(PingError::TooBig);
    }
    if !route_ready(dst) {
        arp_probe(dst);
        let ok = hal::wait_event(1_000, || {
            pump();
            route_ready(dst)
        });
        if !ok {
            return Err(PingError::Unreachable);
        }
    }
    let sock = icmp_new(false);
    let msg = build_icmp_echo(ICMP_ECHO_REQUEST, id, seq, payload);
    let sent_at = crate::arch::clock::now_ns();
    let _ = icmp_send(sock, dst, &msg);
    let mut rtt = None;
    hal::wait_event(timeout_ms, || {
        pump();
        while let Some((from, m)) = icmp_recv(sock) {
            if from == dst && m.len() >= 8 && u16::from_be_bytes([m[6], m[7]]) == seq {
                rtt = Some((crate::arch::clock::now_ns() - sent_at) / 1_000);
                return true;
            }
        }
        false
    });
    icmp_close(sock);
    Ok(rtt)
}
