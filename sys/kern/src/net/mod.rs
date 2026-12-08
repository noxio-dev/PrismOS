// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Networking: the kernel half that ties the pure protocol cores (`net_core`:
// Ethernet / ARP / IPv4 / ICMP / UDP, `tcp_core`: TCP; both host-tested by
// tests/net_host.rs) to the NIC driver (`hw::virtio_net`) and to the socket
// layer (`user/fd/inet.rs`).
//
// One lock (`NET`) guards all state: the interface, the TCP table, the UDP
// and ICMP socket tables and the loopback queue.  There is no network thread
// and no interrupt: `pump()` pulls frames from the NIC, runs the timers and
// pushes pending segments out, and every blocking socket operation calls it
// in its wait loop (so does poll / select readiness).  Nothing here ever
// sleeps; waiting is the caller's business (it parks, `pump`s and re-checks).
//
// DHCP: unless the command line has `ip=` (or `nodhcp`), `init` starts a DHCP
// client (`dhcp_core`, pulled by `pump` like everything else).  The static
// default below stays in force until a lease comes in.
//
// Two interfaces: `lo` (127.0.0.0/8 and the machine's own address, delivered
// through an in-memory queue) and `net0` (the virtio-net NIC; 10.0.2.15/24 via
// 10.0.2.2 -- QEMU's user-mode network -- unless the kernel command line says
// `ip=`, `netmask=`, `gw=`; `ifconfig` can change them at run time).

pub mod dhcp_core;
pub mod net_core;
pub mod tcp_core;

use crate::hw::virtio_net;
use crate::lib::spin::SpinLock;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use dhcp_core::Dhcp;
use net_core::*;
use tcp_core::{Info, Out, Read, Tcp};

pub const EMSGSIZE: i32 = 90;
pub const EADDRINUSE: i32 = 98;
pub const ENETUNREACH: i32 = 101;
pub const EINVAL: i32 = 22;

const UDP_QUEUE_MAX: usize = 64;
const ICMP_QUEUE_MAX: usize = 64;

struct UdpSock {
    port: u16,
    queue: VecDeque<(Ip4, u16, Vec<u8>)>,
}

struct IcmpSock {
    ident: Option<u16>,
    queue: VecDeque<(Ip4, Vec<u8>)>,
}

struct NetState {
    stack: Option<Stack>,
    tcp: Tcp,
    udp: Vec<Option<UdpSock>>,
    icmp: Vec<Option<IcmpSock>>,
    /// (protocol, source, destination, IP payload) waiting to be delivered locally.
    loopq: VecDeque<(u8, Ip4, Ip4, Vec<u8>)>,
    next_udp_port: u16,
    /// The DHCP client, while one runs (no `ip=` on the command line, and `ifconfig` has not set an address by hand).
    dhcp: Option<Dhcp>,
    /// The DNS server of the lease (all zeros: none).
    dns: Ip4,
}

static NET: SpinLock<NetState> = SpinLock::new(NetState {
    stack: None,
    tcp: Tcp::new(),
    udp: Vec::new(),
    icmp: Vec::new(),
    loopq: VecDeque::new(),
    next_udp_port: 40000,
    dhcp: None,
    dns: [0; 4],
});

fn now_ms() -> u64 {
    crate::hw::clock::now_ns() / 1_000_000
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

/// Bring the interface up if a NIC was found.  `cmdline` carries the optional
/// `ip=` / `netmask=` / `gw=` overrides.
pub fn init(cmdline: &str) -> bool {
    let Some(mac) = virtio_net::mac() else { return false };
    let mut ip = [10, 0, 2, 15];
    let mut mask = [255, 255, 255, 0];
    let mut gw = [10, 0, 2, 2];
    let mut use_dhcp = true;
    for o in cmdline.split_whitespace() {
        if o == "nodhcp" {
            use_dhcp = false;
        } else if let Some(v) = o.strip_prefix("ip=").and_then(parse_ip) {
            use_dhcp = false; // a static address was asked for
            ip = v;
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
        let out = d.start(now_ms());
        stack.dhcp_open = true;
        for f in out.frames {
            let _ = virtio_net::send(&f);
        }
        g.dhcp = Some(d);
    }
    g.stack = Some(stack);
    true
}

/// The DNS server DHCP handed out, if any.
pub fn dns_server() -> Option<Ip4> {
    let d = NET.lock().dns;
    if d == [0; 4] { None } else { Some(d) }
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

fn is_local(st: &NetState, dst: Ip4) -> bool {
    dst[0] == 127 || st.stack.as_ref().map_or(false, |s| s.ip == dst)
}

fn src_for(st: &NetState, dst: Ip4) -> Option<Ip4> {
    if dst[0] == 127 {
        return Some([127, 0, 0, 1]);
    }
    st.stack.as_ref().map(|s| s.ip)
}

/// Send one IP packet: into the loopback queue when the destination is this
/// machine, else framed and handed to the NIC.  A missing ARP entry sends the
/// request and drops the packet (the callers resolve first; TCP retransmits).
fn xmit_ip(st: &mut NetState, proto: u8, src: Ip4, dst: Ip4, payload: Vec<u8>) {
    if is_local(st, dst) {
        st.loopq.push_back((proto, src, dst, payload));
        return;
    }
    let Some(stack) = st.stack.as_mut() else { return };
    match stack.send_ip(proto, dst, &payload) {
        Ok(f) => {
            let _ = virtio_net::send(&f);
        }
        Err(SendError::NeedArp(req)) => {
            let _ = virtio_net::send(&req);
        }
        Err(SendError::TooBig) => {}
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

fn deliver_echo_reply(st: &mut NetState, from: Ip4, id: u16, seq: u16, data: &[u8]) {
    let msg = build_icmp_echo(ICMP_ECHO_REPLY, id, seq, data);
    for s in st.icmp.iter_mut().flatten() {
        if s.ident == Some(id) && s.queue.len() < ICMP_QUEUE_MAX {
            s.queue.push_back((from, msg.clone()));
        }
    }
}

fn deliver_udp(st: &mut NetState, from: Ip4, sport: u16, dport: u16, data: Vec<u8>) {
    if let Some(s) = st.udp.iter_mut().flatten().find(|s| s.port == dport) {
        if s.queue.len() < UDP_QUEUE_MAX {
            s.queue.push_back((from, sport, data));
        }
    }
}

/// A packet for this machine that did not come through the NIC (loopback).
fn deliver_local(st: &mut NetState, proto: u8, src: Ip4, dst: Ip4, payload: &[u8]) {
    match proto {
        PROTO_TCP => {
            let outs = st.tcp.input(now_ms(), src, dst, payload);
            xmit_tcp(st, outs);
        }
        PROTO_UDP => {
            if let Some((sport, dport, data)) = parse_udp(src, dst, payload) {
                deliver_udp(st, src, sport, dport, data.to_vec());
            }
        }
        PROTO_ICMP => {
            if let Some((ty, _c, id, seq, data)) = parse_icmp(payload) {
                if ty == ICMP_ECHO_REQUEST {
                    let m = build_icmp_echo(ICMP_ECHO_REPLY, id, seq, data);
                    xmit_ip(st, PROTO_ICMP, dst, src, m);
                } else if ty == ICMP_ECHO_REPLY {
                    deliver_echo_reply(st, src, id, seq, data);
                }
            }
        }
        _ => {}
    }
}

/// Pull everything the NIC has, run the loopback queue and the TCP timers.
/// Bounded work per call; call it from every wait loop.
pub fn pump() {
    let mut g = NET.lock();
    let st = &mut *g;
    // Without a NIC only the loopback queue and the TCP timers run.
    for _ in 0..64 {
        if st.stack.is_none() {
            break;
        }
        let Some(frame) = virtio_net::recv() else { break };
        let out = st.stack.as_mut().unwrap().input(&frame);
        for f in out.frames {
            let _ = virtio_net::send(&f);
        }
        match out.event {
            Some(Event::EchoReply { from, id, seq, data }) => deliver_echo_reply(st, from, id, seq, &data),
            Some(Event::Udp { dport: dhcp_core::DHCP_CLIENT_PORT, data, .. }) if st.dhcp.is_some() => {
                let out = st.dhcp.as_mut().unwrap().input(now_ms(), &data);
                apply_dhcp(st, out);
            }
            Some(Event::Udp { from, sport, dport, data }) => deliver_udp(st, from, sport, dport, data),
            Some(Event::Tcp { from, to, data }) => {
                let outs = st.tcp.input(now_ms(), from, to, &data);
                xmit_tcp(st, outs);
            }
            None => {}
        }
    }
    for _ in 0..256 {
        let Some((proto, src, dst, payload)) = st.loopq.pop_front() else { break };
        deliver_local(st, proto, src, dst, &payload);
    }
    if let Some(d) = st.dhcp.as_mut() {
        let out = d.poll(now_ms());
        apply_dhcp(st, out);
    }
    flush_tcp(st);
}

/// Transmit what the DHCP client produced and apply a lease change to net0.
fn apply_dhcp(st: &mut NetState, out: dhcp_core::Output) {
    for f in out.frames {
        let _ = virtio_net::send(&f);
    }
    match out.event {
        Some(dhcp_core::Event::Bound(l)) => {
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

/// Can a packet to `dst` leave right now (the next hop's MAC is known, or
/// the destination is this machine)?
pub fn route_ready(dst: Ip4) -> bool {
    let g = NET.lock();
    let Some(s) = g.stack.as_ref() else { return false };
    is_local(&g, dst) || s.arp_lookup(s.next_hop(dst)).is_some()
}

/// Is `ip` one of this machine's own addresses (127/8, or net0's)?
pub fn is_local_addr(ip: Ip4) -> bool {
    is_local(&NET.lock(), ip)
}

/// The source address a socket gets when talking to `dst`.
pub fn local_addr_for(dst: Ip4) -> Ip4 {
    src_for(&NET.lock(), dst).unwrap_or([0; 4])
}

/// Ask who has the next hop of `dst`.
pub fn arp_probe(dst: Ip4) {
    let g = NET.lock();
    if let Some(s) = g.stack.as_ref() {
        if !is_local(&g, dst) {
            let req = s.arp_request(s.next_hop(dst));
            let _ = virtio_net::send(&req);
        }
    }
}

// ---------------------------------------------------------------------- TCP

pub fn tcp_new() -> usize {
    NET.lock().tcp.new_sock()
}

pub fn tcp_bind(id: usize, port: u16) -> Result<(), i32> {
    NET.lock().tcp.bind(id, port)
}

pub fn tcp_listen(id: usize, backlog: usize) -> Result<(), i32> {
    NET.lock().tcp.listen(id, backlog)
}

pub fn tcp_connect(id: usize, dst: Ip4, dport: u16) -> Result<(), i32> {
    let mut g = NET.lock();
    let st = &mut *g;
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

pub fn udp_new() -> usize {
    slot(&mut NET.lock().udp, UdpSock { port: 0, queue: VecDeque::new() })
}

fn alloc_udp_port(st: &mut NetState) -> u16 {
    loop {
        let p = st.next_udp_port;
        st.next_udp_port = if p >= 49000 { 40000 } else { p + 1 };
        if !st.udp.iter().flatten().any(|s| s.port == p) {
            return p;
        }
    }
}

/// Bind to `port` (0: pick a free one); returns the port.
pub fn udp_bind(id: usize, port: u16) -> Result<u16, i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    let port = if port == 0 { alloc_udp_port(st) } else { port };
    if st.udp.iter().enumerate().any(|(i, s)| i != id && s.as_ref().map_or(false, |s| s.port == port)) {
        return Err(EADDRINUSE);
    }
    st.udp.get_mut(id).and_then(|s| s.as_mut()).ok_or(EINVAL)?.port = port;
    Ok(port)
}

pub fn udp_port(id: usize) -> u16 {
    NET.lock().udp.get(id).and_then(|s| s.as_ref()).map_or(0, |s| s.port)
}

pub fn udp_send(id: usize, dst: Ip4, dport: u16, data: &[u8]) -> Result<usize, i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    if data.len() > MAX_IP_PAYLOAD - 8 {
        return Err(EMSGSIZE);
    }
    let src = src_for(st, dst).ok_or(ENETUNREACH)?;
    let mut sport = st.udp.get(id).and_then(|s| s.as_ref()).ok_or(EINVAL)?.port;
    if sport == 0 {
        sport = alloc_udp_port(st);
        st.udp[id].as_mut().unwrap().port = sport;
    }
    let seg = build_udp(src, dst, sport, dport, data);
    xmit_ip(st, PROTO_UDP, src, dst, seg);
    Ok(data.len())
}

pub fn udp_recv(id: usize) -> Option<(Ip4, u16, Vec<u8>)> {
    NET.lock().udp.get_mut(id)?.as_mut()?.queue.pop_front()
}

pub fn udp_readable(id: usize) -> bool {
    NET.lock().udp.get(id).and_then(|s| s.as_ref()).map_or(false, |s| !s.queue.is_empty())
}

pub fn udp_close(id: usize) {
    if let Some(s) = NET.lock().udp.get_mut(id) {
        *s = None;
    }
}

// --------------------------------------------------------------------- ICMP

pub fn icmp_new() -> usize {
    slot(&mut NET.lock().icmp, IcmpSock { ident: None, queue: VecDeque::new() })
}

/// Send the echo request in `msg` (an ICMP message, header included).  The
/// socket then receives the replies carrying the same identifier.
pub fn icmp_send(id: usize, dst: Ip4, msg: &[u8]) -> Result<usize, i32> {
    let mut g = NET.lock();
    let st = &mut *g;
    if msg.len() < 8 || msg[0] != ICMP_ECHO_REQUEST {
        return Err(EINVAL);
    }
    if msg.len() > MAX_IP_PAYLOAD {
        return Err(EMSGSIZE);
    }
    let src = src_for(st, dst).ok_or(ENETUNREACH)?;
    let ident = u16::from_be_bytes([msg[4], msg[5]]);
    let seq = u16::from_be_bytes([msg[6], msg[7]]);
    st.icmp.get_mut(id).and_then(|s| s.as_mut()).ok_or(EINVAL)?.ident = Some(ident);
    let m = build_icmp_echo(ICMP_ECHO_REQUEST, ident, seq, &msg[8..]);
    xmit_ip(st, PROTO_ICMP, src, dst, m);
    Ok(msg.len())
}

pub fn icmp_recv(id: usize) -> Option<(Ip4, Vec<u8>)> {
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
    let sock = icmp_new();
    let msg = build_icmp_echo(ICMP_ECHO_REQUEST, id, seq, payload);
    let sent_at = crate::hw::clock::now_ns();
    let _ = icmp_send(sock, dst, &msg);
    let mut rtt = None;
    hal::wait_event(timeout_ms, || {
        pump();
        while let Some((from, m)) = icmp_recv(sock) {
            if from == dst && m.len() >= 8 && u16::from_be_bytes([m[6], m[7]]) == seq {
                rtt = Some((crate::hw::clock::now_ns() - sent_at) / 1_000);
                return true;
            }
        }
        false
    });
    icmp_close(sock);
    Ok(rtt)
}
