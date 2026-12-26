// SPDX-License-Identifier: GPL-3.0-or-later
//
// Host-side tests of the network protocol core (sys/kern/src/net/net_core.rs):
// checksums, Ethernet / ARP / IPv4 / ICMP / UDP encode and decode, and the
// Stack state machine (ARP answers, echo replies, next-hop choice).  The
// module is compiled unchanged.
//
//   rustc --edition 2021 --test tests/net_host.rs -o /tmp/net_host \
//     && /tmp/net_host --test-threads=1

#![allow(dead_code, unused_imports)]

extern crate alloc;

#[path = "../sys/kern/src/net/net_core.rs"]
mod net_core;
#[path = "../sys/kern/src/net/ip6_core.rs"]
mod ip6_core;
#[path = "../sys/kern/src/net/tcp_core.rs"]
mod tcp_core;
#[path = "../sys/kern/src/net/dhcp_core.rs"]
mod dhcp_core;

use net_core::*;
use tcp_core::{Read, Seg, State, Tcp};

const ME_MAC: Mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const ME_IP: Ip4 = [10, 0, 2, 15];
const GW_MAC: Mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
const GW_IP: Ip4 = [10, 0, 2, 2];

fn stack() -> Stack {
    Stack::new(ME_MAC, ME_IP, [255, 255, 255, 0], GW_IP)
}

/// A stack that already knows the gateway's MAC.
fn stack_with_gw() -> Stack {
    let mut s = stack();
    let a = Arp { op: ARP_REPLY, smac: GW_MAC, sip: GW_IP, tmac: ME_MAC, tip: ME_IP };
    s.input(&build_eth(ME_MAC, GW_MAC, ETHERTYPE_ARP, &build_arp(&a)));
    s
}

#[test]
fn checksum_matches_rfc1071_example() {
    // RFC 1071 section 3: 00 01 f2 03 f4 f5 f6 f7 sums to ddf2 (complement 220d)
    let d = [0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7];
    assert_eq!(checksum(&d), 0x220d);
}

#[test]
fn checksum_handles_odd_length_and_verifies_to_zero() {
    let d = [1u8, 2, 3];
    let c = checksum(&d);
    let mut with = d.to_vec();
    with.push(0); // pad to even so the sum can be appended
    with.extend_from_slice(&c.to_be_bytes());
    assert_eq!(checksum(&with), 0);
}

#[test]
fn ethernet_pads_short_frames_and_round_trips() {
    let f = build_eth(BROADCAST_MAC, ME_MAC, 0x1234, b"hi");
    assert_eq!(f.len(), ETH_MIN);
    let (d, s, t, p) = parse_eth(&f).unwrap();
    assert_eq!((d, s, t), (BROADCAST_MAC, ME_MAC, 0x1234));
    assert_eq!(&p[..2], b"hi");
    assert!(parse_eth(&f[..13]).is_none());
}

#[test]
fn arp_round_trips() {
    let a = Arp { op: ARP_REQUEST, smac: ME_MAC, sip: ME_IP, tmac: [0; 6], tip: GW_IP };
    assert_eq!(parse_arp(&build_arp(&a)), Some(a));
    let mut bad = build_arp(&a);
    bad[4] = 8; // hardware address length
    assert!(parse_arp(&bad).is_none());
}

#[test]
fn ipv4_round_trips_and_rejects_corruption() {
    let p = build_ipv4(PROTO_UDP, ME_IP, GW_IP, 7, b"payload");
    let ip = parse_ipv4(&p).unwrap();
    assert_eq!((ip.proto, ip.src, ip.dst, ip.payload), (PROTO_UDP, ME_IP, GW_IP, &b"payload"[..]));
    // trailing Ethernet padding is cut by the total length
    let mut padded = p.clone();
    padded.extend_from_slice(&[0; 20]);
    assert_eq!(parse_ipv4(&padded).unwrap().payload, b"payload");
    // flipped header bit: checksum fails
    let mut bad = p.clone();
    bad[8] ^= 1;
    assert!(parse_ipv4(&bad).is_none());
    // truncated
    assert!(parse_ipv4(&p[..p.len() - 1]).is_none());
    // fragment (MF set) is dropped
    let mut frag = p.clone();
    frag[6] = 0x20;
    frag[10] = 0;
    frag[11] = 0;
    let c = checksum(&frag[..20]);
    frag[10..12].copy_from_slice(&c.to_be_bytes());
    assert!(parse_ipv4(&frag).is_none());
}

#[test]
fn icmp_round_trips() {
    let m = build_icmp_echo(ICMP_ECHO_REQUEST, 0xBEEF, 3, b"abcd");
    let (t, c, id, seq, data) = parse_icmp(&m).unwrap();
    assert_eq!((t, c, id, seq, data), (ICMP_ECHO_REQUEST, 0, 0xBEEF, 3, &b"abcd"[..]));
    let mut bad = m.clone();
    bad[8] ^= 0xFF;
    assert!(parse_icmp(&bad).is_none());
}

#[test]
fn udp_round_trips_and_checks_the_pseudo_header() {
    let s = build_udp(ME_IP, GW_IP, 4000, 53, b"query");
    assert_eq!(parse_udp(ME_IP, GW_IP, &s), Some((4000, 53, &b"query"[..])));
    // the same bytes under another source address must fail the checksum
    assert!(parse_udp([10, 0, 2, 99], GW_IP, &s).is_none());
    // a zero checksum means "none": accepted
    let mut nocsum = s.clone();
    nocsum[6] = 0;
    nocsum[7] = 0;
    assert!(parse_udp([1, 2, 3, 4], GW_IP, &nocsum).is_some());
    // odd payload length
    let odd = build_udp(ME_IP, GW_IP, 1, 2, b"abc");
    assert_eq!(parse_udp(ME_IP, GW_IP, &odd).unwrap().2, b"abc");
}

#[test]
fn answers_an_arp_request_for_its_address() {
    let mut s = stack();
    let a = Arp { op: ARP_REQUEST, smac: GW_MAC, sip: GW_IP, tmac: [0; 6], tip: ME_IP };
    let out = s.input(&build_eth(BROADCAST_MAC, GW_MAC, ETHERTYPE_ARP, &build_arp(&a)));
    assert_eq!(out.frames.len(), 1);
    let (d, src, ty, p) = parse_eth(&out.frames[0]).unwrap();
    assert_eq!((d, src, ty), (GW_MAC, ME_MAC, ETHERTYPE_ARP));
    let r = parse_arp(p).unwrap();
    assert_eq!((r.op, r.smac, r.sip, r.tmac, r.tip), (ARP_REPLY, ME_MAC, ME_IP, GW_MAC, GW_IP));
    assert_eq!(s.arp_lookup(GW_IP), Some(GW_MAC), "the asker is cached");
}

#[test]
fn ignores_an_arp_request_for_someone_else() {
    let mut s = stack();
    let a = Arp { op: ARP_REQUEST, smac: GW_MAC, sip: GW_IP, tmac: [0; 6], tip: [10, 0, 2, 77] };
    let out = s.input(&build_eth(BROADCAST_MAC, GW_MAC, ETHERTYPE_ARP, &build_arp(&a)));
    assert!(out.frames.is_empty());
    assert_eq!(s.arp_lookup(GW_IP), None);
}

#[test]
fn sending_without_a_mac_asks_arp_first() {
    let mut s = stack();
    // off-link destination: the *gateway* is asked, not the destination
    match s.send_echo([8, 8, 8, 8], 1, 1, b"x") {
        Err(SendError::NeedArp(f)) => {
            let (d, _, ty, p) = parse_eth(&f).unwrap();
            assert_eq!((d, ty), (BROADCAST_MAC, ETHERTYPE_ARP));
            let a = parse_arp(p).unwrap();
            assert_eq!((a.op, a.tip), (ARP_REQUEST, GW_IP));
        }
        other => panic!("expected NeedArp, got {:?}", other.map(|f| f.len())),
    }
    // on-link destination: asked directly
    match s.send_echo([10, 0, 2, 3], 1, 1, b"x") {
        Err(SendError::NeedArp(f)) => {
            let a = parse_arp(parse_eth(&f).unwrap().3).unwrap();
            assert_eq!(a.tip, [10, 0, 2, 3]);
        }
        _ => panic!("expected NeedArp"),
    }
}

#[test]
fn echo_request_goes_to_the_gateway_mac_once_known() {
    let mut s = stack_with_gw();
    let f = s.send_echo([8, 8, 8, 8], 0x42, 9, b"ping").unwrap();
    let (d, src, ty, p) = parse_eth(&f).unwrap();
    assert_eq!((d, src, ty), (GW_MAC, ME_MAC, ETHERTYPE_IPV4));
    let ip = parse_ipv4(p).unwrap();
    assert_eq!((ip.proto, ip.src, ip.dst), (PROTO_ICMP, ME_IP, [8, 8, 8, 8]));
    let (t, _, id, seq, data) = parse_icmp(ip.payload).unwrap();
    assert_eq!((t, id, seq, data), (ICMP_ECHO_REQUEST, 0x42, 9, &b"ping"[..]));
}

#[test]
fn answers_an_echo_request_and_reports_an_echo_reply() {
    let mut s = stack_with_gw();
    let req = build_icmp_echo(ICMP_ECHO_REQUEST, 5, 6, b"hello");
    let pkt = build_ipv4(PROTO_ICMP, GW_IP, ME_IP, 1, &req);
    let out = s.input(&build_eth(ME_MAC, GW_MAC, ETHERTYPE_IPV4, &pkt));
    assert_eq!(out.frames.len(), 1);
    let ip_payload = parse_eth(&out.frames[0]).unwrap().3;
    let ip = parse_ipv4(ip_payload).unwrap();
    assert_eq!((ip.src, ip.dst), (ME_IP, GW_IP));
    let (t, _, id, seq, data) = parse_icmp(ip.payload).unwrap();
    assert_eq!((t, id, seq, data), (ICMP_ECHO_REPLY, 5, 6, &b"hello"[..]));

    let rep = build_icmp_echo(ICMP_ECHO_REPLY, 5, 6, b"hello");
    let pkt = build_ipv4(PROTO_ICMP, GW_IP, ME_IP, 2, &rep);
    let out = s.input(&build_eth(ME_MAC, GW_MAC, ETHERTYPE_IPV4, &pkt));
    assert!(out.frames.is_empty());
    assert_eq!(out.event, Some(Event::EchoReply { from: GW_IP, id: 5, seq: 6, data: b"hello".to_vec() }));
}

#[test]
fn delivers_udp_and_drops_foreign_traffic() {
    let mut s = stack_with_gw();
    let u = build_udp(GW_IP, ME_IP, 53, 4000, b"answer");
    let pkt = build_ipv4(PROTO_UDP, GW_IP, ME_IP, 1, &u);
    let out = s.input(&build_eth(ME_MAC, GW_MAC, ETHERTYPE_IPV4, &pkt));
    assert_eq!(out.event, Some(Event::Udp { from: GW_IP, sport: 53, dport: 4000, data: b"answer".to_vec() }));

    // addressed to another host
    let pkt = build_ipv4(PROTO_UDP, GW_IP, [10, 0, 2, 99], 1, &build_udp(GW_IP, [10, 0, 2, 99], 1, 2, b"x"));
    assert!(s.input(&build_eth(ME_MAC, GW_MAC, ETHERTYPE_IPV4, &pkt)).event.is_none());
    // addressed (at L2) to another NIC
    let pkt = build_ipv4(PROTO_UDP, GW_IP, ME_IP, 1, &u);
    assert!(s.input(&build_eth([1, 2, 3, 4, 5, 6], GW_MAC, ETHERTYPE_IPV4, &pkt)).event.is_none());
    // garbage
    assert!(s.input(&[1, 2, 3]).event.is_none());
}

#[test]
fn oversized_payload_is_refused() {
    let mut s = stack_with_gw();
    let big = vec![0u8; MAX_IP_PAYLOAD];
    assert_eq!(s.send_udp(GW_IP, 1, 2, &big), Err(SendError::TooBig));
}

#[test]
fn arp_cache_is_bounded() {
    let mut s = stack();
    for i in 0..100u8 {
        let a = Arp { op: ARP_REPLY, smac: [2, 0, 0, 0, 0, i], sip: [10, 0, 2, i], tmac: ME_MAC, tip: ME_IP };
        s.input(&build_eth(ME_MAC, [2, 0, 0, 0, 0, i], ETHERTYPE_ARP, &build_arp(&a)));
    }
    assert_eq!(s.arp_lookup([10, 0, 2, 99]), Some([2, 0, 0, 0, 0, 99]));
    assert_eq!(s.arp_lookup([10, 0, 2, 0]), None, "oldest entries are evicted");
}

// ------------------------------------------------------------------- tcp

const A_IP: Ip4 = [10, 0, 0, 1];
const B_IP: Ip4 = [10, 0, 0, 2];

/// Two TCP tables joined by a wire that can lose segments.
struct Wire {
    a: Tcp,
    b: Tcp,
    now: u64,
    count: usize,
    drop_every: usize,
    blackhole: bool,
}

impl Wire {
    fn new() -> Wire {
        Wire { a: Tcp::new(), b: Tcp::new(), now: 1000, count: 0, drop_every: 0, blackhole: false }
    }

    fn lose(&mut self) -> bool {
        self.count += 1;
        self.blackhole || (self.drop_every > 0 && self.count % self.drop_every == 0)
    }

    /// Advance `ms` of virtual time in 10 ms steps, delivering everything.
    fn run(&mut self, ms: u64) {
        for _ in 0..(ms / 10).max(1) {
            self.now += 10;
            let mut to_b = self.a.poll(self.now);
            let mut to_a = self.b.poll(self.now);
            let mut guard = 0;
            while !(to_a.is_empty() && to_b.is_empty()) && guard < 200 {
                guard += 1;
                let mut from_b = Vec::new();
                for o in to_b.drain(..) {
                    if !self.lose() {
                        from_b.extend(self.b.input(self.now, o.src, o.dst, &o.bytes));
                    }
                }
                let mut from_a = Vec::new();
                for o in to_a.drain(..) {
                    if !self.lose() {
                        from_a.extend(self.a.input(self.now, o.src, o.dst, &o.bytes));
                    }
                }
                to_a = from_b;
                to_b = from_a;
            }
        }
    }
}

/// A connected pair: (client id on A, server's accepted id on B, listener id on B).
fn connected(w: &mut Wire) -> (usize, usize, usize) {
    let l = w.b.new_sock();
    w.b.bind(l, 80).unwrap();
    w.b.listen(l, 4).unwrap();
    let c = w.a.new_sock();
    let out = w.a.connect(c, w.now, A_IP, B_IP, 80).unwrap();
    assert_eq!(out.len(), 1, "one SYN");
    // deliver the SYN by hand, then let the wire run
    let mut replies = Vec::new();
    for o in out {
        replies.extend(w.b.input(w.now, o.src, o.dst, &o.bytes));
    }
    let mut acks = Vec::new();
    for o in replies {
        acks.extend(w.a.input(w.now, o.src, o.dst, &o.bytes));
    }
    for o in acks {
        w.b.input(w.now, o.src, o.dst, &o.bytes);
    }
    w.run(50);
    let s = w.b.accept(l).unwrap().expect("a connection to accept");
    (c, s, l)
}

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

/// Move `data` from one side to the other, reading as it arrives.
fn transfer(w: &mut Wire, from_a: bool, src: usize, dst: usize, data: &[u8]) -> Vec<u8> {
    let mut sent = 0;
    let mut got = Vec::new();
    for _ in 0..20000 {
        if sent < data.len() {
            let r = if from_a { w.a.write(src, &data[sent..]) } else { w.b.write(src, &data[sent..]) };
            sent += r.unwrap();
        }
        w.run(10);
        loop {
            let r = if from_a { w.b.read(dst, 8192) } else { w.a.read(dst, 8192) };
            match r {
                Read::Data(d) => got.extend(d),
                _ => break,
            }
        }
        if got.len() == data.len() {
            break;
        }
    }
    got
}

#[test]
fn tcp_segment_round_trips_and_checks_its_checksum() {
    let mut s = Seg { sport: 1234, dport: 80, seq: 7, ack: 9, flags: 0x12, wnd: 1000, mss: Some(1460), wscale: Some(7), data: b"abc".to_vec() };
    s.flags = 0x18;
    let b = s.encode(A_IP, B_IP);
    assert_eq!(Seg::decode(A_IP, B_IP, &b), Some(s));
    assert!(Seg::decode(A_IP, [9, 9, 9, 9], &b).is_none(), "pseudo-header covers the address");
    let mut bad = b.clone();
    bad[24] ^= 1;
    assert!(Seg::decode(A_IP, B_IP, &bad).is_none());
}

#[test]
fn tcp_handshake_and_a_small_exchange() {
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    assert_eq!(w.a.info(c).unwrap().state, State::Established);
    assert_eq!(w.b.info(s).unwrap().state, State::Established);
    assert_eq!(w.a.write(c, b"GET / HTTP/1.0\r\n\r\n"), Ok(18));
    w.run(50);
    assert_eq!(w.b.read(s, 100), Read::Data(b"GET / HTTP/1.0\r\n\r\n".to_vec()));
    assert_eq!(w.b.read(s, 100), Read::WouldBlock);
    w.b.write(s, b"HTTP/1.0 200 OK\r\n").unwrap();
    w.run(50);
    assert_eq!(w.a.read(c, 100), Read::Data(b"HTTP/1.0 200 OK\r\n".to_vec()));
}

#[test]
fn tcp_moves_a_lot_of_data_both_ways() {
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    let up = pattern(300_000, 1);
    let down = pattern(200_000, 2);
    assert_eq!(transfer(&mut w, true, c, s, &up), up);
    assert_eq!(transfer(&mut w, false, s, c, &down), down);
}

#[test]
fn tcp_survives_a_lossy_wire() {
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    w.drop_every = 7;
    let data = pattern(60_000, 5);
    assert_eq!(transfer(&mut w, true, c, s, &data), data);
}

#[test]
fn tcp_graceful_close_in_both_directions() {
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    w.a.write(c, b"bye").unwrap();
    w.a.shutdown_write(c);
    w.run(100);
    assert_eq!(w.b.read(s, 10), Read::Data(b"bye".to_vec()));
    assert_eq!(w.b.read(s, 10), Read::Eof, "FIN after the data");
    assert_eq!(w.b.info(s).unwrap().state, State::CloseWait);
    // B can still talk after A's half-close
    w.b.write(s, b"ok").unwrap();
    w.run(50);
    assert_eq!(w.a.read(c, 10), Read::Data(b"ok".to_vec()));
    // both sides let go: the slots are freed once TIME_WAIT is over
    w.b.close(s);
    w.a.close(c);
    w.run(3000);
    assert!(w.a.info(c).is_none() && w.b.info(s).is_none(), "orphans are reaped");
}

#[test]
fn tcp_connect_to_a_closed_port_is_refused() {
    let mut w = Wire::new();
    let c = w.a.new_sock();
    let out = w.a.connect(c, w.now, A_IP, B_IP, 9999).unwrap();
    let mut back = Vec::new();
    for o in out {
        back.extend(w.b.input(w.now, o.src, o.dst, &o.bytes));
    }
    assert_eq!(back.len(), 1, "a RST");
    for o in back {
        w.a.input(w.now, o.src, o.dst, &o.bytes);
    }
    let i = w.a.info(c).unwrap();
    assert_eq!((i.state, i.err), (State::Closed, Some(tcp_core::ECONNREFUSED)));
}

#[test]
fn tcp_connect_gives_up_when_nobody_answers() {
    let mut w = Wire::new();
    w.blackhole = true;
    let c = w.a.new_sock();
    let out = w.a.connect(c, w.now, A_IP, B_IP, 80).unwrap();
    assert_eq!(out.len(), 1);
    w.run(120_000);
    let i = w.a.info(c).unwrap();
    assert_eq!((i.state, i.err), (State::Closed, Some(tcp_core::ETIMEDOUT)));
}

#[test]
fn tcp_reset_reaches_the_peer() {
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    w.a.write(c, b"data").unwrap();
    w.run(50);
    // B vanishes and comes back without state: A's next segment draws a RST
    w.b = Tcp::new();
    w.a.write(c, b"more").unwrap();
    w.run(1000);
    let i = w.a.info(c).unwrap();
    assert_eq!(i.err, Some(tcp_core::ECONNRESET));
    assert_eq!(w.a.read(c, 10), Read::Err(tcp_core::ECONNRESET));
    let _ = s;
}

#[test]
fn tcp_receive_window_throttles_the_sender() {
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    let data = pattern(200_000, 9);
    // B never reads: A may queue at most SND_CAP, B holds at most RCV_CAP
    let mut queued = 0;
    for _ in 0..200 {
        queued += w.a.write(c, &data[queued.min(data.len())..]).unwrap();
        w.run(20);
    }
    assert!(queued <= tcp_core::SND_CAP + tcp_core::RCV_CAP + tcp_core::MSS);
    assert!(w.b.info(s).unwrap().unread <= tcp_core::RCV_CAP);
    // now B drains and the rest flows (the zero-window probe / window update restarts it)
    let mut got = Vec::new();
    for _ in 0..4000 {
        if queued < data.len() {
            queued += w.a.write(c, &data[queued..]).unwrap();
        }
        w.run(20);
        while let Read::Data(d) = w.b.read(s, 4096) {
            got.extend(d);
        }
        if got.len() == data.len() {
            break;
        }
    }
    assert_eq!(got, data);
}

#[test]
fn tcp_listener_backlog_is_bounded_and_close_resets_the_queue() {
    let mut w = Wire::new();
    let l = w.b.new_sock();
    w.b.bind(l, 80).unwrap();
    w.b.listen(l, 2).unwrap();
    let mut clients = Vec::new();
    for _ in 0..4 {
        let c = w.a.new_sock();
        let out = w.a.connect(c, w.now, A_IP, B_IP, 80).unwrap();
        for o in out {
            for r in w.b.input(w.now, o.src, o.dst, &o.bytes) {
                for ack in w.a.input(w.now, r.src, r.dst, &r.bytes) {
                    w.b.input(w.now, ack.src, ack.dst, &ack.bytes);
                }
            }
        }
        clients.push(c);
        w.run(20);
    }
    let mut n = 0;
    while w.b.accept(l).unwrap().is_some() {
        n += 1;
    }
    assert_eq!(n, 2, "backlog 2: the others were not queued");
    let other = w.b.new_sock();
    assert_eq!(w.b.bind(other, 80), Err(tcp_core::EADDRINUSE));
}

#[test]
fn tcp_reorders_and_recovers_fast() {
    // One segment in a flight is lost: the rest is kept, and the hole is
    // filled by a fast retransmit, well before the 1 s timeout.
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    let data = pattern(12_000, 3);
    w.a.write(c, &data).unwrap();
    let mut out = w.a.poll(w.now);
    assert!(out.len() >= 8);
    out.remove(1);
    out.swap(3, 5);
    let mut acks = Vec::new();
    for o in out {
        acks.extend(w.b.input(w.now, o.src, o.dst, &o.bytes));
    }
    let mut again = Vec::new();
    for o in acks {
        again.extend(w.a.input(w.now, o.src, o.dst, &o.bytes));
    }
    assert!(!again.is_empty(), "retransmitted without waiting");
    for o in again {
        w.b.input(w.now, o.src, o.dst, &o.bytes);
    }
    w.run(30);
    let mut got = Vec::new();
    while let Read::Data(d) = w.b.read(s, 4096) {
        got.extend(d);
    }
    assert_eq!(got, data);
}

#[test]
fn tcp_window_scaling_is_negotiated() {
    // With a reader that never reads, more than 64 KiB still arrive.
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    let data = pattern(150_000, 1);
    let mut sent = 0;
    for _ in 0..200 {
        sent += w.a.write(c, &data[sent..]).unwrap();
        w.run(20);
    }
    assert_eq!(w.b.info(s).unwrap().unread, data.len());
}

#[test]
fn tcp_zero_window_does_not_kill_the_connection() {
    let mut w = Wire::new();
    let (c, s, _l) = connected(&mut w);
    let data = pattern(tcp_core::RCV_CAP + 50_000, 5);
    let mut sent = 0;
    for _ in 0..100 {
        sent += w.a.write(c, &data[sent..]).unwrap();
        w.run(20);
    }
    w.run(300_000); // five minutes without reading
    assert_eq!(w.a.info(c).unwrap().err, None);
    let mut got = Vec::new();
    for _ in 0..2000 {
        w.run(20);
        while let Read::Data(d) = w.b.read(s, 8192) {
            got.extend(d);
        }
    }
    assert_eq!(got, data);
}

#[test]
fn tcp_path_mtu_and_unreachable() {
    let mut w = Wire::new();
    let (c, _s, _l) = connected(&mut w);
    w.a.write(c, &pattern(3000, 0)).unwrap();
    let o = w.a.poll(w.now);
    let seg = Seg::decode(o[0].src, o[0].dst, &o[0].bytes).unwrap();
    assert_eq!(seg.data.len(), 1460);
    let mut e = Icmp { dst: Ip::V4(B_IP), proto: PROTO_TCP, sport: seg.sport, dport: 80, seq: seg.seq, mtu: Some(1280), refused: false };
    e.seq = seg.seq.wrapping_sub(99);
    w.a.icmp(&e); // a guess: ignored
    assert!(w.a.poll(w.now).is_empty());
    e.seq = seg.seq;
    w.a.icmp(&e);
    let o = w.a.poll(w.now);
    assert_eq!(Seg::decode(o[0].src, o[0].dst, &o[0].bytes).unwrap().data.len(), 1240);
    // a connect whose destination is unreachable fails at once
    let c = w.a.new_sock();
    let o = w.a.connect(c, w.now, A_IP, B_IP, 81).unwrap();
    let seg = Seg::decode(o[0].src, o[0].dst, &o[0].bytes).unwrap();
    w.a.icmp(&Icmp { dst: Ip::V4(B_IP), proto: PROTO_TCP, sport: seg.sport, dport: 81, seq: seg.seq, mtu: None, refused: false });
    assert_eq!(w.a.info(c).unwrap().err, Some(tcp_core::EHOSTUNREACH));
}

#[test]
fn tcp_families_share_a_port_only_when_they_may() {
    use tcp_core::Family;
    let mut t = Tcp::new();
    let v4 = t.new_sock();
    let v6 = t.new_sock_in(Family::V6Only);
    let dual = t.new_sock_in(Family::Dual);
    t.bind(v4, 80).unwrap();
    t.bind(v6, 80).unwrap();
    assert_eq!(t.bind(dual, 80), Err(tcp_core::EADDRINUSE));
    let (x, y) = (t.new_sock(), t.new_sock());
    t.bind_addr(x, Some(Ip::V4([127, 0, 0, 1])), 90).unwrap();
    t.bind_addr(y, Some(Ip::V4(A_IP)), 90).unwrap();
    // the listener on 127.0.0.1 does not answer for another address
    t.listen(x, 1).unwrap();
    let syn = Seg { sport: 5, dport: 90, seq: 1, ack: 0, flags: tcp_core::SYN, wnd: 100, mss: None, wscale: None, data: vec![] };
    let r = t.input(0, B_IP, A_IP, &syn.encode(B_IP, A_IP));
    assert_eq!(Seg::decode(r[0].src, r[0].dst, &r[0].bytes).unwrap().flags & tcp_core::RST, tcp_core::RST);
}

#[test]
fn tcp_works_over_ipv6() {
    let (a, b) = ([1u8; 16], [2u8; 16]);
    let mut w = Wire::new();
    let l = w.b.new_sock_in(tcp_core::Family::Dual);
    w.b.bind(l, 443).unwrap();
    w.b.listen(l, 4).unwrap();
    let c = w.a.new_sock_in(tcp_core::Family::Dual);
    let syn = w.a.connect(c, w.now, a, b, 443).unwrap();
    assert_eq!(Seg::decode(a, b, &syn[0].bytes).unwrap().mss, Some(1440));
    for o in w.b.input(w.now, a, b, &syn[0].bytes) {
        for o in w.a.input(w.now, o.src, o.dst, &o.bytes) {
            w.b.input(w.now, o.src, o.dst, &o.bytes);
        }
    }
    let s = w.b.accept(l).unwrap().unwrap();
    w.drop_every = 7;
    let data = pattern(100_000, 2);
    assert_eq!(transfer(&mut w, false, s, c, &data), data);
}

#[test]
fn icmp_unreachable_is_reported() {
    let mut s = stack_with_gw();
    let sent = s.send_udp([8, 8, 8, 8], 1234, 53, b"question").unwrap();
    let quoted = &parse_eth(&sent).unwrap().3[..28];
    let mut m = vec![ICMP_UNREACH, 3, 0, 0, 0, 0, 0, 0];
    m.extend_from_slice(quoted);
    let c = checksum(&m);
    m[2..4].copy_from_slice(&c.to_be_bytes());
    let f = build_eth(ME_MAC, GW_MAC, ETHERTYPE_IPV4, &build_ipv4(PROTO_ICMP, GW_IP, ME_IP, 1, &m));
    let Some(Event::Error(e)) = s.input(&f).event else { panic!("no event") };
    assert_eq!((e.dst, e.proto, e.sport, e.dport, e.refused, e.mtu), (Ip::V4([8, 8, 8, 8]), PROTO_UDP, 1234, 53, true, None));
}

// --------------------------------------------------------------------- IPv6

mod ip6_tests {
    use super::ip6_core::*;
    use super::net_core::*;
    use super::{GW_MAC, ME_MAC};

    const LL: Ip6 = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0, 0xff, 0xfe, 0x12, 0x34, 0x56];
    const RT: Ip6 = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
    const PFX: Ip6 = [0x20, 1, 0x0d, 0xb8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    const FAR: Ip6 = [0x20, 1, 0x48, 0x60, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x88, 0x88];

    fn frame(hops: u8, src: Ip6, dst: Ip6, m: &[u8]) -> Vec<u8> {
        let mac = if is_multicast(&dst) { multicast_mac(&dst) } else { ME_MAC };
        build_eth(mac, GW_MAC, ETHERTYPE_IPV6, &build_ipv6(PROTO_ICMP6, hops, &src, &dst, m))
    }

    /// An advertisement: router lifetime, prefix lifetimes (s), a DNS server.
    fn ra(life: u16, valid: u32, pref: u32) -> Vec<u8> {
        let mut b = vec![64, 0];
        b.extend_from_slice(&life.to_be_bytes());
        b.extend_from_slice(&[0; 8]);
        b.extend_from_slice(&[1, 1]);
        b.extend_from_slice(&GW_MAC);
        b.extend_from_slice(&[3, 4, 64, 0xC0]);
        b.extend_from_slice(&valid.to_be_bytes());
        b.extend_from_slice(&pref.to_be_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&PFX);
        b.extend_from_slice(&[25, 3, 0, 0, 0, 0, 0x0e, 0x10]);
        b.extend_from_slice(&FAR);
        frame(255, RT, ALL_NODES, &build_icmp6(ICMP6_RA, &RT, &ALL_NODES, &b))
    }

    /// A configured stack, at time 5000.
    fn up() -> (Stack6, Ip6) {
        let mut s = Stack6::new(ME_MAC, 0);
        s.poll(0);
        s.poll(1000);
        s.input(1100, &ra(1800, 86400, 3600));
        s.poll(1100);
        s.poll(2100);
        (s, eui64(&PFX, &ME_MAC))
    }

    fn icmp_types(frames: &[Vec<u8>]) -> Vec<u8> {
        frames.iter().map(|f| parse_ipv6(parse_eth(f).unwrap().3).unwrap().payload[0]).collect()
    }

    #[test]
    fn autoconfigures_from_an_advertisement() {
        let mut s = Stack6::new(ME_MAC, 0);
        assert_eq!(s.addrs[0].ip, LL);
        assert_eq!(icmp_types(&s.poll(0)), [143, ICMP6_NS, ICMP6_RS]);
        assert!(!s.has(&LL) && s.configuring());
        s.poll(1000);
        assert!(s.has(&LL), "verified after a second of silence");
        let (s, me) = up();
        assert!(s.has(&me) && !s.configuring());
        assert_eq!(s.router(), Some(RT));
        assert_eq!(s.dns().collect::<Vec<_>>(), [FAR]);
        assert_eq!(s.src_for(&FAR, 5000), Some(me));
        assert_eq!(s.src_for(&RT, 5000), Some(LL));
        assert_eq!(s.next_hop(&FAR), Some(RT));
        assert_eq!(s.next_hop(&eui64(&PFX, &GW_MAC)), Some(eui64(&PFX, &GW_MAC)));
    }

    #[test]
    fn a_duplicate_address_is_dropped() {
        let mut s = Stack6::new(ME_MAC, 0);
        s.poll(0);
        let mut b = vec![0x20, 0, 0, 0];
        b.extend_from_slice(&LL);
        b.extend_from_slice(&[2, 1]);
        b.extend_from_slice(&GW_MAC);
        s.input(500, &frame(255, LL, ALL_NODES, &build_icmp6(ICMP6_NA, &LL, &ALL_NODES, &b)));
        s.poll(2000);
        assert!(!s.has(&LL));
    }

    #[test]
    fn an_advertisement_must_come_from_the_link() {
        let mut s = Stack6::new(ME_MAC, 0);
        s.poll(0);
        let mut f = ra(1800, 86400, 3600);
        f[14 + 7] = 254; // the hop limit is not covered by the checksum
        s.input(10, &f);
        assert_eq!(s.router(), None);
        let mut f = ra(1800, 86400, 3600);
        let n = f.len();
        f[n - 1] ^= 1;
        s.input(10, &f);
        assert_eq!(s.router(), None, "bad checksum");
    }

    #[test]
    fn lifetimes_expire_and_cannot_be_cut_short() {
        let (mut s, me) = up();
        s.input(5000, &ra(0, 0, 0)); // the router withdraws; the address keeps two hours
        s.poll(5000);
        assert_eq!(s.router(), None);
        assert!(s.has(&me));
        s.poll(5000 + 7_199_000);
        assert!(s.has(&me));
        s.poll(5000 + 7_200_000);
        assert!(!s.has(&me));
    }

    #[test]
    fn answers_solicitations_and_echo() {
        let (mut s, me) = up();
        let mut b = vec![0; 4];
        b.extend_from_slice(&me);
        b.extend_from_slice(&[1, 1]);
        b.extend_from_slice(&GW_MAC);
        let g = solicited_node(&me);
        let out = s.input(5000, &frame(255, RT, g, &build_icmp6(ICMP6_NS, &RT, &g, &b)));
        let ip = parse_ipv6(parse_eth(&out.frames[0]).unwrap().3).unwrap();
        assert_eq!((ip.payload[0], ip.payload[4], ip.dst, ip.hops), (ICMP6_NA, 0x60, RT, 255));
        assert_eq!(ip.payload[8..24], me);
        let out = s.input(5000, &frame(60, FAR, me, &build_echo6(ICMP6_ECHO_REQUEST, &FAR, &me, 7, 1, b"hi")));
        let ip = parse_ipv6(parse_eth(&out.frames[0]).unwrap().3).unwrap();
        assert_eq!((ip.payload[0], ip.src, ip.dst, &ip.payload[8..]), (ICMP6_ECHO_REPLY, me, FAR, &b"hi"[..]));
        assert_eq!(pseudo_checksum(Ip::V6(me), Ip::V6(FAR), PROTO_ICMP6, ip.payload), 0);
    }

    #[test]
    fn resolves_neighbours_and_forgets_silent_ones() {
        let (mut s, me) = up();
        let peer = eui64(&PFX, &GW_MAC);
        let Err(SendError::NeedArp(ns)) = s.send_ip(5000, PROTO_UDP, &me, &peer, b"x") else { panic!() };
        let ip = parse_ipv6(parse_eth(&ns).unwrap().3).unwrap();
        assert_eq!((ip.payload[0], ip.dst), (ICMP6_NS, solicited_node(&peer)));
        let mut b = vec![0x60, 0, 0, 0];
        b.extend_from_slice(&peer);
        b.extend_from_slice(&[2, 1]);
        b.extend_from_slice(&GW_MAC);
        s.input(5010, &frame(255, peer, me, &build_icmp6(ICMP6_NA, &peer, &me, &b)));
        assert_eq!(s.send_ip(5020, PROTO_UDP, &me, &peer, b"x").unwrap().len(), 1);
        // silent for 30 s: each packet carries a probe along, then it is dropped
        for i in 0..3 {
            assert_eq!(s.send_ip(40_000 + i * 1000, PROTO_UDP, &me, &peer, b"x").unwrap().len(), 2);
        }
        s.send_ip(43_000, PROTO_UDP, &me, &peer, b"x").unwrap();
        assert!(!s.resolved(&peer));
    }

    #[test]
    fn no_route_without_a_router_and_errors_are_quoted() {
        let mut s = Stack6::new(ME_MAC, 0);
        assert_eq!(s.send_ip(0, PROTO_UDP, &LL, &FAR, b"x"), Err(SendError::NoRoute));
        let (mut s, me) = up();
        let f = s.send_ip(5000, PROTO_TCP, &me, &FAR, &[0, 80, 1, 187, 1, 2, 3, 4, 0, 0]).unwrap();
        let mut b = 1300u32.to_be_bytes().to_vec();
        b.extend_from_slice(&parse_eth(&f[0]).unwrap().3[..50]);
        let out = s.input(5001, &frame(60, RT, me, &build_icmp6(2, &RT, &me, &b)));
        let Some(Event6::Error(e)) = out.event else { panic!() };
        assert_eq!((e.dst, e.sport, e.dport, e.seq, e.mtu), (Ip::V6(FAR), 80, 443, 0x01020304, Some(1300)));
    }

    #[test]
    fn malformed_packets_are_ignored() {
        let (mut s, me) = up();
        // every truncation and every corrupted byte of some valid frames
        let frames = [ra(1800, 86400, 3600), frame(255, RT, me, &build_echo6(ICMP6_ECHO_REQUEST, &RT, &me, 1, 1, &[7; 40]))];
        for f in &frames {
            for n in 0..f.len() {
                s.input(5000, &f[..n]);
                for v in [0u8, 1, 0x7f, 0xff] {
                    let mut g = f.clone();
                    g[n] = v;
                    s.input(5000, &g);
                }
            }
        }
        // chains of extension headers
        for next in [0u8, 43, 44, 60] {
            for l in 0..20 {
                let p = vec![next; l];
                parse_ipv6(&build_ipv6(next, 64, &RT, &me, &p));
            }
        }
    }
}

// --------------------------------------------------------------------- DHCP

mod dhcp_tests {
    use super::net_core::*;
    use super::dhcp_core::{self, Dhcp, Event, Lease, State};

    const MAC: Mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    const SRV_MAC: Mac = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
    const SRV: Ip4 = [10, 0, 2, 2];
    const YOURS: Ip4 = [10, 0, 2, 77];

    /// The DHCP payload (UDP data) of a frame the client sent, with the IP
    /// source / destination and UDP ports checked on the way.
    fn sent(frame: &[u8]) -> (Ip4, Vec<u8>) {
        let (dst, src, ty, p) = parse_eth(frame).unwrap();
        assert_eq!(dst, BROADCAST_MAC);
        assert_eq!(src, MAC);
        assert_eq!(ty, ETHERTYPE_IPV4);
        let ip = parse_ipv4(p).unwrap();
        assert_eq!(ip.dst, [255; 4]);
        let (sp, dp, data) = parse_udp(ip.src, ip.dst, ip.payload).unwrap();
        assert_eq!((sp, dp), (68, 67));
        (ip.src, data.to_vec())
    }

    fn msg_type(d: &[u8]) -> u8 {
        let mut i = 240;
        while d[i] != 255 {
            if d[i] == 0 { i += 1; continue; }
            if d[i] == 53 { return d[i + 2]; }
            i += 2 + d[i + 1] as usize;
        }
        0
    }

    fn opt<'a>(d: &'a [u8], code: u8) -> Option<&'a [u8]> {
        let mut i = 240;
        while d[i] != 255 {
            if d[i] == 0 { i += 1; continue; }
            if d[i] == code { return Some(&d[i + 2..i + 2 + d[i + 1] as usize]); }
            i += 2 + d[i + 1] as usize;
        }
        None
    }

    /// A server reply to the client message `req`.
    fn reply(req: &[u8], ty: u8, extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut m = vec![0u8; 236];
        m[0] = 2;
        m[1] = 1;
        m[2] = 6;
        m[4..8].copy_from_slice(&req[4..8]);
        if ty != 6 { m[16..20].copy_from_slice(&YOURS); }
        m[28..34].copy_from_slice(&MAC);
        m.extend_from_slice(&[99, 130, 83, 99]);
        let mut o = vec![(53u8, vec![ty]), (54, SRV.to_vec())];
        o.extend_from_slice(extra);
        for (c, d) in o {
            m.push(c);
            m.push(d.len() as u8);
            m.extend_from_slice(&d);
        }
        m.push(255);
        m
    }

    fn std_opts(lease: u32) -> Vec<(u8, Vec<u8>)> {
        vec![(1, vec![255, 255, 255, 0]), (3, SRV.to_vec()), (6, vec![10, 0, 2, 3]), (51, lease.to_be_bytes().to_vec())]
    }

    /// No link when the card appears: asked again twice a second, and the wait
    /// for the server starts over once a message has left.
    #[test]
    fn a_message_that_could_not_leave_is_repeated_soon() {
        let mut c = Dhcp::new(MAC, 1);
        c.start(0);
        c.unsent(0);
        for t in 1..=10u64 {
            assert!(c.poll(t * 500 - 1).frames.is_empty());
            assert_eq!(c.poll(t * 500).frames.len(), 1);
            c.unsent(t * 500);
        }
        assert_eq!(c.poll(5500).frames.len(), 1); // this one leaves
        assert!(c.poll(9499).frames.is_empty());
        assert_eq!(c.poll(9500).frames.len(), 1);
    }

    fn bind(c: &mut Dhcp, now: u64, lease: u32) -> Lease {
        let d = sent(&c.start(now).frames[0]).1;
        assert_eq!(msg_type(&d), 1);
        let o = c.input(now, &reply(&d, 2, &std_opts(lease)));
        assert_eq!(c.state(), State::Requesting);
        let (src, r) = sent(&o.frames[0]);
        assert_eq!(src, [0; 4]);
        assert_eq!(msg_type(&r), 3);
        assert_eq!(opt(&r, 50).unwrap(), &YOURS);
        assert_eq!(opt(&r, 54).unwrap(), &SRV);
        let o = c.input(now, &reply(&r, 5, &std_opts(lease)));
        match o.event { Some(Event::Bound(l)) => l, e => panic!("{:?}", e) }
    }

    #[test]
    fn discover_offer_request_ack_binds() {
        let mut c = Dhcp::new(MAC, 1);
        let d = c.start(0);
        let (src, m) = sent(&d.frames[0]);
        assert_eq!(src, [0; 4]);
        assert_eq!(m[0], 1);
        assert_eq!(&m[28..34], &MAC);
        assert_eq!(msg_type(&m), 1);
        let l = bind(&mut Dhcp::new(MAC, 1), 0, 600);
        assert_eq!(l, Lease { ip: YOURS, mask: [255, 255, 255, 0], gateway: SRV, dns: [10, 0, 2, 3], server: SRV, lease_s: 600 });
    }

    #[test]
    fn ignores_foreign_xid_mac_and_garbage() {
        let mut c = Dhcp::new(MAC, 1);
        let d = sent(&c.start(0).frames[0]).1;
        let mut bad = reply(&d, 2, &std_opts(600));
        bad[4] ^= 0xff;
        assert!(c.input(0, &bad).frames.is_empty());
        let mut bad = reply(&d, 2, &std_opts(600));
        bad[28] ^= 0xff;
        assert!(c.input(0, &bad).frames.is_empty());
        assert!(c.input(0, &[1, 2, 3]).frames.is_empty());
        assert!(c.input(0, &vec![0u8; 400]).frames.is_empty());
        assert_eq!(c.state(), State::Selecting);
        // An ACK while selecting means nothing either.
        assert!(c.input(0, &reply(&d, 5, &std_opts(600))).event.is_none());
        assert_eq!(c.state(), State::Selecting);
    }

    #[test]
    fn retransmits_discover_with_backoff() {
        let mut c = Dhcp::new(MAC, 1);
        c.start(0);
        assert!(c.poll(3_999).frames.is_empty());
        assert_eq!(c.poll(4_000).frames.len(), 1);
        assert!(c.poll(4_001 + 7_000).frames.is_empty()); // next one at 4 + 8 s
        assert_eq!(c.poll(12_000).frames.len(), 1);
    }

    #[test]
    fn a_slow_offer_is_taken_after_asking_again() {
        let mut c = Dhcp::new(MAC, 1);
        let first = sent(&c.start(0).frames[0]).1;
        let second = sent(&c.poll(4_000).frames[0]).1;
        assert_eq!((first[10], second[10], c.tries()), (0, 0x80, 2)); // broadcast answers by turns
        assert_eq!(c.input(4_001, &reply(&first, 2, &std_opts(600))).frames.len(), 1);
        assert_eq!(c.state(), State::Requesting);
    }

    #[test]
    fn renews_at_t1_from_the_leased_address_and_keeps_the_lease() {
        let mut c = Dhcp::new(MAC, 1);
        bind(&mut c, 0, 600);
        assert!(c.poll(299_999).frames.is_empty());
        let o = c.poll(300_000);
        let (src, r) = sent(&o.frames[0]);
        assert_eq!(src, YOURS);
        assert_eq!(msg_type(&r), 3);
        assert_eq!(&r[12..16], &YOURS); // ciaddr
        assert!(opt(&r, 50).is_none() && opt(&r, 54).is_none());
        let o = c.input(300_100, &reply(&r, 5, &std_opts(600)));
        assert!(matches!(o.event, Some(Event::Bound(_))));
        assert_eq!(c.state(), State::Bound);
        assert!(c.poll(300_200).frames.is_empty()); // timers restarted from the renewal
    }

    #[test]
    fn lease_expiry_reports_lost_and_starts_over() {
        let mut c = Dhcp::new(MAC, 1);
        bind(&mut c, 0, 60);
        let mut lost = false;
        let mut discovers = 0;
        for t in (0..70_000).step_by(1000) {
            let o = c.poll(t);
            if o.event == Some(Event::Lost) { lost = true; }
            for f in &o.frames {
                if msg_type(&sent(f).1) == 1 { discovers += 1; }
            }
        }
        assert!(lost);
        assert!(discovers >= 1);
        assert_eq!(c.state(), State::Selecting);
        assert!(c.lease().is_none());
    }

    #[test]
    fn nak_drops_the_lease_and_discovers_again() {
        let mut c = Dhcp::new(MAC, 1);
        bind(&mut c, 0, 600);
        c.poll(300_000); // renewing
        let req = {
            let o = c.poll(300_000 + 60_000);
            sent(&o.frames[0]).1
        };
        let o = c.input(361_000, &reply(&req, 6, &[]));
        assert_eq!(o.event, Some(Event::Lost));
        assert_eq!(msg_type(&sent(&o.frames[0]).1), 1);
        assert_eq!(c.state(), State::Selecting);
    }

    #[test]
    fn missing_mask_falls_back_to_the_class_and_infinite_lease_is_capped() {
        let mut c = Dhcp::new(MAC, 1);
        let d = sent(&c.start(0).frames[0]).1;
        let o = c.input(0, &reply(&d, 2, &[(51, vec![255, 255, 255, 255])]));
        let r = sent(&o.frames[0]).1;
        let o = c.input(0, &reply(&r, 5, &[(51, vec![255, 255, 255, 255])]));
        let Some(Event::Bound(l)) = o.event else { panic!() };
        assert_eq!(l.mask, [255, 0, 0, 0]);
        assert_eq!(l.gateway, [0; 4]);
        assert_eq!(l.lease_s, 86_400);
    }

    #[test]
    fn requesting_gives_up_and_goes_back_to_discover() {
        let mut c = Dhcp::new(MAC, 1);
        let d = sent(&c.start(0).frames[0]).1;
        c.input(0, &reply(&d, 2, &std_opts(600)));
        let mut t = 0;
        let mut back = false;
        for _ in 0..40 {
            t += 1000;
            for f in c.poll(t).frames {
                if msg_type(&sent(&f).1) == 1 { back = true; }
            }
        }
        assert!(back);
    }

    /// End to end through the Stack: an OFFER unicast to the offered address
    /// (not ours yet) reaches the client when `dhcp_open` is set, and only then.
    #[test]
    fn stack_delivers_port_68_to_an_unconfigured_host_only_while_dhcp_runs() {
        let mut c = Dhcp::new(MAC, 1);
        let d = sent(&c.start(0).frames[0]).1;
        let payload = reply(&d, 2, &std_opts(600));
        let udp = build_udp(SRV, YOURS, 67, 68, &payload);
        let pkt = build_ipv4(PROTO_UDP, SRV, YOURS, 9, &udp);
        let frame = build_eth(MAC, SRV_MAC, ETHERTYPE_IPV4, &pkt);

        let mut s = Stack::new(MAC, [10, 0, 2, 15], [255, 255, 255, 0], SRV);
        assert!(s.input(&frame).event.is_none());
        s.dhcp_open = true;
        match s.input(&frame).event {
            Some(super::net_core::Event::Udp { dport: 68, data, .. }) => assert_eq!(data, payload),
            e => panic!("{:?}", e),
        }
        let _ = dhcp_core::DHCP_SERVER_PORT;
    }
}
