// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Networking: the interface (one virtio-net NIC, static address) tying the
// pure protocol core (`net_core`, host-tested by tests/net_host.rs) to the
// driver (`hw::virtio_net`).
//
// There is no network thread and no interrupt.  Frames are pulled from the
// NIC by `pump()`, which every blocking operation here calls in its wait loop;
// that is enough for `ping` and for the UDP exchange of a future resolver, and
// it keeps the whole stack out of interrupt context.  The address is the one
// QEMU's user-mode network hands out (10.0.2.15/24, gateway 10.0.2.2) unless
// the kernel command line says otherwise: `ip=A.B.C.D`, `netmask=A.B.C.D`,
// `gw=A.B.C.D`.

pub mod net_core;

use crate::hw::{hal, virtio_net};
use crate::lib::spin::SpinLock;
use net_core::{Event, Ip4, SendError, Stack};

static STACK: SpinLock<Option<Stack>> = SpinLock::new(None);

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
    for o in cmdline.split_whitespace() {
        if let Some(v) = o.strip_prefix("ip=").and_then(parse_ip) {
            ip = v;
        } else if let Some(v) = o.strip_prefix("netmask=").and_then(parse_ip) {
            mask = v;
        } else if let Some(v) = o.strip_prefix("gw=").and_then(parse_ip) {
            gw = v;
        }
    }
    *STACK.lock() = Some(Stack::new(mac, ip, mask, gw));
    true
}

pub fn up() -> bool {
    STACK.lock().is_some()
}

/// (mac, ip, netmask, gateway) of the interface.
pub fn config() -> Option<([u8; 6], Ip4, Ip4, Ip4)> {
    STACK.lock().as_ref().map(|s| (s.mac, s.ip, s.mask, s.gateway))
}

/// Drain the NIC's receive queue through the stack, answer what the stack
/// answers by itself (ARP, echo requests) and return the last event of interest.
pub fn pump() -> Option<Event> {
    let mut last = None;
    // Bounded: a flood cannot keep one caller here forever.
    for _ in 0..64 {
        let Some(frame) = virtio_net::recv() else { break };
        let out = match STACK.lock().as_mut() {
            Some(s) => s.input(&frame),
            None => return None,
        };
        for f in out.frames {
            let _ = virtio_net::send(&f);
        }
        if out.event.is_some() {
            last = out.event;
        }
    }
    last
}

#[derive(Debug, PartialEq, Eq)]
pub enum PingError {
    NoInterface,
    /// The next hop never answered ARP.
    Unreachable,
    TxFailed,
    TooBig,
}

/// Send one echo request to `dst` and wait up to `timeout_ms` for its reply.
/// Ok(round trip in microseconds) or Ok(None) on timeout.
pub fn ping(dst: Ip4, id: u16, seq: u16, payload: &[u8], timeout_ms: u64) -> Result<Option<u64>, PingError> {
    if !up() {
        return Err(PingError::NoInterface);
    }
    let sent_at;
    let mut asked = false;
    // First the data frame; when the MAC is unknown, ARP and retry once.
    loop {
        let r = STACK.lock().as_mut().ok_or(PingError::NoInterface)?.send_echo(dst, id, seq, payload);
        match r {
            Ok(frame) => {
                sent_at = crate::hw::clock::now_ns();
                virtio_net::send(&frame).map_err(|_| PingError::TxFailed)?;
                break;
            }
            Err(SendError::TooBig) => return Err(PingError::TooBig),
            Err(SendError::NeedArp(req)) => {
                if asked {
                    return Err(PingError::Unreachable);
                }
                asked = true;
                virtio_net::send(&req).map_err(|_| PingError::TxFailed)?;
                // Wait for the ARP reply to be learned (pump caches it).
                let hop_known = hal::wait_event(1_000, || {
                    pump();
                    STACK.lock().as_ref().map_or(false, |s| {
                        let hop = if (0..4).all(|i| dst[i] & s.mask[i] == s.ip[i] & s.mask[i]) { dst } else { s.gateway };
                        s.arp_lookup(hop).is_some()
                    })
                });
                if !hop_known {
                    return Err(PingError::Unreachable);
                }
            }
        }
    }
    let mut rtt = None;
    hal::wait_event(timeout_ms, || {
        if let Some(Event::EchoReply { from, id: rid, seq: rseq, .. }) = pump() {
            if from == dst && rid == id && rseq == seq {
                rtt = Some((crate::hw::clock::now_ns() - sent_at) / 1_000);
                return true;
            }
        }
        false
    });
    Ok(rtt)
}
