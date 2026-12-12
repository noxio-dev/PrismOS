// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// UHCI (USB 1.1, Intel/VIA style) host controller driver, polling mode,
// plugged into the generic classic-controller stack of hw/usbhc.rs.
//
// Schedule: the 1024-entry frame list points, every frame, at either an
// interrupt TD (HID keyboards, placed by period) or at the one QH that
// carries every control / bulk transfer.  A transfer is a chain of TDs linked
// depth first (Vf), hung under that QH, waited for synchronously, then
// unhooked.  The interrupt TDs are polled from the timer tick and re-armed.

#![allow(dead_code)]

use alloc::boxed::Box;

use crate::hw::hal::{self, mem_rd32, mem_wr32};
use crate::hw::pci;
use crate::hw::usbhc::{Hc, UsbDev, SPEED_FULL, SPEED_LOW};
use crate::hw::xhci::XErr;

// I/O registers.
const USBCMD: u16 = 0x00;
const USBSTS: u16 = 0x02;
const USBINTR: u16 = 0x04;
const FRNUM: u16 = 0x06;
const FRBASEADD: u16 = 0x08;
const SOFMOD: u16 = 0x0C;
const PORTSC: u16 = 0x10;

const CMD_RS: u16 = 1 << 0;
const CMD_HCRESET: u16 = 1 << 1;
const CMD_GRESET: u16 = 1 << 2;
const CMD_CF: u16 = 1 << 6;
const CMD_MAXP: u16 = 1 << 7;
const STS_HCH: u16 = 1 << 5;

const PS_CCS: u16 = 1 << 0;
const PS_CSC: u16 = 1 << 1;
const PS_PED: u16 = 1 << 2;
const PS_PEC: u16 = 1 << 3;
const PS_ALWAYS1: u16 = 1 << 7;
const PS_LSDA: u16 = 1 << 8;
const PS_PR: u16 = 1 << 9;

// TD control / status.
const TD_ACTIVE: u32 = 1 << 23;
const TD_LS: u32 = 1 << 26;
const TD_SPD: u32 = 1 << 29;
const TD_CERR3: u32 = 3 << 27;
/// Stalled, data buffer, babble, CRC / timeout, bit stuff (NAK is not one).
const TD_ERR: u32 = 0x0076_0000;
const TD_STALL: u32 = 1 << 22;

const LINK_T: u32 = 1;
const LINK_Q: u32 = 2;
const LINK_VF: u32 = 4;

const PID_SETUP: u32 = 0x2D;
const PID_IN: u32 = 0x69;
const PID_OUT: u32 = 0xE1;

const MAX_PORTS: u16 = 8;
const MAX_KBD: usize = 2;
/// TDs in the pool: 64 KiB of 64-byte packets.
const POOL_TDS: usize = 1024;

// Layout of the misc page.
const QH_OFF: u64 = 0x00;
const KTD_OFF: u64 = 0x10; // + 16 * k
const SETUP_OFF: u64 = 0x40;
const KBUF_OFF: u64 = 0x48; // + 8 * k

#[derive(Clone, Copy)]
struct Kb {
    used: bool,
    addr: u8,
    ep: u8,
    ls: bool,
    toggle: bool,
    cookie: usize,
    period: u32,
    errs: u8,
}

const NOKB: Kb = Kb { used: false, addr: 0, ep: 0, ls: false, toggle: false, cookie: 0, period: 1, errs: 0 };

pub struct Uhci {
    io: u16,
    ports: u8,
    frame: u64,
    misc: u64,
    pool: u64,
    kb: [Kb; MAX_KBD],
}

enum Out {
    Pending,
    /// All TDs done: number completed (a short packet ends the chain early).
    Done(usize),
    Err(u32),
}

fn rd(a: u64) -> u32 {
    // SAFETY: our own DMA pages, 4-byte aligned offsets.
    unsafe { mem_rd32(a) }
}

fn wr(a: u64, v: u32) {
    // SAFETY: as above.
    unsafe { mem_wr32(a, v) }
}

fn pow2_le(n: u32) -> u32 {
    let n = n.clamp(1, 128);
    1 << (31 - n.leading_zeros())
}

impl Uhci {
    fn r16(&self, r: u16) -> u16 {
        hal::io_rd16(self.io + r)
    }

    fn w16(&self, r: u16, v: u16) {
        hal::io_wr16(self.io + r, v)
    }

    fn qh(&self) -> u64 {
        self.misc + QH_OFF
    }

    fn td(&self, i: usize) -> u64 {
        self.pool + 16 * i as u64
    }

    fn ktd(&self, k: usize) -> u64 {
        self.misc + KTD_OFF + 16 * k as u64
    }

    fn port_reg(port: u8) -> u16 {
        PORTSC + 2 * (port as u16 - 1)
    }

    /// Write one TD; the control word (with Active) goes last.
    fn put_td(a: u64, link: u32, ctl: u32, token: u32, buf: u32) {
        wr(a + 12, buf);
        wr(a + 8, token);
        wr(a, link);
        hal::mb();
        wr(a + 4, ctl);
    }

    fn token(pid: u32, addr: u8, ep: u8, tog: bool, len: usize) -> u32 {
        let l = if len == 0 { 0x7FF } else { (len as u32 - 1) & 0x7FF };
        pid | (addr as u32) << 8 | (ep as u32 & 0xF) << 15 | (tog as u32) << 19 | l << 21
    }

    fn rebuild_frames(&self) {
        for i in 0..1024u32 {
            let mut e = self.qh() as u32 | LINK_Q;
            if self.kb[0].used && i % self.kb[0].period == 0 {
                e = self.ktd(0) as u32;
            } else if self.kb[1].used && i % self.kb[1].period == 0 {
                e = self.ktd(1) as u32;
            }
            wr(self.frame + 4 * i as u64, e);
        }
    }

    fn arm(&mut self, k: usize) {
        let kb = self.kb[k];
        let buf = self.misc + KBUF_OFF + 8 * k as u64;
        // SAFETY: 8 bytes inside our misc page.
        unsafe { (buf as *mut u64).write_volatile(0) };
        let a = self.ktd(k);
        let link = if k == 0 { self.ktd(1) as u32 } else { self.qh() as u32 | LINK_Q };
        let mut ctl = TD_ACTIVE | TD_CERR3 | TD_SPD;
        if kb.ls {
            ctl |= TD_LS;
        }
        Self::put_td(a, link, ctl, Self::token(PID_IN, kb.addr, kb.ep, kb.toggle, 8), buf as u32);
    }

    /// State of the first `n` TDs of the pool chain.
    fn state(&self, n: usize) -> Out {
        for i in 0..n {
            let a = self.td(i);
            let ctl = rd(a + 4);
            if ctl & TD_ACTIVE != 0 {
                return Out::Pending;
            }
            if ctl & TD_ERR != 0 {
                return Out::Err(ctl);
            }
            let tok = rd(a + 8);
            let maxlen = ((tok >> 21) + 1) & 0x7FF;
            let act = (ctl + 1) & 0x7FF;
            if tok & 0xFF == PID_IN && act < maxlen {
                return Out::Done(i + 1);
            }
        }
        Out::Done(n)
    }

    /// Hang the first `n` pool TDs under the QH and wait for them.
    fn exec(&mut self, n: usize, tmo: u64) -> Result<usize, XErr> {
        let (io, qh, pool) = (self.io, self.qh(), self.pool);
        hal::mb();
        wr(qh + 4, pool as u32);
        let mut res = Out::Pending;
        let done = hal::wait_event(tmo, || {
            let _ = hal::io_rd16(io + USBSTS); // (a model advances here)
            res = self.state(n);
            !matches!(res, Out::Pending)
        });
        wr(qh + 4, LINK_T);
        match res {
            Out::Done(c) if done => Ok(c),
            Out::Err(ctl) => {
                hal::delay_ms(2); // let the controller leave the TD
                Err(if ctl & TD_STALL != 0 { XErr::Stall } else { XErr::Fail(((ctl >> 16) & 0xFF) as u8) })
            }
            _ => {
                // Timeout: deactivate whatever is left.
                for i in 0..n {
                    let a = self.td(i);
                    wr(a + 4, rd(a + 4) & !TD_ACTIVE);
                }
                hal::delay_ms(2);
                Err(XErr::Timeout)
            }
        }
    }

    fn actlen(&self, i: usize) -> usize {
        ((rd(self.td(i) + 4) + 1) & 0x7FF) as usize
    }

    /// Build `n` chained TDs from `specs` (pid, toggle, buf, len).
    fn chain(&self, d: &UsbDev, ep: u8, specs: &[(u32, bool, u64, usize)]) {
        let n = specs.len();
        for (i, &(pid, tog, buf, len)) in specs.iter().enumerate() {
            let link = if i + 1 < n { self.td(i + 1) as u32 | LINK_VF } else { LINK_T };
            let mut ctl = TD_ACTIVE | TD_CERR3;
            if d.speed == SPEED_LOW {
                ctl |= TD_LS;
            }
            if pid == PID_IN {
                ctl |= TD_SPD;
            }
            Self::put_td(self.td(i), link, ctl, Self::token(pid, d.addr, ep, tog, len), buf as u32);
        }
    }
}

impl Hc for Uhci {
    fn kind(&self) -> &'static str {
        "UHCI"
    }

    fn num_ports(&self) -> u8 {
        self.ports
    }

    fn power_ports(&mut self) -> u64 {
        // No port power on UHCI; the global reset in `probe` already let the
        // devices settle.
        20
    }

    fn port_connected(&mut self, port: u8) -> bool {
        let r = Self::port_reg(port);
        let v = self.r16(r);
        // Clear the change bits; keep PED (writing it as 0 would disable).
        self.w16(r, (v & PS_PED) | (v & (PS_CSC | PS_PEC)));
        v & PS_CCS != 0
    }

    fn port_reset(&mut self, port: u8) -> Option<u8> {
        let r = Self::port_reg(port);
        let io = self.io;
        self.w16(r, PS_PR);
        hal::delay_ms(50);
        self.w16(r, 0);
        hal::wait_event(20, || hal::io_rd16(io + r) & PS_PR == 0);
        hal::delay_ms(2);
        self.w16(r, PS_PED | PS_CSC | PS_PEC);
        if !hal::wait_event(100, || hal::io_rd16(io + r) & PS_PED != 0) {
            return None;
        }
        hal::delay_ms(10); // reset recovery
        let v = self.r16(r);
        if v & PS_CCS == 0 || v & PS_PED == 0 {
            return None;
        }
        Some(if v & PS_LSDA != 0 { SPEED_LOW } else { SPEED_FULL })
    }

    fn control(&mut self, d: &UsbDev, setup: [u8; 8], buf: u64, tmo_ms: u64) -> Result<usize, XErr> {
        let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let dir_in = setup[0] & 0x80 != 0;
        let mps = (d.mps0 as usize).clamp(8, if d.speed == SPEED_LOW { 8 } else { 64 });
        let sbuf = self.misc + SETUP_OFF;
        for (i, b) in setup.iter().enumerate() {
            // SAFETY: 8 bytes inside our misc page.
            unsafe { ((sbuf + i as u64) as *mut u8).write_volatile(*b) };
        }
        let mut specs: alloc::vec::Vec<(u32, bool, u64, usize)> = alloc::vec::Vec::new();
        specs.push((PID_SETUP, false, sbuf, 8));
        let (mut off, mut tog) = (0usize, true);
        while off < len {
            let n = (len - off).min(mps);
            specs.push((if dir_in { PID_IN } else { PID_OUT }, tog, buf + off as u64, n));
            off += n;
            tog = !tog;
        }
        if specs.len() > POOL_TDS {
            return Err(XErr::Fail(0));
        }
        let n = specs.len();
        self.chain(d, 0, &specs);
        let done = self.exec(n, tmo_ms)?;
        let mut got = 0;
        if len > 0 {
            for i in 1..done {
                got += self.actlen(i);
            }
            if !dir_in {
                got = len;
            }
        }
        // Status stage: the opposite direction, zero length, DATA1.
        let st = if len > 0 && dir_in { PID_OUT } else { PID_IN };
        self.chain(d, 0, &[(st, true, 0, 0)]);
        self.exec(1, tmo_ms)?;
        Ok(got)
    }

    fn bulk(&mut self, d: &UsbDev, ep: u8, mps: u16, toggle: &mut bool, phys: u64, len: usize) -> Result<usize, XErr> {
        let dir_in = ep & 0x80 != 0;
        let pid = if dir_in { PID_IN } else { PID_OUT };
        let mps = (mps as usize).clamp(8, 64);
        let mut off = 0usize;
        let mut total = 0usize;
        loop {
            let mut specs: alloc::vec::Vec<(u32, bool, u64, usize)> = alloc::vec::Vec::new();
            let mut t = *toggle;
            let mut o = off;
            while specs.len() < POOL_TDS && (o < len || specs.is_empty()) {
                let n = (len - o).min(mps);
                specs.push((pid, t, phys + o as u64, n));
                o += n;
                t = !t;
            }
            let n = specs.len();
            self.chain(d, ep & 0xF, &specs);
            let done = self.exec(n, 5000)?;
            let mut bytes = 0;
            for i in 0..done {
                bytes += if dir_in { self.actlen(i) } else { specs[i].3 };
            }
            if done & 1 == 1 {
                *toggle = !*toggle;
            }
            total += bytes;
            off += bytes;
            if done < n || o >= len || (dir_in && bytes < specs.iter().map(|s| s.3).sum::<usize>()) {
                break;
            }
        }
        Ok(total)
    }

    fn int_start(&mut self, d: &UsbDev, ep: u8, _mps: u16, interval_ms: u8, cookie: usize) -> bool {
        let Some(k) = self.kb.iter().position(|k| !k.used) else { return false };
        self.kb[k] = Kb {
            used: true,
            addr: d.addr,
            ep: ep & 0xF,
            ls: d.speed == SPEED_LOW,
            toggle: false,
            cookie,
            period: pow2_le(interval_ms as u32),
            errs: 0,
        };
        self.arm(k);
        self.rebuild_frames();
        true
    }

    fn int_poll(&mut self, sink: &mut dyn FnMut(usize, &[u8; 8])) {
        let _ = self.r16(USBSTS); // (a model advances here)
        for k in 0..MAX_KBD {
            let kb = self.kb[k];
            if !kb.used {
                continue;
            }
            let a = self.ktd(k);
            let ctl = rd(a + 4);
            if ctl & TD_ACTIVE != 0 {
                continue;
            }
            if ctl & TD_ERR != 0 {
                self.kb[k].errs = kb.errs.saturating_add(1);
                if self.kb[k].errs >= 8 {
                    continue; // dead endpoint: stop re-arming
                }
            } else {
                self.kb[k].errs = 0;
                self.kb[k].toggle = !kb.toggle;
                let mut rep = [0u8; 8];
                let n = (((ctl + 1) & 0x7FF) as usize).min(8);
                let buf = self.misc + KBUF_OFF + 8 * k as u64;
                for (i, b) in rep.iter_mut().enumerate().take(n) {
                    // SAFETY: report area of our misc page.
                    *b = unsafe { ((buf + i as u64) as *const u8).read_volatile() };
                }
                sink(kb.cookie, &rep);
            }
            self.arm(k);
        }
    }

    fn forget(&mut self, addr: u8) {
        let mut hit = false;
        for k in 0..MAX_KBD {
            if self.kb[k].used && self.kb[k].addr == addr {
                let a = self.ktd(k);
                wr(a + 4, rd(a + 4) & !TD_ACTIVE);
                self.kb[k] = NOKB;
                hit = true;
            }
        }
        if hit {
            self.rebuild_frames();
            hal::delay_ms(2); // the controller may be inside the old TD
        }
    }
}

pub fn probe(d: &pci::PciDev) -> Option<Box<dyn Hc>> {
    let bar = d.bar(4)?;
    if !bar.io || bar.addr == 0 || bar.addr > 0xFFE0 {
        return None;
    }
    d.enable(pci::CMD_IO | pci::CMD_BUS_MASTER);
    // BIOS handoff: clear the SMI / legacy keyboard emulation enables and
    // the write-1-to-clear status bits.
    pci::cfg_write16(d.bus, d.dev, d.func, 0xC0, 0x8F00);
    let io = bar.addr as u16;

    // Stop, global reset (>= 10 ms), host controller reset.
    hal::io_wr16(io + USBCMD, 0);
    hal::delay_ms(2);
    hal::io_wr16(io + USBCMD, CMD_GRESET);
    hal::delay_ms(10);
    hal::io_wr16(io + USBCMD, 0);
    hal::delay_ms(2);
    hal::io_wr16(io + USBCMD, CMD_HCRESET);
    if !hal::wait_event(100, || hal::io_rd16(io + USBCMD) & CMD_HCRESET == 0) {
        return None;
    }
    pci::cfg_write16(d.bus, d.dev, d.func, 0xC0, 0x2000); // PIRQ on, SMIs off

    // Ports: bit 7 of PORTSC always reads 1.
    let mut ports = 0u8;
    for p in 0..MAX_PORTS {
        let v = hal::io_rd16(io + PORTSC + 2 * p);
        if v == 0xFFFF || v & PS_ALWAYS1 == 0 {
            break;
        }
        ports += 1;
    }
    if ports == 0 {
        return None;
    }

    let base = hal::dma_alloc(2 + POOL_TDS * 16 / hal::PAGE)?;
    let u = Uhci { io, ports, frame: base, misc: base + hal::PAGE as u64, pool: base + 2 * hal::PAGE as u64, kb: [NOKB; MAX_KBD] };
    // QH: no next queue, no elements.  Keyboard TDs: inactive, chained to
    // each other and then to the QH.
    wr(u.qh(), LINK_T);
    wr(u.qh() + 4, LINK_T);
    wr(u.ktd(0), u.ktd(1) as u32);
    wr(u.ktd(1), u.qh() as u32 | LINK_Q);
    u.rebuild_frames();

    hal::io_wr16(io + USBINTR, 0);
    hal::io_wr16(io + USBSTS, 0x3F);
    hal::io_wr16(io + FRNUM, 0);
    hal::io_wr32(io + FRBASEADD, base as u32);
    hal::io_wr8(io + SOFMOD, 0x40);
    hal::io_wr16(io + USBCMD, CMD_RS | CMD_CF | CMD_MAXP);
    if !hal::wait_event(100, || hal::io_rd16(io + USBSTS) & STS_HCH == 0) {
        return None;
    }
    Some(Box::new(u))
}
