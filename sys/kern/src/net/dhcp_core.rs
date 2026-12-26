// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// A DHCP client (RFC 2131, the useful subset) as a pure state machine, host
// tested by tests/net_host.rs (`make nettest`).  It never touches hardware or
// a clock: the caller passes the time in milliseconds and the UDP payloads it
// received on port 68, and gets back Ethernet frames to transmit plus an
// optional event.
//
//   Init -> Selecting (DISCOVER out, wait for an OFFER)
//        -> Requesting (REQUEST out, wait for an ACK)
//        -> Bound (lease in force; renew at T1, rebind at T2, lost at expiry)
//
// Every frame is a broadcast: DISCOVER and REQUEST from 0.0.0.0 while there
// is no lease, renewals from the leased address (a broadcast REQUEST carrying
// `ciaddr` is valid and spares us ARP).  Retransmission backs off 4, 8, 16,
// 32 s (capped), then starts over from DISCOVER.
//
// Not here: DHCPNAK-driven address probing (ARP), INFORM, options beyond
// mask / router / DNS / lease time / T1 / T2 / server id, BOOTP relay fields.

extern crate alloc;

use super::net_core::{build_eth, build_ipv4, build_udp, Ip4, Mac, BROADCAST_MAC, ETHERTYPE_IPV4, PROTO_UDP};
use alloc::vec::Vec;

pub const DHCP_CLIENT_PORT: u16 = 68;
pub const DHCP_SERVER_PORT: u16 = 67;

const OP_REQUEST: u8 = 1;
const OP_REPLY: u8 = 2;
const MAGIC: [u8; 4] = [99, 130, 83, 99];
const BOOTP_LEN: usize = 236;

const MSG_DISCOVER: u8 = 1;
const MSG_OFFER: u8 = 2;
const MSG_REQUEST: u8 = 3;
const MSG_ACK: u8 = 5;
const MSG_NAK: u8 = 6;

const OPT_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_HOSTNAME: u8 = 12;
const OPT_REQ_IP: u8 = 50;
const OPT_LEASE: u8 = 51;
const OPT_MSG_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_PARAM_LIST: u8 = 55;
const OPT_MAX_SIZE: u8 = 57;
const OPT_T1: u8 = 58;
const OPT_T2: u8 = 59;
const OPT_CLIENT_ID: u8 = 61;
const OPT_END: u8 = 255;

const RETRY_FIRST_MS: u64 = 4_000;
const RETRY_MAX_MS: u64 = 32_000;
const UNSENT_MS: u64 = 500;
/// A lease of "infinity" (0xffffffff) or anything that would overflow is capped to a day.
const LEASE_CAP_S: u32 = 86_400;

/// What the server granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    pub ip: Ip4,
    pub mask: Ip4,
    /// All zeros when the server named no router.
    pub gateway: Ip4,
    /// All zeros when the server named no DNS server.
    pub dns: Ip4,
    pub server: Ip4,
    pub lease_s: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A lease was acquired (or renewed with other parameters): configure the interface.
    Bound(Lease),
    /// The lease ran out or was refused (NAK): deconfigure, a new DISCOVER follows.
    Lost,
}

#[derive(Default)]
pub struct Output {
    pub frames: Vec<Vec<u8>>,
    pub event: Option<Event>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Init,
    Selecting,
    Requesting,
    Bound,
}

pub struct Dhcp {
    mac: Mac,
    state: State,
    xid: u32,
    /// The offer being requested, or the lease in force.
    lease: Option<Lease>,
    /// Absolute times (ms) of the renewal, rebinding and expiry of the lease in force.
    t1: u64,
    t2: u64,
    expiry: u64,
    renewing: bool,
    /// Our name, for the server's list of clients; may be empty.
    pub host: Vec<u8>,
    /// DISCOVERs sent since the last answer.
    tries: u32,
    next_tx: u64,
    backoff: u64,
    ip_id: u16,
}

// ------------------------------------------------------------------ messages

fn push_opt(v: &mut Vec<u8>, code: u8, data: &[u8]) {
    v.push(code);
    v.push(data.len() as u8);
    v.extend_from_slice(data);
}

/// One BOOTP / DHCP message as an Ethernet frame (broadcast, 0.0.0.0 or
/// `src` -> 255.255.255.255, port 68 -> 67).
#[allow(clippy::too_many_arguments)]
fn build_msg(mac: Mac, xid: u32, ty: u8, broadcast: bool, host: &[u8], ciaddr: Ip4, requested: Option<Ip4>, server: Option<Ip4>, src: Ip4, ip_id: u16) -> Vec<u8> {
    let mut m = alloc::vec![0u8; BOOTP_LEN];
    m[0] = OP_REQUEST;
    m[1] = 1; // htype: Ethernet
    m[2] = 6; // hlen
    m[4..8].copy_from_slice(&xid.to_be_bytes());
    if broadcast {
        m[10] = 0x80; // flags: answer by broadcast
    }
    m[12..16].copy_from_slice(&ciaddr);
    m[28..34].copy_from_slice(&mac);
    m.extend_from_slice(&MAGIC);
    push_opt(&mut m, OPT_MSG_TYPE, &[ty]);
    let mut cid = alloc::vec![1u8];
    cid.extend_from_slice(&mac);
    push_opt(&mut m, OPT_CLIENT_ID, &cid);
    if let Some(ip) = requested {
        push_opt(&mut m, OPT_REQ_IP, &ip);
    }
    if let Some(s) = server {
        push_opt(&mut m, OPT_SERVER_ID, &s);
    }
    push_opt(&mut m, OPT_MAX_SIZE, &1500u16.to_be_bytes());
    if !host.is_empty() {
        push_opt(&mut m, OPT_HOSTNAME, &host[..host.len().min(63)]);
    }
    push_opt(&mut m, OPT_PARAM_LIST, &[OPT_MASK, OPT_ROUTER, OPT_DNS, OPT_LEASE, OPT_T1, OPT_T2]);
    m.push(OPT_END);
    while m.len() < 300 {
        m.push(0); // some old servers want a full-size BOOTP packet
    }
    let dst = [255; 4];
    let udp = build_udp(src, dst, DHCP_CLIENT_PORT, DHCP_SERVER_PORT, &m);
    let ip = build_ipv4(PROTO_UDP, src, dst, ip_id, &udp);
    build_eth(BROADCAST_MAC, mac, ETHERTYPE_IPV4, &ip)
}

struct Reply {
    ty: u8,
    yiaddr: Ip4,
    server: Option<Ip4>,
    mask: Option<Ip4>,
    router: Option<Ip4>,
    dns: Option<Ip4>,
    lease_s: Option<u32>,
    t1: Option<u32>,
    t2: Option<u32>,
}

fn ip4(b: &[u8]) -> Option<Ip4> {
    if b.len() >= 4 { Some([b[0], b[1], b[2], b[3]]) } else { None }
}

fn u32be(b: &[u8]) -> Option<u32> {
    ip4(b).map(u32::from_be_bytes)
}

/// Decode a server's reply; `None` unless it is well formed, is a reply to
/// transaction `xid` and carries our hardware address.
fn parse_reply(mac: Mac, xid: u32, p: &[u8]) -> Option<Reply> {
    if p.len() < BOOTP_LEN + 4 || p[0] != OP_REPLY || p[1] != 1 || p[2] != 6 {
        return None;
    }
    if u32::from_be_bytes([p[4], p[5], p[6], p[7]]) != xid || p[28..34] != mac || p[BOOTP_LEN..BOOTP_LEN + 4] != MAGIC {
        return None;
    }
    let mut r = Reply { ty: 0, yiaddr: [p[16], p[17], p[18], p[19]], server: None, mask: None, router: None, dns: None, lease_s: None, t1: None, t2: None };
    let mut i = BOOTP_LEN + 4;
    while i < p.len() {
        let code = p[i];
        if code == OPT_END {
            break;
        }
        if code == 0 {
            i += 1; // pad
            continue;
        }
        let len = *p.get(i + 1)? as usize;
        let d = p.get(i + 2..i + 2 + len)?;
        match code {
            OPT_MSG_TYPE if len == 1 => r.ty = d[0],
            OPT_SERVER_ID => r.server = ip4(d),
            OPT_MASK => r.mask = ip4(d),
            OPT_ROUTER => r.router = ip4(d), // the first one is the preferred one
            OPT_DNS => r.dns = ip4(d),
            OPT_LEASE => r.lease_s = u32be(d),
            OPT_T1 => r.t1 = u32be(d),
            OPT_T2 => r.t2 = u32be(d),
            _ => {}
        }
        i += 2 + len;
    }
    if r.ty == 0 { None } else { Some(r) }
}

/// The default mask for an address when the server sent none (classful).
fn classful_mask(ip: Ip4) -> Ip4 {
    match ip[0] {
        0..=127 => [255, 0, 0, 0],
        128..=191 => [255, 255, 0, 0],
        _ => [255, 255, 255, 0],
    }
}

// -------------------------------------------------------------------- client

impl Dhcp {
    /// `seed` makes the transaction ids differ between boots (the clock will do).
    pub fn new(mac: Mac, seed: u32) -> Dhcp {
        let h = u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]);
        Dhcp {
            mac,
            state: State::Init,
            xid: h ^ seed.wrapping_mul(0x9e37_79b9),
            lease: None,
            t1: 0,
            t2: 0,
            expiry: 0,
            renewing: false,
            host: Vec::new(),
            tries: 0,
            next_tx: 0,
            backoff: RETRY_FIRST_MS,
            ip_id: 0x4400,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn lease(&self) -> Option<Lease> {
        if self.state == State::Bound { self.lease } else { None }
    }

    /// DISCOVERs that left without an answer so far.
    pub fn tries(&self) -> u32 {
        self.tries
    }

    /// Ask for the answer by broadcast?  We take either; servers mostly see
    /// clients that do not ask, and a few only serve one kind: by turns.
    fn broadcast(&self) -> bool {
        self.tries % 2 == 0
    }

    fn id(&mut self) -> u16 {
        self.ip_id = self.ip_id.wrapping_add(1);
        self.ip_id
    }

    fn discover(&mut self, now: u64) -> Vec<u8> {
        // The same id when asking again: the answer to the first may be slow.
        if self.state != State::Selecting {
            self.xid = self.xid.wrapping_add(1);
            self.tries = 0;
        }
        self.state = State::Selecting;
        self.renewing = false;
        self.tries += 1;
        self.arm(now);
        let id = self.id();
        build_msg(self.mac, self.xid, MSG_DISCOVER, self.broadcast(), &self.host, [0; 4], None, None, [0; 4], id)
    }

    fn request(&mut self, now: u64) -> Option<Vec<u8>> {
        let l = self.lease?;
        self.arm(now);
        let id = self.id();
        Some(if self.renewing {
            // RENEWING / REBINDING: ciaddr set, no server id, no requested ip.
            build_msg(self.mac, self.xid, MSG_REQUEST, false, &self.host, l.ip, None, None, l.ip, id)
        } else {
            build_msg(self.mac, self.xid, MSG_REQUEST, self.broadcast(), &self.host, [0; 4], Some(l.ip), Some(l.server), [0; 4], id)
        })
    }

    fn arm(&mut self, now: u64) {
        self.next_tx = now + self.backoff;
        self.backoff = (self.backoff * 2).min(RETRY_MAX_MS);
    }

    /// The last message could not leave (no link yet): say it again soon,
    /// instead of as late as if the server had not answered.
    pub fn unsent(&mut self, now: u64) {
        self.tries = self.tries.saturating_sub(1);
        self.next_tx = now + UNSENT_MS;
        self.backoff = RETRY_FIRST_MS;
    }

    /// Begin (or restart) acquiring a lease: returns the DISCOVER.
    pub fn start(&mut self, now: u64) -> Output {
        self.lease = None;
        self.backoff = RETRY_FIRST_MS;
        Output { frames: alloc::vec![self.discover(now)], event: None }
    }

    /// Timers: retransmissions, renewal and expiry.  Cheap, call it often.
    pub fn poll(&mut self, now: u64) -> Output {
        let mut out = Output::default();
        match self.state {
            State::Init => {}
            State::Selecting => {
                if now >= self.next_tx {
                    out.frames.push(self.discover(now)); // new xid each time: a late OFFER of the old one is ignored
                }
            }
            State::Requesting => {
                if now >= self.next_tx {
                    if self.backoff >= RETRY_MAX_MS {
                        // The server stopped answering: start over.
                        self.lease = None;
                        self.backoff = RETRY_FIRST_MS;
                        out.frames.push(self.discover(now));
                    } else if let Some(f) = self.request(now) {
                        out.frames.push(f);
                    }
                }
            }
            State::Bound => {
                if now >= self.expiry {
                    self.lease = None;
                    self.backoff = RETRY_FIRST_MS;
                    out.frames.push(self.discover(now));
                    out.event = Some(Event::Lost);
                } else if now >= self.t1 {
                    if !self.renewing {
                        self.renewing = true;
                        self.xid = self.xid.wrapping_add(1);
                        self.backoff = RETRY_FIRST_MS;
                        self.next_tx = 0;
                    }
                    if now >= self.next_tx {
                        // Retry once a minute-ish at most, but at least before T2 / expiry.
                        if let Some(f) = self.request(now) {
                            out.frames.push(f);
                        }
                        self.next_tx = now + (self.expiry - now).min(self.t2.saturating_sub(now).max(RETRY_FIRST_MS)).min(60_000).max(RETRY_FIRST_MS);
                    }
                }
            }
        }
        out
    }

    /// A UDP payload that arrived for port 68.
    pub fn input(&mut self, now: u64, data: &[u8]) -> Output {
        let mut out = Output::default();
        let Some(r) = parse_reply(self.mac, self.xid, data) else { return out };
        match (self.state, r.ty) {
            (State::Selecting, MSG_OFFER) => {
                let Some(server) = r.server else { return out };
                if r.yiaddr == [0; 4] {
                    return out;
                }
                self.lease = Some(Lease {
                    ip: r.yiaddr,
                    mask: r.mask.unwrap_or_else(|| classful_mask(r.yiaddr)),
                    gateway: r.router.unwrap_or([0; 4]),
                    dns: r.dns.unwrap_or([0; 4]),
                    server,
                    lease_s: r.lease_s.unwrap_or(3600).min(LEASE_CAP_S),
                });
                self.state = State::Requesting;
                self.backoff = RETRY_FIRST_MS;
                if let Some(f) = self.request(now) {
                    out.frames.push(f);
                }
            }
            (State::Requesting, MSG_ACK) | (State::Bound, MSG_ACK) if self.state == State::Requesting || self.renewing => {
                if self.state == State::Requesting && r.yiaddr != self.lease.map_or([0; 4], |l| l.ip) {
                    return out;
                }
                let old = self.lease;
                let lease_s = r.lease_s.unwrap_or(old.map_or(3600, |l| l.lease_s)).min(LEASE_CAP_S).max(1);
                let l = Lease {
                    ip: if r.yiaddr != [0; 4] { r.yiaddr } else { old.map_or([0; 4], |l| l.ip) },
                    mask: r.mask.or(old.map(|l| l.mask)).unwrap_or_else(|| classful_mask(r.yiaddr)),
                    gateway: r.router.or(old.map(|l| l.gateway)).unwrap_or([0; 4]),
                    dns: r.dns.or(old.map(|l| l.dns)).unwrap_or([0; 4]),
                    server: r.server.or(old.map(|l| l.server)).unwrap_or([0; 4]),
                    lease_s,
                };
                let ms = lease_s as u64 * 1000;
                self.t1 = now + r.t1.map_or(ms / 2, |t| (t as u64 * 1000).min(ms));
                self.t2 = now + r.t2.map_or(ms * 7 / 8, |t| (t as u64 * 1000).min(ms));
                self.expiry = now + ms;
                if self.t1 >= self.expiry {
                    self.t1 = now + ms / 2;
                }
                self.lease = Some(l);
                self.state = State::Bound;
                self.renewing = false;
                self.backoff = RETRY_FIRST_MS;
                out.event = Some(Event::Bound(l));
            }
            (State::Requesting, MSG_NAK) | (State::Bound, MSG_NAK) => {
                let was_bound = self.state == State::Bound;
                self.lease = None;
                self.backoff = RETRY_FIRST_MS;
                out.frames.push(self.discover(now));
                if was_bound {
                    out.event = Some(Event::Lost);
                }
            }
            _ => {}
        }
        out
    }
}
