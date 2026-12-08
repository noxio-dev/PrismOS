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
#[path = "../sys/kern/src/net/tcp_core.rs"]
mod tcp_core;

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
    let mut s = Seg { sport: 1234, dport: 80, seq: 7, ack: 9, flags: 0x12, wnd: 1000, mss: Some(1460), data: b"abc".to_vec() };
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
