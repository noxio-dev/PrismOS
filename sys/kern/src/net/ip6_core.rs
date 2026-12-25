// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// IPv6 as a pure state machine over byte frames, the counterpart of the IPv4
// half of net_core.rs and host-tested by the same tests/net_host.rs: no
// clock, no NIC, `now` is in milliseconds.
//
// What it does (RFC 8200, 4861, 4862, 8106, 3810): the link-local address
// and one address per advertised /64 prefix (EUI-64 interface identifier),
// duplicate address detection, router solicitation and advertisements
// (default router, on-link prefixes, MTU, hop limit, DNS servers), neighbour
// resolution with a light reachability check, MLDv2 reports so that snooping
// switches forward our solicited-node groups, ICMPv6 echo and errors.
//
// Not here: fragments (an "atomic" one is accepted), DHCPv6, redirects,
// temporary (privacy) addresses, more than one default router at a time.

extern crate alloc;

use super::net_core::{be16, build_eth, parse_eth, pseudo_checksum, Icmp, Ip, Mac, SendError};
use alloc::vec::Vec;

pub type Ip6 = [u8; 16];

pub const ETHERTYPE_IPV6: u16 = 0x86DD;
pub const PROTO_ICMP6: u8 = 58;
pub const ICMP6_ECHO_REQUEST: u8 = 128;
pub const ICMP6_ECHO_REPLY: u8 = 129;
pub const ICMP6_RS: u8 = 133;
pub const ICMP6_RA: u8 = 134;
pub const ICMP6_NS: u8 = 135;
pub const ICMP6_NA: u8 = 136;
const ICMP6_UNREACH: u8 = 1;
const ICMP6_TOO_BIG: u8 = 2;
const ICMP6_MLD2_REPORT: u8 = 143;
const NEXT_HOPOPTS: u8 = 0;
const NEXT_ROUTING: u8 = 43;
const NEXT_FRAGMENT: u8 = 44;
const NEXT_DSTOPTS: u8 = 60;

pub const HDR6: usize = 40;
pub const MIN_MTU: usize = 1280;
pub const UNSPEC: Ip6 = [0; 16];
pub const LOOPBACK6: Ip6 = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
pub const ALL_NODES: Ip6 = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
pub const ALL_ROUTERS: Ip6 = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
const MLD2_ROUTERS: Ip6 = [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x16];

const FOREVER: u64 = u64::MAX;
const DAD_MS: u64 = 1_000;
const RS_MAX: u32 = 4;
const RS_FIRST_MS: u64 = 1_000;
const REACHABLE_MS: u64 = 30_000;
const PROBE_MS: u64 = 1_000;
const PROBE_MAX: u32 = 3;
const NEIGH_MAX: usize = 64;
const ADDR_MAX: usize = 8;
const PREFIX_MAX: usize = 8;
const DNS_MAX: usize = 3;

// ------------------------------------------------------------------ addresses

pub fn is_multicast(a: &Ip6) -> bool {
    a[0] == 0xff
}

pub fn is_link_local(a: &Ip6) -> bool {
    a[0] == 0xfe && a[1] & 0xC0 == 0x80
}

/// ff02::1:ffXX:XXXX, the group a neighbour solicitation for `a` goes to.
pub fn solicited_node(a: &Ip6) -> Ip6 {
    [0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, a[13], a[14], a[15]]
}

/// The Ethernet address of a multicast group: 33:33 and the low 32 bits.
pub fn multicast_mac(a: &Ip6) -> Mac {
    [0x33, 0x33, a[12], a[13], a[14], a[15]]
}

/// `prefix`/64 completed with the EUI-64 identifier of `mac`.
pub fn eui64(prefix: &Ip6, mac: &Mac) -> Ip6 {
    let mut a = *prefix;
    a[8..16].copy_from_slice(&[mac[0] ^ 2, mac[1], mac[2], 0xff, 0xfe, mac[3], mac[4], mac[5]]);
    a
}

fn in_prefix(a: &Ip6, p: &Ip6, plen: u8) -> bool {
    let full = (plen / 8) as usize;
    let rest = plen % 8;
    a[..full] == p[..full] && (rest == 0 || (a[full] ^ p[full]) >> (8 - rest) == 0)
}

fn common_bits(a: &Ip6, b: &Ip6) -> u32 {
    (u128::from_be_bytes(*a) ^ u128::from_be_bytes(*b)).leading_zeros()
}

fn addr_at(b: &[u8], o: usize) -> Ip6 {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[o..o + 16]);
    a
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

// -------------------------------------------------------------------- packets

pub struct Ipv6<'a> {
    pub proto: u8,
    pub hops: u8,
    pub src: Ip6,
    pub dst: Ip6,
    pub payload: &'a [u8],
}

pub fn build_ipv6(next: u8, hops: u8, src: &Ip6, dst: &Ip6, payload: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(HDR6 + payload.len());
    p.extend_from_slice(&[0x60, 0, 0, 0]);
    p.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    p.push(next);
    p.push(hops);
    p.extend_from_slice(src);
    p.extend_from_slice(dst);
    p.extend_from_slice(payload);
    p
}

/// A valid IPv6 packet with its extension headers skipped; None for anything
/// malformed, a real fragment, or a routing header with hops left.
pub fn parse_ipv6(p: &[u8]) -> Option<Ipv6<'_>> {
    if p.len() < HDR6 || p[0] >> 4 != 6 {
        return None;
    }
    let len = be16(p, 4) as usize;
    if HDR6 + len > p.len() {
        return None;
    }
    let mut rest = &p[HDR6..HDR6 + len];
    let mut next = p[6];
    loop {
        match next {
            NEXT_HOPOPTS | NEXT_DSTOPTS | NEXT_ROUTING => {
                if rest.len() < 8 {
                    return None;
                }
                let l = (rest[1] as usize + 1) * 8;
                if l > rest.len() || (next == NEXT_ROUTING && rest[3] != 0) {
                    return None;
                }
                next = rest[0];
                rest = &rest[l..];
            }
            NEXT_FRAGMENT => {
                if rest.len() < 8 || be16(rest, 2) & 0xFFF9 != 0 {
                    return None; // offset or "more": not reassembled
                }
                next = rest[0];
                rest = &rest[8..];
            }
            _ => break,
        }
    }
    Some(Ipv6 { proto: next, hops: p[7], src: addr_at(p, 8), dst: addr_at(p, 24), payload: rest })
}

/// An ICMPv6 message: `body` is everything after the checksum.
pub fn build_icmp6(ty: u8, src: &Ip6, dst: &Ip6, body: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(4 + body.len());
    m.extend_from_slice(&[ty, 0, 0, 0]);
    m.extend_from_slice(body);
    let c = pseudo_checksum(Ip::V6(*src), Ip::V6(*dst), PROTO_ICMP6, &m);
    m[2..4].copy_from_slice(&c.to_be_bytes());
    m
}

pub fn build_echo6(ty: u8, src: &Ip6, dst: &Ip6, id: u16, seq: u16, data: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + data.len());
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(&seq.to_be_bytes());
    b.extend_from_slice(data);
    build_icmp6(ty, src, dst, &b)
}

/// The options of a neighbour discovery message as (type, whole option);
/// None when one is malformed (the message must then be ignored).
fn nd_options(mut b: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut v = Vec::new();
    while !b.is_empty() {
        if b.len() < 8 || b[1] == 0 || b[1] as usize * 8 > b.len() {
            return None;
        }
        let (o, r) = b.split_at(b[1] as usize * 8);
        v.push((o[0], o));
        b = r;
    }
    Some(v)
}

fn lladdr(opts: &[(u8, &[u8])], ty: u8) -> Option<Mac> {
    let o = opts.iter().find(|(t, _)| *t == ty)?.1;
    let mut m = [0u8; 6];
    m.copy_from_slice(&o[2..8]);
    Some(m)
}

// ---------------------------------------------------------------------- stack

#[derive(Clone, Debug)]
pub struct IfAddr {
    pub ip: Ip6,
    pub plen: u8,
    /// Duplicate address detection is still running: not usable yet.
    pub tentative: bool,
    probed_at: Option<u64>,
    preferred_until: u64,
    valid_until: u64,
}

impl IfAddr {
    pub fn deprecated(&self, now: u64) -> bool {
        now >= self.preferred_until
    }
}

pub struct Neigh {
    pub ip: Ip6,
    pub mac: Mac,
    confirmed: u64,
    probes: u32,
    probed_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event6 {
    /// A TCP segment, UDP datagram or ICMPv6 echo reply for the layer above.
    Data { proto: u8, from: Ip6, to: Ip6, data: Vec<u8> },
    Error(Icmp),
}

#[derive(Default)]
pub struct Output6 {
    pub frames: Vec<Vec<u8>>,
    pub event: Option<Event6>,
}

pub struct Stack6 {
    mac: Mac,
    pub addrs: Vec<IfAddr>,
    /// On-link prefixes: (prefix, length, valid until).
    prefixes: Vec<(Ip6, u8, u64)>,
    router: Option<(Ip6, u64)>,
    pub neigh: Vec<Neigh>,
    dns: Vec<(Ip6, u64)>,
    pub mtu: usize,
    hops: u8,
    rs_sent: u32,
    rs_next: u64,
    ra_seen: bool,
}

impl Stack6 {
    pub fn new(mac: Mac, now: u64) -> Stack6 {
        let mut ll = UNSPEC;
        ll[0] = 0xfe;
        ll[1] = 0x80;
        let mut s = Stack6 {
            mac,
            addrs: Vec::new(),
            prefixes: Vec::new(),
            router: None,
            neigh: Vec::new(),
            dns: Vec::new(),
            mtu: 1500,
            hops: 64,
            rs_sent: 0,
            rs_next: now,
            ra_seen: false,
        };
        s.add_addr(eui64(&ll, &mac), 64, FOREVER, FOREVER);
        s
    }

    fn add_addr(&mut self, ip: Ip6, plen: u8, preferred_until: u64, valid_until: u64) {
        if self.addrs.len() < ADDR_MAX {
            self.addrs.push(IfAddr { ip, plen, tentative: true, probed_at: None, preferred_until, valid_until });
        }
    }

    /// Is `ip` one of our (verified) addresses?
    pub fn has(&self, ip: &Ip6) -> bool {
        self.addrs.iter().any(|a| a.ip == *ip && !a.tentative)
    }

    pub fn router(&self) -> Option<Ip6> {
        self.router.map(|r| r.0)
    }

    pub fn dns(&self) -> impl Iterator<Item = Ip6> + '_ {
        self.dns.iter().map(|d| d.0)
    }

    pub fn prefixes(&self) -> impl Iterator<Item = (Ip6, u8)> + '_ {
        self.prefixes.iter().map(|p| (p.0, p.1))
    }

    /// Autoconfiguration may still produce an address: worth waiting for.
    pub fn configuring(&self) -> bool {
        self.addrs.iter().any(|a| a.tentative) || (!self.ra_seen && self.rs_sent < RS_MAX)
    }

    /// The source address for `dst`: the same scope, then not deprecated, then
    /// the longest common prefix (the rules of RFC 6724 that matter here).
    pub fn src_for(&self, dst: &Ip6, now: u64) -> Option<Ip6> {
        let ll = is_link_local(dst) || (is_multicast(dst) && dst[1] & 0xF <= 2);
        self.addrs
            .iter()
            .filter(|a| !a.tentative && is_link_local(&a.ip) == ll)
            .max_by_key(|a| (!a.deprecated(now), common_bits(&a.ip, dst)))
            .map(|a| a.ip)
    }

    pub fn next_hop(&self, dst: &Ip6) -> Option<Ip6> {
        if is_multicast(dst) || is_link_local(dst) || self.prefixes.iter().any(|(p, l, _)| in_prefix(dst, p, *l)) {
            return Some(*dst);
        }
        self.router()
    }

    fn neigh_mac(&self, ip: &Ip6) -> Option<Mac> {
        self.neigh.iter().find(|n| n.ip == *ip).map(|n| n.mac)
    }

    /// Can a packet to `dst` leave without a neighbour lookup?
    pub fn resolved(&self, dst: &Ip6) -> bool {
        is_multicast(dst) || self.next_hop(dst).map_or(false, |h| self.neigh_mac(&h).is_some())
    }

    fn learn(&mut self, now: u64, ip: Ip6, mac: Mac) {
        if ip == UNSPEC || is_multicast(&ip) || mac[0] & 1 != 0 {
            return;
        }
        if let Some(n) = self.neigh.iter_mut().find(|n| n.ip == ip) {
            n.mac = mac;
            n.confirmed = now;
            n.probes = 0;
            return;
        }
        if self.neigh.len() >= NEIGH_MAX {
            // The least recently confirmed one goes, never the router.
            let r = self.router();
            let old = (0..self.neigh.len()).filter(|&i| Some(self.neigh[i].ip) != r).min_by_key(|&i| self.neigh[i].confirmed);
            if let Some(i) = old {
                self.neigh.remove(i);
            }
        }
        self.neigh.push(Neigh { ip, mac, confirmed: now, probes: 0, probed_at: 0 });
    }

    fn frame(&self, mac: Mac, next: u8, hops: u8, src: &Ip6, dst: &Ip6, payload: &[u8]) -> Vec<u8> {
        build_eth(mac, self.mac, ETHERTYPE_IPV6, &build_ipv6(next, hops, src, dst, payload))
    }

    /// A neighbour solicitation for `target`: multicast, or straight to a MAC
    /// we want confirmed.
    fn solicit(&self, src: &Ip6, target: &Ip6, to: Option<Mac>) -> Vec<u8> {
        let dst = if to.is_some() { *target } else { solicited_node(target) };
        let mut b = Vec::with_capacity(28);
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(target);
        if *src != UNSPEC {
            b.extend_from_slice(&[1, 1]); // our link-layer address
            b.extend_from_slice(&self.mac);
        }
        let m = build_icmp6(ICMP6_NS, src, &dst, &b);
        self.frame(to.unwrap_or(multicast_mac(&dst)), PROTO_ICMP6, 255, src, &dst, &m)
    }

    /// The solicitation that resolves the next hop of `dst`, if it has one.
    pub fn probe(&self, dst: &Ip6, now: u64) -> Option<Vec<u8>> {
        let hop = self.next_hop(dst)?;
        let src = self.src_for(&hop, now)?;
        Some(self.solicit(&src, &hop, None))
    }

    /// Frame a packet to `dst`.  Besides the packet the result may hold a
    /// solicitation re-checking a neighbour that has been silent for a while.
    pub fn send_ip(&mut self, now: u64, proto: u8, src: &Ip6, dst: &Ip6, payload: &[u8]) -> Result<Vec<Vec<u8>>, SendError> {
        if payload.len() + HDR6 > self.mtu {
            return Err(SendError::TooBig);
        }
        if is_multicast(dst) {
            return Ok(alloc::vec![self.frame(multicast_mac(dst), proto, self.hops, src, dst, payload)]);
        }
        let hop = self.next_hop(dst).ok_or(SendError::NoRoute)?;
        let Some(i) = self.neigh.iter().position(|n| n.ip == hop) else {
            return Err(self.probe(dst, now).map_or(SendError::NoRoute, SendError::NeedArp));
        };
        let mac = self.neigh[i].mac;
        let mut out = alloc::vec![self.frame(mac, proto, self.hops, src, dst, payload)];
        let n = &mut self.neigh[i];
        if now.saturating_sub(n.confirmed) >= REACHABLE_MS && now.saturating_sub(n.probed_at) >= PROBE_MS {
            if n.probes >= PROBE_MAX {
                self.neigh.remove(i); // gone: the next packet starts over with a multicast lookup
            } else {
                n.probes += 1;
                n.probed_at = now;
                if let Some(s) = self.src_for(&hop, now) {
                    out.push(self.solicit(&s, &hop, Some(mac)));
                }
            }
        }
        Ok(out)
    }

    /// An MLDv2 report joining the solicited-node group of `ip` (hop-by-hop
    /// header with the router alert option, as snooping switches expect).
    fn mld_join(&self, ip: &Ip6) -> Vec<u8> {
        let mut b = Vec::with_capacity(24);
        b.extend_from_slice(&[0, 0, 0, 1]); // one record
        b.extend_from_slice(&[4, 0, 0, 0]); // CHANGE_TO_EXCLUDE, no sources
        b.extend_from_slice(&solicited_node(ip));
        // From the unspecified address: ours is still tentative (RFC 3590).
        let m = build_icmp6(ICMP6_MLD2_REPORT, &UNSPEC, &MLD2_ROUTERS, &b);
        let mut p = Vec::with_capacity(8 + m.len());
        p.extend_from_slice(&[PROTO_ICMP6, 0, 5, 2, 0, 0, 1, 0]);
        p.extend_from_slice(&m);
        self.frame(multicast_mac(&MLD2_ROUTERS), NEXT_HOPOPTS, 1, &UNSPEC, &MLD2_ROUTERS, &p)
    }

    /// Timers: address detection, router solicitations, lifetimes.
    pub fn poll(&mut self, now: u64) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        self.addrs.retain(|a| now < a.valid_until);
        self.prefixes.retain(|p| now < p.2);
        self.dns.retain(|d| now < d.1);
        if self.router.map_or(false, |r| now >= r.1) {
            self.router = None;
        }
        for i in 0..self.addrs.len() {
            let ip = self.addrs[i].ip;
            match self.addrs[i].probed_at {
                None => {
                    self.addrs[i].probed_at = Some(now);
                    out.push(self.mld_join(&ip));
                    out.push(self.solicit(&UNSPEC, &ip, None));
                }
                Some(t) if self.addrs[i].tentative && now.saturating_sub(t) >= DAD_MS => self.addrs[i].tentative = false,
                _ => {}
            }
        }
        if !self.ra_seen && self.rs_sent < RS_MAX && now >= self.rs_next {
            // Before the link-local address is verified the source is `::`.
            let src = self.src_for(&ALL_ROUTERS, now).unwrap_or(UNSPEC);
            let mut b = alloc::vec![0u8; 4];
            if src != UNSPEC {
                b.extend_from_slice(&[1, 1]);
                b.extend_from_slice(&self.mac);
            }
            let m = build_icmp6(ICMP6_RS, &src, &ALL_ROUTERS, &b);
            out.push(self.frame(multicast_mac(&ALL_ROUTERS), PROTO_ICMP6, 255, &src, &ALL_ROUTERS, &m));
            self.rs_next = now + (RS_FIRST_MS << self.rs_sent);
            self.rs_sent += 1;
        }
        out
    }

    /// Feed one received Ethernet frame in (anything but IPv6 is ignored).
    pub fn input(&mut self, now: u64, frame: &[u8]) -> Output6 {
        let mut out = Output6::default();
        let Some((dmac, smac, ty, payload)) = parse_eth(frame) else { return out };
        if ty != ETHERTYPE_IPV6 || smac == self.mac || (dmac != self.mac && dmac[..2] != [0x33, 0x33]) {
            return out;
        }
        let Some(ip) = parse_ipv6(payload) else { return out };
        if is_multicast(&ip.src) {
            return out;
        }
        if is_multicast(&ip.dst) {
            if ip.dst != ALL_NODES && !self.addrs.iter().any(|a| solicited_node(&a.ip) == ip.dst) {
                return out;
            }
        } else if !self.has(&ip.dst) {
            return out;
        }
        if ip.proto == PROTO_ICMP6 {
            self.icmp6(now, smac, &ip, &mut out);
        } else if !is_multicast(&ip.dst) {
            out.event = Some(Event6::Data { proto: ip.proto, from: ip.src, to: ip.dst, data: ip.payload.to_vec() });
        }
        out
    }

    fn icmp6(&mut self, now: u64, smac: Mac, ip: &Ipv6, out: &mut Output6) {
        let m = ip.payload;
        if m.len() < 8 || pseudo_checksum(Ip::V6(ip.src), Ip::V6(ip.dst), PROTO_ICMP6, m) != 0 {
            return;
        }
        match m[0] {
            ICMP6_ECHO_REQUEST => {
                let src = if is_multicast(&ip.dst) { self.src_for(&ip.src, now) } else { Some(ip.dst) };
                if let (Some(src), true) = (src, ip.src != UNSPEC) {
                    let r = build_icmp6(ICMP6_ECHO_REPLY, &src, &ip.src, &m[4..]);
                    out.frames.push(self.frame(smac, PROTO_ICMP6, self.hops, &src, &ip.src, &r));
                }
            }
            ICMP6_ECHO_REPLY => {
                out.event = Some(Event6::Data { proto: PROTO_ICMP6, from: ip.src, to: ip.dst, data: m.to_vec() });
            }
            ICMP6_UNREACH | ICMP6_TOO_BIG => {
                // The packet that caused it follows: ours, or it is ignored.
                let p = &m[8..];
                if p.len() < HDR6 + 8 || !self.has(&addr_at(p, 8)) {
                    return;
                }
                let t = &p[HDR6..];
                out.event = Some(Event6::Error(Icmp {
                    dst: Ip::V6(addr_at(p, 24)),
                    proto: p[6],
                    sport: be16(t, 0),
                    dport: be16(t, 2),
                    seq: be32(t, 4),
                    mtu: if m[0] == ICMP6_TOO_BIG { Some((be32(m, 4) as usize).clamp(MIN_MTU, 1500)) } else { None },
                    refused: m[0] == ICMP6_UNREACH && m[1] == 4,
                }));
            }
            // Neighbour discovery never crosses a router: the hop limit proves it.
            _ if ip.hops != 255 || m[1] != 0 => {}
            ICMP6_NS if m.len() >= 24 => {
                let target = addr_at(m, 8);
                let Some(opts) = nd_options(&m[24..]) else { return };
                if ip.src == UNSPEC {
                    // Somebody else is testing the address we are testing too.
                    if self.duplicate(&target) {
                        return;
                    }
                }
                if !self.has(&target) {
                    return;
                }
                if let (Some(l), true) = (lladdr(&opts, 1), ip.src != UNSPEC) {
                    self.learn(now, ip.src, l);
                }
                let (dst, dmac, flags) = if ip.src == UNSPEC { (ALL_NODES, multicast_mac(&ALL_NODES), 0x20) } else { (ip.src, smac, 0x60) };
                let mut b = alloc::vec![flags, 0, 0, 0];
                b.extend_from_slice(&target);
                b.extend_from_slice(&[2, 1]);
                b.extend_from_slice(&self.mac);
                let r = build_icmp6(ICMP6_NA, &target, &dst, &b);
                out.frames.push(self.frame(dmac, PROTO_ICMP6, 255, &target, &dst, &r));
            }
            ICMP6_NA if m.len() >= 24 => {
                let target = addr_at(m, 8);
                let Some(opts) = nd_options(&m[24..]) else { return };
                if self.duplicate(&target) || self.has(&target) {
                    return;
                }
                let solicited = m[4] & 0x40 != 0;
                // An unsolicited one only updates what we already track.
                if solicited || self.neigh_mac(&target).is_some() {
                    let mac = lladdr(&opts, 2).or(if solicited { Some(smac) } else { None });
                    if let Some(l) = mac {
                        self.learn(now, target, l);
                    }
                }
            }
            ICMP6_RA if m.len() >= 16 && is_link_local(&ip.src) => self.advertisement(now, smac, ip.src, m),
            _ => {}
        }
    }

    /// Drop a tentative address somebody else turned out to use.
    fn duplicate(&mut self, target: &Ip6) -> bool {
        let n = self.addrs.len();
        self.addrs.retain(|a| !(a.tentative && a.ip == *target));
        self.addrs.len() != n
    }

    fn advertisement(&mut self, now: u64, smac: Mac, from: Ip6, m: &[u8]) {
        let Some(opts) = nd_options(&m[16..]) else { return };
        let until = |secs: u32| if secs == u32::MAX { FOREVER } else { now + secs as u64 * 1000 };
        self.ra_seen = true;
        if m[4] != 0 {
            self.hops = m[4];
        }
        let life = be16(m, 6);
        if life != 0 {
            // Another router takes over only when there is none.
            if self.router.map_or(true, |r| r.0 == from) {
                self.router = Some((from, now + life as u64 * 1000));
            }
            self.learn(now, from, lladdr(&opts, 1).unwrap_or(smac));
        } else if self.router() == Some(from) {
            self.router = None;
        }
        for (ty, o) in opts {
            match ty {
                3 if o.len() == 32 => {
                    let (plen, flags, valid, pref) = (o[2], o[3], be32(o, 4), be32(o, 8));
                    let prefix = addr_at(o, 16);
                    if plen > 128 || is_link_local(&prefix) || is_multicast(&prefix) || pref > valid {
                        continue;
                    }
                    if flags & 0x80 != 0 {
                        self.prefixes.retain(|p| (p.0, p.1) != (prefix, plen));
                        if valid != 0 && self.prefixes.len() < PREFIX_MAX {
                            self.prefixes.push((prefix, plen, until(valid)));
                        }
                    }
                    if flags & 0x40 != 0 && plen == 64 {
                        self.autoconf(now, eui64(&prefix, &self.mac), until(pref), until(valid), valid != 0);
                    }
                }
                5 if o.len() == 8 => {
                    let mtu = be32(o, 4) as usize;
                    if (MIN_MTU..=1500).contains(&mtu) {
                        self.mtu = mtu;
                    }
                }
                25 if o.len() >= 24 => {
                    let t = until(be32(o, 4));
                    for a in o[8..].chunks_exact(16) {
                        let ip = addr_at(a, 0);
                        self.dns.retain(|d| d.0 != ip);
                        if t > now && self.dns.len() < DNS_MAX {
                            self.dns.push((ip, t));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn autoconf(&mut self, now: u64, ip: Ip6, pref: u64, valid: u64, alive: bool) {
        const TWO_HOURS: u64 = 7_200_000;
        match self.addrs.iter_mut().find(|a| a.ip == ip) {
            Some(a) => {
                a.preferred_until = pref;
                // A forged advertisement must not be able to kill the address
                // at once (RFC 4862, 5.5.3 e).
                let left = a.valid_until.saturating_sub(now);
                if valid.saturating_sub(now) > TWO_HOURS || valid > a.valid_until {
                    a.valid_until = valid;
                } else if left > TWO_HOURS {
                    a.valid_until = now + TWO_HOURS;
                }
            }
            None if alive => self.add_addr(ip, 64, pref, valid),
            None => {}
        }
    }
}
