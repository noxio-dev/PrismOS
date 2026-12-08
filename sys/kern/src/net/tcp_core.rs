// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// TCP as a pure state machine (RFC 793, the useful subset), host-tested by
// tests/net_host.rs.  No clock, no NIC: every entry point takes `now` in
// milliseconds and returns the segments to transmit.
//
// What it does: active and passive open, in-order data both ways with
// cumulative ACKs, a fixed congestion window, go-back-N retransmission with
// an exponential timeout, zero-window probes, FIN / RST handling, TIME_WAIT,
// a bounded accept queue.  The MSS option is sent and honoured.
//
// What it does not: out-of-order buffering (a segment past a hole is dropped
// and a duplicate ACK sent), window scaling, SACK, timestamps, slow start /
// congestion avoidance, delayed ACKs, urgent data, simultaneous open,
// keep-alives.  Fine for a small system talking to one gateway; a lossy
// path will be slow, never wrong.

extern crate alloc;

use super::net_core::{checksum_parts, Ip4, PROTO_TCP};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

pub const FIN: u8 = 0x01;
pub const SYN: u8 = 0x02;
pub const RST: u8 = 0x04;
pub const PSH: u8 = 0x08;
pub const ACK: u8 = 0x10;

pub const EAGAIN: i32 = 11;
pub const EINVAL: i32 = 22;
pub const EPIPE: i32 = 32;
pub const EADDRINUSE: i32 = 98;
pub const ECONNRESET: i32 = 104;
pub const EISCONN: i32 = 106;
pub const ENOTCONN: i32 = 107;
pub const ETIMEDOUT: i32 = 110;
pub const ECONNREFUSED: i32 = 111;

pub const MSS: usize = 1460;
pub const RCV_CAP: usize = 32 * 1024;
pub const SND_CAP: usize = 64 * 1024;
const CWND: usize = 16 * MSS;
const RTO_INIT: u64 = 400;
const RTO_MAX: u64 = 8_000;
const MAX_RETRIES: u32 = 8;
const TIME_WAIT_MS: u64 = 1_000;

// ------------------------------------------------------------------ segment

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seg {
    pub sport: u16,
    pub dport: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub wnd: u16,
    pub mss: Option<u16>,
    pub data: Vec<u8>,
}

impl Seg {
    fn new(sport: u16, dport: u16, seq: u32, ack: u32, flags: u8) -> Seg {
        Seg { sport, dport, seq, ack, flags, wnd: 0, mss: None, data: Vec::new() }
    }

    /// Sequence space this segment uses (data, plus one each for SYN and FIN).
    pub fn seq_len(&self) -> u32 {
        self.data.len() as u32 + (self.flags & SYN != 0) as u32 + (self.flags & FIN != 0) as u32
    }

    pub fn encode(&self, src: Ip4, dst: Ip4) -> Vec<u8> {
        let hlen = if self.mss.is_some() { 24 } else { 20 };
        let mut b = Vec::with_capacity(hlen + self.data.len());
        b.extend_from_slice(&self.sport.to_be_bytes());
        b.extend_from_slice(&self.dport.to_be_bytes());
        b.extend_from_slice(&self.seq.to_be_bytes());
        b.extend_from_slice(&self.ack.to_be_bytes());
        b.push((hlen as u8 / 4) << 4);
        b.push(self.flags);
        b.extend_from_slice(&self.wnd.to_be_bytes());
        b.extend_from_slice(&[0, 0, 0, 0]); // checksum, urgent pointer
        if let Some(m) = self.mss {
            b.extend_from_slice(&[2, 4]);
            b.extend_from_slice(&m.to_be_bytes());
        }
        b.extend_from_slice(&self.data);
        let c = tcp_checksum(src, dst, &b);
        b[16..18].copy_from_slice(&c.to_be_bytes());
        b
    }

    pub fn decode(src: Ip4, dst: Ip4, b: &[u8]) -> Option<Seg> {
        if b.len() < 20 {
            return None;
        }
        let hlen = (b[12] >> 4) as usize * 4;
        if hlen < 20 || hlen > b.len() || tcp_checksum(src, dst, b) != 0 {
            return None;
        }
        let mut mss = None;
        let mut o = 20;
        while o < hlen {
            match b[o] {
                0 => break,
                1 => o += 1,
                k => {
                    if o + 1 >= hlen || (b[o + 1] as usize) < 2 || o + b[o + 1] as usize > hlen {
                        return None;
                    }
                    if k == 2 && b[o + 1] == 4 {
                        mss = Some(u16::from_be_bytes([b[o + 2], b[o + 3]]));
                    }
                    o += b[o + 1] as usize;
                }
            }
        }
        Some(Seg {
            sport: u16::from_be_bytes([b[0], b[1]]),
            dport: u16::from_be_bytes([b[2], b[3]]),
            seq: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            ack: u32::from_be_bytes([b[8], b[9], b[10], b[11]]),
            flags: b[13],
            wnd: u16::from_be_bytes([b[14], b[15]]),
            mss,
            data: b[hlen..].to_vec(),
        })
    }
}

fn tcp_checksum(src: Ip4, dst: Ip4, seg: &[u8]) -> u16 {
    let len = (seg.len() as u16).to_be_bytes();
    let pseudo = [src[0], src[1], src[2], src[3], dst[0], dst[1], dst[2], dst[3], 0, PROTO_TCP, len[0], len[1]];
    checksum_parts(&[&pseudo, seg])
}

// -------------------------------------------------------------- connection

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Closed,
    SynSent,
    SynRcvd,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    Data(Vec<u8>),
    Eof,
    WouldBlock,
    Err(i32),
}

pub struct Tcb {
    pub state: State,
    pub lip: Ip4,
    pub lport: u16,
    pub rip: Ip4,
    pub rport: u16,
    pub err: Option<i32>,
    iss: u32,
    snd_una: u32,
    snd_wnd: u32,
    rcv_nxt: u32,
    mss: usize,
    /// Unacknowledged bytes from `snd_una` on; the first `data_sent` of them
    /// have been transmitted.
    sendq: VecDeque<u8>,
    data_sent: usize,
    recvq: VecDeque<u8>,
    syn_out: bool,
    fin_wanted: bool,
    fin_sent: bool,
    fin_acked: bool,
    rd_eof: bool,
    ack_pending: bool,
    last_tx: u64,
    rto: u64,
    retries: u32,
    tw_start: u64,
}

fn seq_diff(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b) as i32
}

impl Tcb {
    fn blank(state: State, lip: Ip4, lport: u16, rip: Ip4, rport: u16, iss: u32) -> Tcb {
        Tcb {
            state,
            lip,
            lport,
            rip,
            rport,
            err: None,
            iss,
            snd_una: iss,
            snd_wnd: 0,
            rcv_nxt: 0,
            mss: 536,
            sendq: VecDeque::new(),
            data_sent: 0,
            recvq: VecDeque::new(),
            syn_out: false,
            fin_wanted: false,
            fin_sent: false,
            fin_acked: false,
            rd_eof: false,
            ack_pending: false,
            last_tx: 0,
            rto: RTO_INIT,
            retries: 0,
            tw_start: 0,
        }
    }

    /// Active open: the SYN goes out on the first `poll`.
    pub fn connect(lip: Ip4, lport: u16, rip: Ip4, rport: u16, iss: u32) -> Tcb {
        Tcb::blank(State::SynSent, lip, lport, rip, rport, iss)
    }

    /// Passive open from a received SYN: the SYN|ACK goes out on the first `poll`.
    pub fn accept(lip: Ip4, lport: u16, rip: Ip4, rport: u16, iss: u32, syn: &Seg) -> Tcb {
        let mut t = Tcb::blank(State::SynRcvd, lip, lport, rip, rport, iss);
        t.rcv_nxt = syn.seq.wrapping_add(1);
        t.snd_wnd = syn.wnd as u32;
        t.mss = syn.mss.map_or(536, |m| (m as usize).clamp(64, MSS));
        t
    }

    fn inflight(&self) -> bool {
        self.syn_out || self.data_sent > 0 || (self.fin_sent && !self.fin_acked)
    }

    fn rcv_wnd(&self) -> u16 {
        (RCV_CAP - self.recvq.len().min(RCV_CAP)).min(65535) as u16
    }

    fn snd_nxt(&self) -> u32 {
        self.snd_una.wrapping_add(self.data_sent as u32).wrapping_add(self.fin_sent as u32)
    }

    /// Everything this connection wants to transmit now: handshake, new data
    /// inside the window, a FIN, retransmissions, a pure ACK when nothing
    /// else carries one.
    pub fn poll(&mut self, now: u64) -> Vec<Seg> {
        let mut out: Vec<Seg> = Vec::new();
        if self.state == State::TimeWait && now.saturating_sub(self.tw_start) >= TIME_WAIT_MS {
            self.state = State::Closed;
        }
        if self.state == State::Closed {
            return out;
        }
        if self.inflight() && now.saturating_sub(self.last_tx) >= self.rto {
            // Go back N: everything unacknowledged is sent again.
            self.data_sent = 0;
            self.fin_sent = false;
            self.syn_out = false;
            self.retries += 1;
            self.rto = (self.rto * 2).min(RTO_MAX);
            if self.retries > MAX_RETRIES {
                self.err = Some(ETIMEDOUT);
                self.state = State::Closed;
                return out;
            }
        }
        match self.state {
            State::SynSent if !self.syn_out => {
                let mut s = Seg::new(self.lport, self.rport, self.iss, 0, SYN);
                s.mss = Some(MSS as u16);
                out.push(s);
                self.syn_out = true;
                self.last_tx = now;
            }
            State::SynRcvd if !self.syn_out => {
                let mut s = Seg::new(self.lport, self.rport, self.iss, self.rcv_nxt, SYN | ACK);
                s.mss = Some(MSS as u16);
                out.push(s);
                self.syn_out = true;
                self.last_tx = now;
            }
            State::Established | State::CloseWait | State::FinWait1 | State::Closing | State::LastAck => {
                let mut cap = (self.snd_wnd as usize).min(CWND);
                if self.snd_wnd == 0 {
                    // Zero window: one byte as a probe once the timer says so.
                    let probe = self.data_sent == 0 && !self.sendq.is_empty() && now.saturating_sub(self.last_tx) >= self.rto;
                    cap = probe as usize;
                }
                while self.data_sent < self.sendq.len() && self.data_sent < cap {
                    let n = self.mss.min(self.sendq.len() - self.data_sent).min(cap - self.data_sent);
                    let from = self.data_sent;
                    let mut s = Seg::new(
                        self.lport,
                        self.rport,
                        self.snd_una.wrapping_add(from as u32),
                        self.rcv_nxt,
                        ACK | PSH,
                    );
                    s.data = self.sendq.range(from..from + n).copied().collect();
                    out.push(s);
                    self.data_sent += n;
                    self.last_tx = now;
                }
                if self.fin_wanted && !self.fin_sent && self.data_sent == self.sendq.len() {
                    let seq = self.snd_una.wrapping_add(self.data_sent as u32);
                    out.push(Seg::new(self.lport, self.rport, seq, self.rcv_nxt, FIN | ACK));
                    self.fin_sent = true;
                    self.last_tx = now;
                }
            }
            _ => {}
        }
        if out.is_empty() && self.ack_pending && !matches!(self.state, State::SynSent | State::SynRcvd) {
            out.push(Seg::new(self.lport, self.rport, self.snd_nxt(), self.rcv_nxt, ACK));
        }
        if !out.is_empty() {
            self.ack_pending = false;
        }
        let wnd = self.rcv_wnd();
        for s in out.iter_mut() {
            s.wnd = wnd;
            if s.flags & ACK != 0 {
                s.ack = self.rcv_nxt;
            }
        }
        out
    }

    fn reset_reply(&self) -> Seg {
        Seg::new(self.lport, self.rport, self.snd_nxt(), 0, RST)
    }

    /// Process one segment addressed to this connection; returns what to send.
    pub fn input(&mut self, now: u64, seg: &Seg) -> Vec<Seg> {
        match self.state {
            State::Closed => return Vec::new(),
            State::SynSent => {
                let ack_ok = seg.flags & ACK != 0 && seg.ack == self.iss.wrapping_add(1);
                if seg.flags & ACK != 0 && !ack_ok {
                    return if seg.flags & RST == 0 {
                        alloc::vec![Seg::new(self.lport, self.rport, seg.ack, 0, RST)]
                    } else {
                        Vec::new()
                    };
                }
                if seg.flags & RST != 0 {
                    if ack_ok {
                        self.err = Some(ECONNREFUSED);
                        self.state = State::Closed;
                    }
                    return Vec::new();
                }
                if seg.flags & SYN != 0 && ack_ok {
                    self.rcv_nxt = seg.seq.wrapping_add(1);
                    self.snd_una = self.iss.wrapping_add(1);
                    self.snd_wnd = seg.wnd as u32;
                    self.mss = seg.mss.map_or(536, |m| (m as usize).clamp(64, MSS));
                    self.syn_out = false;
                    self.retries = 0;
                    self.rto = RTO_INIT;
                    self.state = State::Established;
                    self.ack_pending = true;
                }
                return self.poll(now);
            }
            State::SynRcvd => {
                if seg.flags & RST != 0 {
                    self.err = Some(ECONNRESET);
                    self.state = State::Closed;
                    return Vec::new();
                }
                if seg.flags & SYN != 0 && seg.seq.wrapping_add(1) == self.rcv_nxt {
                    self.syn_out = false; // the peer repeats its SYN: answer again
                    return self.poll(now);
                }
                if seg.flags & ACK != 0 && seg.ack == self.iss.wrapping_add(1) {
                    self.snd_una = seg.ack;
                    self.snd_wnd = seg.wnd as u32;
                    self.syn_out = false;
                    self.retries = 0;
                    self.rto = RTO_INIT;
                    self.state = State::Established;
                } else {
                    return alloc::vec![Seg::new(self.lport, self.rport, seg.ack, 0, RST)];
                }
                // fall through: the same segment may carry data or a FIN
            }
            _ => {}
        }

        if seg.flags & RST != 0 {
            // Accept only a reset that lands inside the receive window.
            let off = seq_diff(seg.seq, self.rcv_nxt);
            if off >= 0 && (off as usize) <= RCV_CAP {
                self.err = Some(ECONNRESET);
                self.state = State::Closed;
            }
            return Vec::new();
        }
        if seg.flags & SYN != 0 {
            self.ack_pending = true; // a stray SYN: restate where we are
            return self.poll(now);
        }

        if seg.flags & ACK != 0 {
            let adv = seg.ack.wrapping_sub(self.snd_una);
            let max = self.sendq.len() as u32 + self.fin_wanted as u32;
            if adv > 0 && adv <= max {
                let data_acked = (adv as usize).min(self.sendq.len());
                self.sendq.drain(..data_acked);
                self.data_sent = self.data_sent.saturating_sub(data_acked);
                self.snd_una = seg.ack;
                self.retries = 0;
                self.rto = RTO_INIT;
                self.last_tx = now;
                if adv as usize > data_acked && !self.fin_acked {
                    self.fin_acked = true;
                    self.fin_wanted = false;
                    self.fin_sent = false;
                    match self.state {
                        State::FinWait1 => self.state = State::FinWait2,
                        State::Closing => {
                            self.state = State::TimeWait;
                            self.tw_start = now;
                        }
                        State::LastAck => self.state = State::Closed,
                        _ => {}
                    }
                }
            }
            if adv <= max {
                self.snd_wnd = seg.wnd as u32;
            }
        }

        let can_receive = matches!(self.state, State::Established | State::FinWait1 | State::FinWait2);
        let has_payload = !seg.data.is_empty() || seg.flags & FIN != 0;
        if has_payload {
            self.ack_pending = true; // new data, a duplicate or a hole: always answer
            if can_receive {
                let off = seq_diff(seg.seq, self.rcv_nxt);
                if off <= 0 {
                    let skip = (-(off as i64)) as usize;
                    let data: &[u8] = if skip < seg.data.len() { &seg.data[skip..] } else { &[] };
                    let n = data.len().min(RCV_CAP - self.recvq.len().min(RCV_CAP));
                    self.recvq.extend(&data[..n]);
                    self.rcv_nxt = self.rcv_nxt.wrapping_add(n as u32);
                    let fin_here = seg.flags & FIN != 0
                        && seg.seq.wrapping_add(seg.data.len() as u32) == self.rcv_nxt
                        && n == data.len();
                    if fin_here && !self.rd_eof {
                        self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
                        self.rd_eof = true;
                        match self.state {
                            State::Established => self.state = State::CloseWait,
                            State::FinWait1 => self.state = State::Closing,
                            State::FinWait2 => {
                                self.state = State::TimeWait;
                                self.tw_start = now;
                            }
                            _ => {}
                        }
                    }
                }
                // off > 0: a hole before this segment: dropped, the ACK above is the duplicate
            }
        }
        self.poll(now)
    }

    // ---------------------------------------------------------- application

    /// Queue data to send; how many bytes were taken.
    pub fn write(&mut self, data: &[u8]) -> Result<usize, i32> {
        if let Some(e) = self.err {
            return Err(e);
        }
        match self.state {
            State::Established | State::CloseWait => {}
            State::SynSent | State::SynRcvd => return Err(ENOTCONN),
            _ => return Err(EPIPE),
        }
        let room = SND_CAP - self.sendq.len().min(SND_CAP);
        let n = data.len().min(room);
        self.sendq.extend(&data[..n]);
        Ok(n)
    }

    pub fn read(&mut self, max: usize) -> Read {
        if !self.recvq.is_empty() {
            let n = max.min(self.recvq.len());
            let was_full = self.recvq.len() >= RCV_CAP / 2;
            let v: Vec<u8> = self.recvq.drain(..n).collect();
            if was_full {
                self.ack_pending = true; // a window update
            }
            return Read::Data(v);
        }
        if let Some(e) = self.err {
            return Read::Err(e);
        }
        if self.rd_eof || self.state == State::Closed {
            return Read::Eof;
        }
        match self.state {
            State::SynSent | State::SynRcvd => Read::Err(ENOTCONN),
            _ => Read::WouldBlock,
        }
    }

    /// Stop sending: a FIN follows the queued data.
    pub fn shutdown_write(&mut self) {
        match self.state {
            State::SynSent | State::SynRcvd => self.state = State::Closed,
            State::Established => {
                self.fin_wanted = true;
                self.state = State::FinWait1;
            }
            State::CloseWait => {
                self.fin_wanted = true;
                self.state = State::LastAck;
            }
            _ => {}
        }
    }

    /// Abort: a RST to send (if the peer knows us) and the connection is gone.
    pub fn abort(&mut self) -> Option<Seg> {
        let r = match self.state {
            State::Closed | State::SynSent | State::TimeWait => None,
            _ => Some(self.reset_reply()),
        };
        self.state = State::Closed;
        r
    }

    pub fn readable(&self) -> bool {
        !self.recvq.is_empty() || self.rd_eof || self.err.is_some() || self.state == State::Closed
    }

    pub fn writable(&self) -> bool {
        self.err.is_some()
            || matches!(self.state, State::Established | State::CloseWait) && self.sendq.len() < SND_CAP
            || matches!(self.state, State::Closed)
    }

    pub fn unread(&self) -> usize {
        self.recvq.len()
    }

    pub fn established(&self) -> bool {
        matches!(self.state, State::Established | State::CloseWait | State::FinWait1 | State::FinWait2 | State::Closing | State::LastAck | State::TimeWait)
    }
}

// -------------------------------------------------------------------- table

/// A segment ready for the IP layer.
pub struct Out {
    pub src: Ip4,
    pub dst: Ip4,
    pub bytes: Vec<u8>,
}

enum Role {
    Fresh,
    Listen { backlog: usize, queue: Vec<usize> },
    Conn(Tcb),
}

struct Sock {
    role: Role,
    bound: Option<u16>,
    /// The application let go: the slot lives until the connection is Closed.
    orphan: bool,
    /// For a passive connection not yet handed to `accept`: its listener.
    parent: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub state: State,
    pub listening: bool,
    pub lip: Ip4,
    pub lport: u16,
    pub rip: Ip4,
    pub rport: u16,
    pub err: Option<i32>,
    pub readable: bool,
    pub writable: bool,
    pub hup: bool,
    pub unread: usize,
}

pub struct Tcp {
    socks: Vec<Option<Sock>>,
    ephemeral: u16,
    iss_ctr: u32,
}

impl Default for Tcp {
    fn default() -> Self {
        Tcp::new()
    }
}

impl Tcp {
    pub const fn new() -> Tcp {
        Tcp { socks: Vec::new(), ephemeral: 49152, iss_ctr: 0x1000 }
    }

    fn sock(&mut self, id: usize) -> Option<&mut Sock> {
        self.socks.get_mut(id).and_then(|s| s.as_mut())
    }

    fn encode(t: &Tcb, segs: Vec<Seg>, out: &mut Vec<Out>) {
        for s in segs {
            out.push(Out { src: t.lip, dst: t.rip, bytes: s.encode(t.lip, t.rip) });
        }
    }

    fn next_iss(&mut self, now: u64) -> u32 {
        self.iss_ctr = self.iss_ctr.wrapping_add(64_009);
        (now as u32).wrapping_mul(250).wrapping_add(self.iss_ctr)
    }

    pub fn new_sock(&mut self) -> usize {
        let s = Sock { role: Role::Fresh, bound: None, orphan: false, parent: None };
        if let Some(i) = self.socks.iter().position(|x| x.is_none()) {
            self.socks[i] = Some(s);
            i
        } else {
            self.socks.push(Some(s));
            self.socks.len() - 1
        }
    }

    fn port_in_use(&self, port: u16, except: usize) -> bool {
        self.socks.iter().enumerate().any(|(i, s)| i != except && s.as_ref().map_or(false, |s| s.bound == Some(port)))
    }

    fn alloc_port(&mut self, rip: Ip4, rport: u16) -> u16 {
        loop {
            let p = self.ephemeral;
            self.ephemeral = if p >= 65000 { 49152 } else { p + 1 };
            let busy = self.socks.iter().flatten().any(|s| {
                s.bound == Some(p) || matches!(&s.role, Role::Conn(t) if t.lport == p && t.rip == rip && t.rport == rport && t.state != State::Closed)
            });
            if !busy {
                return p;
            }
        }
    }

    pub fn bind(&mut self, id: usize, port: u16) -> Result<(), i32> {
        if self.port_in_use(port, id) {
            return Err(EADDRINUSE);
        }
        let s = self.sock(id).ok_or(EINVAL)?;
        if s.bound.is_some() || !matches!(s.role, Role::Fresh) {
            return Err(EINVAL);
        }
        s.bound = Some(port);
        Ok(())
    }

    pub fn listen(&mut self, id: usize, backlog: usize) -> Result<(), i32> {
        let unbound = self.sock(id).ok_or(EINVAL)?.bound.is_none();
        if unbound {
            let p = self.alloc_port([0; 4], 0);
            self.sock(id).unwrap().bound = Some(p);
        }
        let s = self.sock(id).unwrap();
        match &mut s.role {
            Role::Fresh => {
                s.role = Role::Listen { backlog: backlog.clamp(1, 128), queue: Vec::new() };
                Ok(())
            }
            Role::Listen { backlog: b, .. } => {
                *b = backlog.clamp(1, 128);
                Ok(())
            }
            Role::Conn(_) => Err(EINVAL),
        }
    }

    /// Start a connection; the SYN is in the returned segments.
    pub fn connect(&mut self, id: usize, now: u64, lip: Ip4, rip: Ip4, rport: u16) -> Result<Vec<Out>, i32> {
        let (bound, fresh) = {
            let s = self.sock(id).ok_or(EINVAL)?;
            (s.bound, matches!(s.role, Role::Fresh))
        };
        if !fresh {
            return Err(match self.sock(id).map(|s| &s.role) {
                Some(Role::Conn(_)) => EISCONN,
                _ => EINVAL,
            });
        }
        let lport = bound.unwrap_or_else(|| self.alloc_port(rip, rport));
        let iss = self.next_iss(now);
        let mut t = Tcb::connect(lip, lport, rip, rport, iss);
        let segs = t.poll(now);
        let mut out = Vec::new();
        Tcp::encode(&t, segs, &mut out);
        self.sock(id).unwrap().role = Role::Conn(t);
        Ok(out)
    }

    /// Take a finished connection off a listener's queue.
    pub fn accept(&mut self, id: usize) -> Result<Option<usize>, i32> {
        let s = self.sock(id).ok_or(EINVAL)?;
        match &mut s.role {
            Role::Listen { queue, .. } => Ok(if queue.is_empty() { None } else { Some(queue.remove(0)) }),
            _ => Err(EINVAL),
        }
    }

    pub fn write(&mut self, id: usize, data: &[u8]) -> Result<usize, i32> {
        match self.sock(id).map(|s| &mut s.role) {
            Some(Role::Conn(t)) => t.write(data),
            _ => Err(ENOTCONN),
        }
    }

    pub fn read(&mut self, id: usize, max: usize) -> Read {
        match self.sock(id).map(|s| &mut s.role) {
            Some(Role::Conn(t)) => t.read(max),
            _ => Read::Err(ENOTCONN),
        }
    }

    pub fn shutdown_write(&mut self, id: usize) {
        if let Some(Role::Conn(t)) = self.sock(id).map(|s| &mut s.role) {
            t.shutdown_write();
        }
    }

    /// The application closed its descriptor.
    pub fn close(&mut self, id: usize) -> Vec<Out> {
        let mut out = Vec::new();
        let Some(s) = self.sock(id) else { return out };
        s.orphan = true;
        match &mut s.role {
            Role::Fresh => {
                self.socks[id] = None;
            }
            Role::Listen { queue, .. } => {
                let kids: Vec<usize> = core::mem::take(queue);
                self.socks[id] = None;
                // Connections nobody accepted yet are reset, as are those still handshaking.
                let all: Vec<usize> = (0..self.socks.len()).filter(|&k| self.socks[k].as_ref().map_or(false, |c| c.parent == Some(id))).collect();
                for k in kids.into_iter().chain(all) {
                    if let Some(c) = self.socks.get_mut(k).and_then(|c| c.as_mut()) {
                        if let Role::Conn(t) = &mut c.role {
                            if let Some(r) = t.abort() {
                                out.push(Out { src: t.lip, dst: t.rip, bytes: r.encode(t.lip, t.rip) });
                            }
                        }
                        self.socks[k] = None;
                    }
                }
            }
            Role::Conn(t) => {
                if t.rd_eof || t.state != State::Closed {
                    t.shutdown_write();
                }
            }
        }
        out
    }

    pub fn info(&self, id: usize) -> Option<Info> {
        let s = self.socks.get(id)?.as_ref()?;
        Some(match &s.role {
            Role::Fresh => Info {
                state: State::Closed,
                listening: false,
                lip: [0; 4],
                lport: s.bound.unwrap_or(0),
                rip: [0; 4],
                rport: 0,
                err: None,
                readable: false,
                writable: true,
                hup: false,
                unread: 0,
            },
            Role::Listen { queue, .. } => Info {
                state: State::Closed,
                listening: true,
                lip: [0; 4],
                lport: s.bound.unwrap_or(0),
                rip: [0; 4],
                rport: 0,
                err: None,
                readable: !queue.is_empty(),
                writable: false,
                hup: false,
                unread: queue.len(),
            },
            Role::Conn(t) => Info {
                state: t.state,
                listening: false,
                lip: t.lip,
                lport: t.lport,
                rip: t.rip,
                rport: t.rport,
                err: t.err,
                readable: t.readable(),
                writable: t.writable() && t.established(),
                hup: t.state == State::Closed || t.rd_eof,
                unread: t.unread(),
            },
        })
    }

    /// A TCP segment arrived for `dst` from `src`.
    pub fn input(&mut self, now: u64, src: Ip4, dst: Ip4, bytes: &[u8]) -> Vec<Out> {
        let mut out = Vec::new();
        let Some(seg) = Seg::decode(src, dst, bytes) else { return out };

        // An existing connection?
        let found = self.socks.iter().position(|s| {
            s.as_ref().map_or(false, |s| matches!(&s.role, Role::Conn(t) if t.state != State::Closed && t.lip == dst && t.lport == seg.dport && t.rip == src && t.rport == seg.sport))
        });
        if let Some(i) = found {
            let s = self.socks[i].as_mut().unwrap();
            let Role::Conn(t) = &mut s.role else { unreachable!() };
            let segs = t.input(now, &seg);
            Tcp::encode(t, segs, &mut out);
            let established = t.state != State::SynRcvd && t.state != State::Closed;
            if established {
                if let Some(p) = s.parent.take() {
                    if let Some(Role::Listen { queue, .. }) = self.socks.get_mut(p).and_then(|l| l.as_mut()).map(|l| &mut l.role) {
                        queue.push(i);
                    }
                }
            }
            return out;
        }

        // A listener on that port?
        if seg.flags & (SYN | ACK | RST) == SYN {
            let lid = self.socks.iter().position(|s| s.as_ref().map_or(false, |s| s.bound == Some(seg.dport) && matches!(s.role, Role::Listen { .. })));
            if let Some(lid) = lid {
                let (backlog, queued) = match &self.socks[lid].as_ref().unwrap().role {
                    Role::Listen { backlog, queue } => (*backlog, queue.len()),
                    _ => unreachable!(),
                };
                let handshaking = self.socks.iter().flatten().filter(|s| s.parent == Some(lid)).count();
                if queued + handshaking >= backlog {
                    return out; // full: the SYN is dropped, the peer retries
                }
                let iss = self.next_iss(now);
                let mut t = Tcb::accept(dst, seg.dport, src, seg.sport, iss, &seg);
                let segs = t.poll(now);
                Tcp::encode(&t, segs, &mut out);
                let child = Sock { role: Role::Conn(t), bound: None, orphan: false, parent: Some(lid) };
                if let Some(i) = self.socks.iter().position(|x| x.is_none()) {
                    self.socks[i] = Some(child);
                } else {
                    self.socks.push(Some(child));
                }
                return out;
            }
        }

        // Nobody: tell the sender, unless that was a reset itself.
        if seg.flags & RST == 0 {
            let r = if seg.flags & ACK != 0 {
                Seg::new(seg.dport, seg.sport, seg.ack, 0, RST)
            } else {
                Seg::new(seg.dport, seg.sport, 0, seg.seq.wrapping_add(seg.seq_len()), RST | ACK)
            };
            out.push(Out { src: dst, dst: src, bytes: r.encode(dst, src) });
        }
        out
    }

    /// Timers and pending data of every connection; frees finished orphans.
    pub fn poll(&mut self, now: u64) -> Vec<Out> {
        let mut out = Vec::new();
        for i in 0..self.socks.len() {
            let Some(s) = self.socks[i].as_mut() else { continue };
            let Role::Conn(t) = &mut s.role else { continue };
            let segs = t.poll(now);
            Tcp::encode(t, segs, &mut out);
            let dead = t.state == State::Closed && (s.orphan || s.parent.is_some());
            if dead {
                self.socks[i] = None;
            }
        }
        out
    }
}
