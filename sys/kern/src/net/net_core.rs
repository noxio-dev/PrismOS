// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The network protocol core: Ethernet II, ARP, IPv4, ICMP echo and UDP, as a
// pure state machine over byte frames.  No hardware, no kernel services: a
// frame goes in (`Stack::input`), frames to transmit and an optional event
// come out.  That is what lets tests/net_host.rs compile this file unchanged
// and run it on the host (`make nettest`).
//
// Not here (yet): IP fragmentation / reassembly (fragments are
// dropped), IP options (a header with options is accepted, the options are
// ignored), ARP timeouts.

extern crate alloc;

use alloc::vec::Vec;

pub type Mac = [u8; 6];
pub type Ip4 = [u8; 4];

/// An address of either family: what TCP, the sockets and the glue carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ip {
    V4(Ip4),
    V6([u8; 16]),
}

impl From<Ip4> for Ip {
    fn from(a: Ip4) -> Ip {
        Ip::V4(a)
    }
}

impl From<[u8; 16]> for Ip {
    fn from(a: [u8; 16]) -> Ip {
        Ip::V6(a)
    }
}

impl Ip {
    pub fn is_v6(&self) -> bool {
        matches!(self, Ip::V6(_))
    }

    /// 0.0.0.0 or `::`.
    pub fn is_unspecified(&self) -> bool {
        matches!(self, Ip::V4([0, 0, 0, 0])) || *self == Ip::V6([0; 16])
    }
}

/// An ICMP / ICMPv6 error about a packet we sent: what the quoted headers
/// say, and what is wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Icmp {
    pub dst: Ip,
    pub proto: u8,
    pub sport: u16,
    pub dport: u16,
    /// The TCP sequence number of the quoted segment (UDP: length, checksum).
    pub seq: u32,
    /// "Packet too big": the MTU of the path.  None: unreachable.
    pub mtu: Option<usize>,
    /// The port is closed, as opposed to the host being out of reach.
    pub refused: bool,
}

pub const BROADCAST_MAC: Mac = [0xff; 6];
pub const ETH_HDR: usize = 14;
pub const ETH_MIN: usize = 60; // without the FCS: shorter frames are padded
pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;
pub const ICMP_ECHO_REPLY: u8 = 0;
pub const ICMP_UNREACH: u8 = 3;
pub const ICMP_ECHO_REQUEST: u8 = 8;
pub const ARP_REQUEST: u16 = 1;
pub const ARP_REPLY: u16 = 2;
/// The largest IPv4 payload one Ethernet frame carries (MTU 1500 - header).
pub const MAX_IP_PAYLOAD: usize = 1500 - 20;
const ARP_CACHE_MAX: usize = 32;

// ------------------------------------------------------------------ helpers

pub fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

/// The Internet checksum (RFC 1071) of `data`, folded and complemented.
pub fn checksum(data: &[u8]) -> u16 {
    checksum_parts(&[data])
}

pub fn checksum_parts(parts: &[&[u8]]) -> u16 {
    let mut sum: u32 = 0;
    let mut odd: Option<u8> = None;
    for part in parts {
        for &b in part.iter() {
            match odd.take() {
                Some(hi) => sum += u16::from_be_bytes([hi, b]) as u32,
                None => odd = Some(b),
            }
        }
    }
    if let Some(hi) = odd {
        sum += (hi as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// The checksum of a TCP, UDP or ICMPv6 message with the pseudo-header of its
/// family; 0 when `seg` carries a correct one.
pub fn pseudo_checksum(src: Ip, dst: Ip, proto: u8, seg: &[u8]) -> u16 {
    let tail = [0, proto, (seg.len() >> 8) as u8, seg.len() as u8];
    match (src, dst) {
        (Ip::V4(s), Ip::V4(d)) => checksum_parts(&[&s, &d, &tail, seg]),
        (Ip::V6(s), Ip::V6(d)) => checksum_parts(&[&s, &d, &tail, seg]),
        _ => 1, // no such packet: never verifies
    }
}

// ----------------------------------------------------------------- ethernet

pub fn build_eth(dst: Mac, src: Mac, ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity((ETH_HDR + payload.len()).max(ETH_MIN));
    f.extend_from_slice(&dst);
    f.extend_from_slice(&src);
    f.extend_from_slice(&ethertype.to_be_bytes());
    f.extend_from_slice(payload);
    if f.len() < ETH_MIN {
        f.resize(ETH_MIN, 0);
    }
    f
}

/// (destination, source, ethertype, payload) of a frame.
pub fn parse_eth(frame: &[u8]) -> Option<(Mac, Mac, u16, &[u8])> {
    if frame.len() < ETH_HDR {
        return None;
    }
    let mut dst = [0u8; 6];
    let mut src = [0u8; 6];
    dst.copy_from_slice(&frame[0..6]);
    src.copy_from_slice(&frame[6..12]);
    Some((dst, src, be16(frame, 12), &frame[ETH_HDR..]))
}

// --------------------------------------------------------------------- arp

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arp {
    pub op: u16,
    pub smac: Mac,
    pub sip: Ip4,
    pub tmac: Mac,
    pub tip: Ip4,
}

pub fn build_arp(a: &Arp) -> Vec<u8> {
    let mut p = Vec::with_capacity(28);
    p.extend_from_slice(&1u16.to_be_bytes()); // hardware: Ethernet
    p.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes()); // protocol: IPv4
    p.push(6);
    p.push(4);
    p.extend_from_slice(&a.op.to_be_bytes());
    p.extend_from_slice(&a.smac);
    p.extend_from_slice(&a.sip);
    p.extend_from_slice(&a.tmac);
    p.extend_from_slice(&a.tip);
    p
}

pub fn parse_arp(p: &[u8]) -> Option<Arp> {
    if p.len() < 28 || be16(p, 0) != 1 || be16(p, 2) != ETHERTYPE_IPV4 || p[4] != 6 || p[5] != 4 {
        return None;
    }
    let mut a = Arp { op: be16(p, 6), smac: [0; 6], sip: [0; 4], tmac: [0; 6], tip: [0; 4] };
    a.smac.copy_from_slice(&p[8..14]);
    a.sip.copy_from_slice(&p[14..18]);
    a.tmac.copy_from_slice(&p[18..24]);
    a.tip.copy_from_slice(&p[24..28]);
    Some(a)
}

// -------------------------------------------------------------------- ipv4

pub struct Ipv4<'a> {
    pub proto: u8,
    pub src: Ip4,
    pub dst: Ip4,
    pub payload: &'a [u8],
}

pub fn build_ipv4(proto: u8, src: Ip4, dst: Ip4, id: u16, payload: &[u8]) -> Vec<u8> {
    let total = 20 + payload.len();
    let mut h = Vec::with_capacity(total);
    h.push(0x45); // version 4, 5 words
    h.push(0); // DSCP / ECN
    h.extend_from_slice(&(total as u16).to_be_bytes());
    h.extend_from_slice(&id.to_be_bytes());
    h.extend_from_slice(&0x4000u16.to_be_bytes()); // DF
    h.push(64); // TTL
    h.push(proto);
    h.extend_from_slice(&[0, 0]); // checksum, filled below
    h.extend_from_slice(&src);
    h.extend_from_slice(&dst);
    let c = checksum(&h[..20]);
    h[10..12].copy_from_slice(&c.to_be_bytes());
    h.extend_from_slice(payload);
    h
}

/// A valid, unfragmented IPv4 packet; None for anything else (bad version,
/// bad header checksum, truncated, fragment).  Trailing Ethernet padding past
/// the IP total length is cut off.
pub fn parse_ipv4(p: &[u8]) -> Option<Ipv4<'_>> {
    if p.len() < 20 || p[0] >> 4 != 4 {
        return None;
    }
    let ihl = (p[0] & 0xF) as usize * 4;
    let total = be16(p, 2) as usize;
    if ihl < 20 || total < ihl || total > p.len() {
        return None;
    }
    if checksum(&p[..ihl]) != 0 {
        return None;
    }
    let frag = be16(p, 6);
    if frag & 0x1FFF != 0 || frag & 0x2000 != 0 {
        return None; // fragment: not reassembled
    }
    let mut src = [0u8; 4];
    let mut dst = [0u8; 4];
    src.copy_from_slice(&p[12..16]);
    dst.copy_from_slice(&p[16..20]);
    Some(Ipv4 { proto: p[9], src, dst, payload: &p[ihl..total] })
}

// -------------------------------------------------------------------- icmp

pub fn build_icmp_echo(ty: u8, id: u16, seq: u16, data: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(8 + data.len());
    m.push(ty);
    m.push(0);
    m.extend_from_slice(&[0, 0]);
    m.extend_from_slice(&id.to_be_bytes());
    m.extend_from_slice(&seq.to_be_bytes());
    m.extend_from_slice(data);
    let c = checksum(&m);
    m[2..4].copy_from_slice(&c.to_be_bytes());
    m
}

/// (type, code, id, seq, data) of an ICMP message with a good checksum.
pub fn parse_icmp(m: &[u8]) -> Option<(u8, u8, u16, u16, &[u8])> {
    if m.len() < 8 || checksum(m) != 0 {
        return None;
    }
    Some((m[0], m[1], be16(m, 4), be16(m, 6), &m[8..]))
}

// --------------------------------------------------------------------- udp

fn udp_checksum(src: Ip, dst: Ip, seg: &[u8]) -> u16 {
    let c = pseudo_checksum(src, dst, PROTO_UDP, seg);
    if c == 0 { 0xFFFF } else { c } // 0 means "no checksum" on the wire
}

pub fn build_udp(src: impl Into<Ip>, dst: impl Into<Ip>, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let len = 8 + data.len();
    let mut s = Vec::with_capacity(len);
    s.extend_from_slice(&sport.to_be_bytes());
    s.extend_from_slice(&dport.to_be_bytes());
    s.extend_from_slice(&(len as u16).to_be_bytes());
    s.extend_from_slice(&[0, 0]);
    s.extend_from_slice(data);
    let c = udp_checksum(src.into(), dst.into(), &s);
    s[6..8].copy_from_slice(&c.to_be_bytes());
    s
}

/// (source port, destination port, data) of a UDP datagram.  A zero checksum
/// field is accepted over IPv4 (the sender skipped it); any other must verify.
pub fn parse_udp(src: impl Into<Ip>, dst: impl Into<Ip>, s: &[u8]) -> Option<(u16, u16, &[u8])> {
    let (src, dst) = (src.into(), dst.into());
    if s.len() < 8 {
        return None;
    }
    let len = be16(s, 4) as usize;
    if len < 8 || len > s.len() {
        return None;
    }
    let s = &s[..len];
    if (be16(s, 6) != 0 || src.is_v6()) && pseudo_checksum(src, dst, PROTO_UDP, s) != 0 {
        return None;
    }
    Some((be16(s, 0), be16(s, 2), &s[8..]))
}

// -------------------------------------------------------------------- stack

/// What a received frame meant for the layer above.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    EchoReply { from: Ip4, id: u16, seq: u16, data: Vec<u8> },
    /// A TCP segment (header and data) for the layer above; `to` is the address it was sent to.
    Tcp { from: Ip4, to: Ip4, data: Vec<u8> },
    Udp { from: Ip4, sport: u16, dport: u16, data: Vec<u8> },
    Error(Icmp),
}

/// Why `send_*` produced no data frame.
#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// The next hop's MAC is unknown: transmit this ARP request, then retry
    /// once the reply came in.
    NeedArp(Vec<u8>),
    TooBig,
    /// No router and not on the link.
    NoRoute,
}

#[derive(Default)]
pub struct Output {
    pub frames: Vec<Vec<u8>>,
    pub event: Option<Event>,
}

pub struct Stack {
    pub mac: Mac,
    pub ip: Ip4,
    pub mask: Ip4,
    pub gateway: Ip4,
    /// A DHCP client is running: UDP datagrams for port 68 are accepted whatever
    /// their destination address (an OFFER is addressed to the offered `yiaddr`).
    pub dhcp_open: bool,
    arp: Vec<(Ip4, Mac)>,
    ip_id: u16,
}

impl Stack {
    pub fn new(mac: Mac, ip: Ip4, mask: Ip4, gateway: Ip4) -> Stack {
        Stack { mac, ip, mask, gateway, dhcp_open: false, arp: Vec::new(), ip_id: 1 }
    }

    pub fn arp_lookup(&self, ip: Ip4) -> Option<Mac> {
        self.arp.iter().find(|(a, _)| *a == ip).map(|(_, m)| *m)
    }

    pub fn neighbours(&self) -> impl Iterator<Item = (Ip4, &Mac)> + '_ {
        self.arp.iter().map(|(a, m)| (*a, m))
    }

    fn arp_learn(&mut self, ip: Ip4, mac: Mac) {
        if ip == [0; 4] || mac == BROADCAST_MAC {
            return;
        }
        if let Some(e) = self.arp.iter_mut().find(|(a, _)| *a == ip) {
            e.1 = mac;
            return;
        }
        if self.arp.len() >= ARP_CACHE_MAX {
            self.arp.remove(0); // oldest out
        }
        self.arp.push((ip, mac));
    }

    fn on_link(&self, ip: Ip4) -> bool {
        (0..4).all(|i| ip[i] & self.mask[i] == self.ip[i] & self.mask[i])
    }

    pub fn next_hop(&self, dst: Ip4) -> Ip4 {
        if self.on_link(dst) { dst } else { self.gateway }
    }

    pub fn arp_request(&self, target: Ip4) -> Vec<u8> {
        let a = Arp { op: ARP_REQUEST, smac: self.mac, sip: self.ip, tmac: [0; 6], tip: target };
        build_eth(BROADCAST_MAC, self.mac, ETHERTYPE_ARP, &build_arp(&a))
    }

    /// Frame an IPv4 packet of protocol `proto` to `dst` (next hop resolved
    /// through the ARP cache, NeedArp otherwise).
    pub fn send_ip(&mut self, proto: u8, dst: Ip4, payload: &[u8]) -> Result<Vec<u8>, SendError> {
        if payload.len() > MAX_IP_PAYLOAD {
            return Err(SendError::TooBig);
        }
        let hop = self.next_hop(dst);
        let Some(mac) = self.arp_lookup(hop) else {
            return Err(SendError::NeedArp(self.arp_request(hop)));
        };
        self.ip_id = self.ip_id.wrapping_add(1);
        let pkt = build_ipv4(proto, self.ip, dst, self.ip_id, payload);
        Ok(build_eth(mac, self.mac, ETHERTYPE_IPV4, &pkt))
    }

    /// An ICMP echo request to `dst`.
    pub fn send_echo(&mut self, dst: Ip4, id: u16, seq: u16, data: &[u8]) -> Result<Vec<u8>, SendError> {
        let m = build_icmp_echo(ICMP_ECHO_REQUEST, id, seq, data);
        self.send_ip(PROTO_ICMP, dst, &m)
    }

    /// A UDP datagram to `dst:dport` from `sport`.
    pub fn send_udp(&mut self, dst: Ip4, sport: u16, dport: u16, data: &[u8]) -> Result<Vec<u8>, SendError> {
        let s = build_udp(self.ip, dst, sport, dport, data);
        self.send_ip(PROTO_UDP, dst, &s)
    }

    /// Feed one received frame in.
    pub fn input(&mut self, frame: &[u8]) -> Output {
        let mut out = Output::default();
        let Some((dst, src, ty, payload)) = parse_eth(frame) else { return out };
        if dst != self.mac && dst != BROADCAST_MAC {
            return out; // not for us (a promiscuous NIC, or multicast)
        }
        match ty {
            ETHERTYPE_ARP => {
                let Some(a) = parse_arp(payload) else { return out };
                // Learn from every well-formed ARP that names us, and from
                // replies; a request for somebody else is not ours to cache.
                if a.tip == self.ip || a.op == ARP_REPLY {
                    self.arp_learn(a.sip, a.smac);
                }
                if a.op == ARP_REQUEST && a.tip == self.ip {
                    let r = Arp { op: ARP_REPLY, smac: self.mac, sip: self.ip, tmac: a.smac, tip: a.sip };
                    out.frames.push(build_eth(a.smac, self.mac, ETHERTYPE_ARP, &build_arp(&r)));
                }
            }
            ETHERTYPE_IPV4 => {
                let Some(ip) = parse_ipv4(payload) else { return out };
                let broadcast = ip.dst == [255; 4];
                let dhcp_reply = self.dhcp_open && ip.proto == PROTO_UDP && ip.payload.len() >= 4 && be16(ip.payload, 2) == 68;
                if ip.dst != self.ip && !broadcast && !dhcp_reply {
                    return out;
                }
                if self.on_link(ip.src) {
                    self.arp_learn(ip.src, src); // saves an ARP round trip for the reply
                }
                match ip.proto {
                    PROTO_ICMP => {
                        let Some((ty, code, id, seq, data)) = parse_icmp(ip.payload) else { return out };
                        if ty == ICMP_ECHO_REQUEST && !broadcast {
                            let m = build_icmp_echo(ICMP_ECHO_REPLY, id, seq, data);
                            let pkt = build_ipv4(PROTO_ICMP, self.ip, ip.src, self.next_id(), &m);
                            out.frames.push(build_eth(src, self.mac, ETHERTYPE_IPV4, &pkt));
                        } else if ty == ICMP_ECHO_REPLY {
                            out.event = Some(Event::EchoReply { from: ip.src, id, seq, data: data.to_vec() });
                        } else if ty == ICMP_UNREACH {
                            out.event = self.unreachable(code, seq, data).map(Event::Error);
                        }
                    }
                    PROTO_UDP => {
                        if let Some((sport, dport, data)) = parse_udp(ip.src, ip.dst, ip.payload) {
                            out.event = Some(Event::Udp { from: ip.src, sport, dport, data: data.to_vec() });
                        }
                    }
                    PROTO_TCP => {
                        out.event = Some(Event::Tcp { from: ip.src, to: ip.dst, data: ip.payload.to_vec() });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        out
    }

    /// A "destination unreachable" quoting `p`, the start of a packet we sent;
    /// `mtu` is what code 4 (fragmentation needed) carries.
    fn unreachable(&self, code: u8, mtu: u16, p: &[u8]) -> Option<Icmp> {
        let hlen = (*p.first()? & 0xF) as usize * 4;
        if hlen < 20 || p.len() < hlen + 8 || p[12..16] != self.ip {
            return None;
        }
        let t = &p[hlen..];
        Some(Icmp {
            dst: Ip::V4([p[16], p[17], p[18], p[19]]),
            proto: p[9],
            sport: be16(t, 0),
            dport: be16(t, 2),
            seq: u32::from_be_bytes([t[4], t[5], t[6], t[7]]),
            // A router that does not say (0): the smallest anybody uses.
            mtu: if code == 4 { Some(if mtu == 0 { 576 } else { (mtu as usize).clamp(576, 1500) }) } else { None },
            refused: code == 2 || code == 3,
        })
    }

    fn next_id(&mut self) -> u16 {
        self.ip_id = self.ip_id.wrapping_add(1);
        self.ip_id
    }
}
