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

use net_core::*;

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
    assert_eq!(out.event, Some(Event::EchoReply { from: GW_IP, id: 5, seq: 6, len: 5 }));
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
