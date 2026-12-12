// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// EHCI (USB 2.0) host controller driver, polling mode, for the generic
// classic-controller stack in hw/usbhc.rs.
//
// Only high speed devices are ours.  The controller is switched on with
// CONFIGFLAG=1 (all ports routed to EHCI); after a port reset, a port that
// did not come up enabled holds a low / full speed device, which belongs to
// the OHCI / UHCI companion: the port is handed over (PORT_OWNER) and
// reported through `handed_over()`.
//
// Schedules:
//   * async: one permanent reclamation head QH (H bit, halted overlay) and
//     one transfer QH linked behind it for the duration of a transfer, with
//     a qTD chain (control: SETUP / DATA / STATUS; bulk: up to 64 KiB, the
//     data toggle is carried by the qTDs).  After a transfer the QH is
//     unlinked and the async-advance doorbell rung before reuse.
//   * periodic: a 1024-entry frame list.  Every interrupt IN endpoint (HID
//     boot keyboard) is a QH with one 8-byte qTD; the QHs form one chain
//     that every frame entry points at, so they are polled every frame
//     (the device's bInterval is only a lower bound, NAKs cost nothing).
//
// All DMA structures are below 4 GiB (CTRLDSSEGMENT stays 0).

#![allow(dead_code)]

use alloc::boxed::Box;

use crate::hw::hal::{self, mem_rd32, mem_wr32};
use crate::hw::pci;
use crate::hw::usbhc::{Hc, UsbDev, SPEED_HIGH};
use crate::hw::xhci::XErr;
use crate::kprintln;

const CAP_HCS: u64 = 0x04;
const CAP_HCC: u64 = 0x08;

const OP_CMD: u64 = 0x00;
const OP_STS: u64 = 0x04;
const OP_INTR: u64 = 0x08;
const OP_CTRLDS: u64 = 0x10;
const OP_PERIODIC: u64 = 0x14;
const OP_ASYNC: u64 = 0x18;
const OP_CFG: u64 = 0x40;
const OP_PORT: u64 = 0x44;

const CMD_RS: u32 = 1 << 0;
const CMD_HCRST: u32 = 1 << 1;
const CMD_PSE: u32 = 1 << 4;
const CMD_ASE: u32 = 1 << 5;
const CMD_IAAD: u32 = 1 << 6;
const CMD_ITC8: u32 = 8 << 16;

const STS_HSE: u32 = 1 << 4;
const STS_IAA: u32 = 1 << 5;
const STS_HALT: u32 = 1 << 12;

const PORT_CCS: u32 = 1 << 0;
const PORT_CSC: u32 = 1 << 1;
const PORT_PED: u32 = 1 << 2;
const PORT_PEC: u32 = 1 << 3;
const PORT_OCC: u32 = 1 << 5;
const PORT_PR: u32 = 1 << 8;
const PORT_LS_K: u32 = 1 << 10; // line status 01b: low speed device
const PORT_LS: u32 = 3 << 10;
const PORT_PP: u32 = 1 << 12;
const PORT_OWNER: u32 = 1 << 13;
/// Bits worth writing back to PORTSC: the W1C change bits and PR must not
/// be echoed, PED written as 0 would disable the port.
const PORT_KEEP: u32 = PORT_PED | PORT_PP | PORT_OWNER;
const PORT_CHANGE: u32 = PORT_CSC | PORT_PEC | PORT_OCC;

const T: u32 = 1; // list terminate
const TYPE_QH: u32 = 1 << 1;

const PID_OUT: u32 = 0;
const PID_IN: u32 = 1;
const PID_SETUP: u32 = 2;

const MAX_INT: usize = 4;
const MAX_QTD: usize = 24;
const FRAMES: usize = 1024;

fn r(a: u64) -> u32 {
    // SAFETY: a is inside a DMA page we own.
    unsafe { mem_rd32(a) }
}

fn w(a: u64, v: u32) {
    // SAFETY: as above.
    unsafe { mem_wr32(a, v) }
}

#[derive(Clone, Copy)]
struct IntEp {
    used: bool,
    dead: bool,
    addr: u8,
    cookie: usize,
    /// QH at +0, qTD at +128, report buffer at +256.
    page: u64,
    toggle: bool,
    errs: u8,
}

const NO_INT: IntEp = IntEp { used: false, dead: false, addr: 0, cookie: 0, page: 0, toggle: false, errs: 0 };

struct Ehci {
    op: u64,
    nports: u8,
    ppc: bool,
    /// Async page: head QH +0, transfer QH +128, SETUP bytes +256, qTDs +384.
    pg: u64,
    /// Periodic frame list (one page, 1024 entries).
    plist: u64,
    /// First QH of the interrupt chain (0 = none).
    int_head: u64,
    ints: [IntEp; MAX_INT],
    handed: bool,
}

impl Ehci {
    fn head(&self) -> u64 {
        self.pg
    }
    fn xfer(&self) -> u64 {
        self.pg + 128
    }
    fn setup_buf(&self) -> u64 {
        self.pg + 256
    }
    fn qtd(&self, i: usize) -> u64 {
        self.pg + 384 + 64 * i as u64
    }
    fn portsc(&self, port: u8) -> u64 {
        self.op + OP_PORT + 4 * (port as u64 - 1)
    }

    fn qtd_set(&self, a: u64, next: u32, alt: u32, pid: u32, len: usize, dt: bool, ioc: bool, buf: u64) {
        w(a, next);
        w(a + 4, alt);
        w(a + 8, 0x80 | pid << 8 | 3 << 10 | (ioc as u32) << 15 | (len as u32) << 16 | (dt as u32) << 31);
        for k in 0..5u64 {
            let p = if k == 0 { buf } else { (buf & !0xFFF) + 4096 * k };
            w(a + 12 + 4 * k, p as u32);
        }
    }

    /// Poll the qTDs of the chain: Some(Ok) done (all inactive, or a short
    /// packet ended a bulk IN), Some(Err(status)) halted, None still running.
    fn scan(&self, n: usize, short_ends: bool) -> Option<Result<(), u32>> {
        for i in 0..n {
            let tok = r(self.qtd(i) + 8);
            let st = tok & 0xFF;
            if st & 0x40 != 0 {
                return Some(Err(st));
            }
            if st & 0x80 != 0 {
                return None;
            }
            if short_ends && (tok >> 16) & 0x7FFF != 0 {
                return Some(Ok(()));
            }
        }
        Some(Ok(()))
    }

    fn err_code(st: u32) -> XErr {
        if st & 0x38 != 0 {
            XErr::Fail(st as u8)
        } else {
            XErr::Stall
        }
    }

    /// Run the qTD chain `0..n` on the transfer QH and wait for it.
    fn run(&mut self, addr: u8, epn: u8, mps: u16, n: usize, tmo: u64, short_ends: bool) -> Result<(), XErr> {
        let q = self.xfer();
        w(q, self.head() as u32 | TYPE_QH);
        w(q + 4, addr as u32 | (epn as u32) << 8 | 2 << 12 | 1 << 14 | (mps as u32) << 16);
        w(q + 8, 1 << 30);
        w(q + 12, 0);
        w(q + 16, self.qtd(0) as u32);
        w(q + 20, T);
        w(q + 24, 0);
        for k in 0..5 {
            w(q + 28 + 4 * k, 0);
        }
        hal::mb();
        w(self.head(), q as u32 | TYPE_QH); // link in

        let op = self.op;
        let mut res = None;
        hal::wait_event(tmo, || {
            let sts = hal::rd32(op + OP_STS);
            if sts & STS_HSE != 0 {
                res = Some(Err(0x08));
                return true;
            }
            res = self.scan(n, short_ends);
            res.is_some()
        });

        // Unlink and make sure the controller let go of the QH.
        w(self.head(), self.head() as u32 | TYPE_QH);
        hal::mb();
        hal::wr32(op + OP_CMD, hal::rd32(op + OP_CMD) | CMD_IAAD);
        let _ = hal::wait_event(100, || hal::rd32(op + OP_STS) & STS_IAA != 0);
        hal::wr32(op + OP_STS, STS_IAA);

        match res {
            Some(Ok(())) => Ok(()),
            Some(Err(st)) => Err(Self::err_code(st)),
            None => Err(XErr::Timeout),
        }
    }

    fn remaining(&self, i: usize) -> usize {
        ((r(self.qtd(i) + 8) >> 16) & 0x7FFF) as usize
    }

    /// (Re-)arm interrupt endpoint `i`: one 8-byte IN qTD on its QH.
    fn arm(&self, i: usize) {
        let e = &self.ints[i];
        let (qh, qtd, buf) = (e.page, e.page + 128, e.page + 256);
        self.qtd_set(qtd, T, T, PID_IN, 8, e.toggle, false, buf);
        hal::mb();
        w(qh + 16, qtd as u32);
        w(qh + 20, T);
        w(qh + 24, 0);
    }

    fn set_frames(&self, v: u32) {
        for i in 0..FRAMES as u64 {
            w(self.plist + 4 * i, v);
        }
    }
}

impl Hc for Ehci {
    fn kind(&self) -> &'static str {
        "EHCI"
    }

    fn num_ports(&self) -> u8 {
        self.nports
    }

    fn power_ports(&mut self) -> u64 {
        let mut powered = false;
        for p in 1..=self.nports {
            let ps = self.portsc(p);
            let v = hal::rd32(ps);
            if v & PORT_PP == 0 {
                hal::wr32(ps, (v & PORT_KEEP) | PORT_PP);
                powered = true;
            }
        }
        if powered {
            100
        } else {
            0
        }
    }

    fn port_connected(&mut self, port: u8) -> bool {
        let ps = self.portsc(port);
        let v = hal::rd32(ps);
        if v & PORT_CHANGE != 0 {
            hal::wr32(ps, (v & PORT_KEEP) | (v & PORT_CHANGE));
        }
        v & PORT_OWNER == 0 && v & PORT_CCS != 0
    }

    fn port_reset(&mut self, port: u8) -> Option<u8> {
        let ps = self.portsc(port);
        let v = hal::rd32(ps);
        if v & PORT_CCS == 0 || v & PORT_OWNER != 0 {
            return None;
        }
        let release = |s: &mut Ehci| {
            let v = hal::rd32(ps);
            hal::wr32(ps, (v & PORT_KEEP) | PORT_OWNER);
            s.handed = true;
        };
        // Low speed device (K state, not enabled): not ours, no reset needed.
        if v & PORT_LS == PORT_LS_K && v & PORT_PED == 0 {
            release(self);
            return None;
        }
        hal::wr32(ps, (v & PORT_KEEP & !PORT_PED) | PORT_PR | PORT_PP);
        hal::delay_ms(50);
        let v = hal::rd32(ps);
        hal::wr32(ps, v & PORT_KEEP & !PORT_PED & !PORT_PR);
        if !hal::wait_event(20, || hal::rd32(ps) & PORT_PR == 0) {
            return None;
        }
        hal::delay_ms(10); // reset recovery
        let v = hal::rd32(ps);
        hal::wr32(ps, (v & PORT_KEEP) | (v & PORT_CHANGE));
        if v & PORT_CCS == 0 {
            return None;
        }
        if v & PORT_PED == 0 {
            // Full speed device: the companion controller's.
            release(self);
            return None;
        }
        Some(SPEED_HIGH)
    }

    fn handed_over(&mut self) -> bool {
        core::mem::replace(&mut self.handed, false)
    }

    fn control(&mut self, d: &UsbDev, setup: [u8; 8], buf: u64, tmo_ms: u64) -> Result<usize, XErr> {
        let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        if len > 4096 {
            return Err(XErr::Fail(0));
        }
        let dir_in = setup[0] & 0x80 != 0;
        let s = self.setup_buf();
        w(s, u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]));
        w(s + 4, u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]));
        let (q0, q1, q2) = (self.qtd(0), self.qtd(1), self.qtd(2));
        let n;
        if len > 0 {
            let pid = if dir_in { PID_IN } else { PID_OUT };
            self.qtd_set(q0, q1 as u32, T, PID_SETUP, 8, false, false, s);
            // A short IN data stage skips to the status stage.
            self.qtd_set(q1, q2 as u32, q2 as u32, pid, len, true, false, buf);
            let spid = if dir_in { PID_OUT } else { PID_IN };
            self.qtd_set(q2, T, T, spid, 0, true, true, 0);
            n = 3;
        } else {
            self.qtd_set(q0, q1 as u32, T, PID_SETUP, 8, false, false, s);
            self.qtd_set(q1, T, T, PID_IN, 0, true, true, 0);
            n = 2;
        }
        self.run(d.addr, 0, d.mps0, n, tmo_ms, false)?;
        Ok(if len > 0 { len - self.remaining(1).min(len) } else { 0 })
    }

    fn bulk(&mut self, d: &UsbDev, ep: u8, mps: u16, toggle: &mut bool, phys: u64, len: usize) -> Result<usize, XErr> {
        if len > 65536 {
            return Err(XErr::Fail(0));
        }
        let pid = if ep & 0x80 != 0 { PID_IN } else { PID_OUT };
        let mps = (mps as usize).max(8);
        // Split into qTDs of at most five pages; all but the last a multiple
        // of the packet size.
        let mut plan = [(0u64, 0usize); MAX_QTD];
        let (mut a, mut rem, mut n) = (phys, len, 0);
        loop {
            let mut c = rem.min(5 * 4096 - (a as usize & 0xFFF));
            if c < rem {
                c -= c % mps;
            }
            if n >= MAX_QTD {
                return Err(XErr::Fail(0));
            }
            plan[n] = (a, c);
            n += 1;
            a += c as u64;
            rem -= c;
            if rem == 0 {
                break;
            }
        }
        let first_toggle = *toggle;
        let mut dt = first_toggle;
        for i in 0..n {
            let (pa, c) = plan[i];
            let last = i == n - 1;
            let next = if last { T } else { self.qtd(i + 1) as u32 };
            self.qtd_set(self.qtd(i), next, T, pid, c, dt, last, pa);
            if c.div_ceil(mps).max(1) & 1 == 1 {
                dt = !dt;
            }
        }
        self.run(d.addr, ep & 0xF, mps as u16, n, 5000, pid == PID_IN)?;
        let mut moved = 0;
        for i in 0..n {
            let rem = self.remaining(i);
            moved += plan[i].1 - rem.min(plan[i].1);
            if rem > 0 {
                break;
            }
        }
        let packets = moved.div_ceil(mps).max(1);
        *toggle = first_toggle ^ (packets & 1 == 1);
        Ok(moved)
    }

    fn int_start(&mut self, d: &UsbDev, ep: u8, mps: u16, _interval_ms: u8, cookie: usize) -> bool {
        let Some(i) = self.ints.iter().position(|e| !e.used) else { return false };
        let Some(page) = hal::dma_alloc(1) else { return false };
        let qh = page;
        let link = if self.int_head != 0 { self.int_head as u32 | TYPE_QH } else { T };
        w(qh, link);
        w(qh + 4, d.addr as u32 | ((ep & 0xF) as u32) << 8 | 2 << 12 | 1 << 14 | (mps.max(8) as u32) << 16);
        w(qh + 8, 0x01 | 1 << 30); // S-mask: microframe 0, Mult 1
        self.ints[i] = IntEp { used: true, dead: false, addr: d.addr, cookie, page, toggle: false, errs: 0 };
        self.arm(i);
        hal::mb();
        self.int_head = qh;
        self.set_frames(qh as u32 | TYPE_QH);
        true
    }

    fn int_poll(&mut self, sink: &mut dyn FnMut(usize, &[u8; 8])) {
        for i in 0..MAX_INT {
            let e = self.ints[i];
            if !e.used || e.dead {
                continue;
            }
            let tok = r(e.page + 128 + 8);
            let st = tok & 0xFF;
            if st & 0x80 != 0 {
                continue; // still waiting for the device
            }
            if st & 0x78 != 0 {
                // Halted / error: retry a few times, then give the endpoint up.
                let e = &mut self.ints[i];
                e.errs += 1;
                if e.errs >= 8 {
                    e.dead = true;
                    continue;
                }
                self.arm(i);
                continue;
            }
            let got = 8usize.saturating_sub(((tok >> 16) & 0x7FFF) as usize);
            if got > 0 {
                let mut rep = [0u8; 8];
                for (k, b) in rep.iter_mut().enumerate().take(got) {
                    // SAFETY: report buffer inside the endpoint page.
                    *b = unsafe { ((e.page + 256 + k as u64) as *const u8).read_volatile() };
                }
                sink(e.cookie, &rep);
            }
            let e = &mut self.ints[i];
            e.toggle = !e.toggle;
            e.errs = 0;
            self.arm(i);
        }
    }

    fn forget(&mut self, addr: u8) {
        for i in 0..MAX_INT {
            let e = self.ints[i];
            if !e.used || e.addr != addr {
                continue;
            }
            let qh = e.page;
            let next = r(qh);
            if self.int_head == qh {
                if next & T != 0 {
                    self.int_head = 0;
                    self.set_frames(T);
                } else {
                    self.int_head = (next & !0x1F) as u64;
                    self.set_frames(next);
                }
            } else {
                let mut p = self.int_head;
                while p != 0 {
                    let n = r(p);
                    if n & T != 0 {
                        break;
                    }
                    if (n & !0x1F) as u64 == qh {
                        w(p, next);
                        break;
                    }
                    p = (n & !0x1F) as u64;
                }
            }
            hal::delay_ms(2); // the controller may still be walking the old chain
            hal::dma_free(e.page, 1);
            self.ints[i] = NO_INT;
        }
    }
}

/// BIOS -> OS ownership through the EHCI Extended Capabilities in PCI config.
fn bios_handoff(d: &pci::PciDev, hcc: u32) {
    let (b, dv, f) = (d.bus, d.dev, d.func);
    let mut off = ((hcc >> 8) & 0xFF) as u8;
    for _ in 0..32 {
        if off < 0x40 {
            break;
        }
        let cap = pci::cfg_read32(b, dv, f, off);
        if cap & 0xFF == 1 {
            if cap & (1 << 16) != 0 {
                pci::cfg_write32(b, dv, f, off, cap | 1 << 24);
                if !hal::wait_event(500, || pci::cfg_read32(b, dv, f, off) & (1 << 16) == 0) {
                    // The firmware did not let go: take it.
                    pci::cfg_write32(b, dv, f, off, (cap & !(1 << 16)) | 1 << 24);
                }
            }
            pci::cfg_write32(b, dv, f, off + 4, 0xE000_0000); // SMIs off, status cleared
            break;
        }
        off = ((cap >> 8) & 0xFF) as u8;
    }
}

pub fn probe(d: &pci::PciDev) -> Option<Box<dyn Hc>> {
    let bar = d.bar(0)?;
    if bar.io || bar.size < 0x40 {
        return None;
    }
    d.enable(pci::CMD_MEM | pci::CMD_BUS_MASTER | pci::CMD_INTX_DISABLE);
    let cap = hal::map_bar(bar.addr, bar.size.min(0x1000))?;
    let lenver = hal::rd32(cap);
    if lenver == u32::MAX {
        return None;
    }
    let op = cap + (lenver & 0xFF) as u64;
    let hcs = hal::rd32(cap + CAP_HCS);
    let hcc = hal::rd32(cap + CAP_HCC);
    let nports = (hcs & 0xF) as u8;
    if nports == 0 {
        return None;
    }

    bios_handoff(d, hcc);

    // Stop, reset.
    let cmd = hal::rd32(op + OP_CMD);
    hal::wr32(op + OP_CMD, cmd & !(CMD_RS | CMD_ASE | CMD_PSE));
    hal::wait_event(100, || hal::rd32(op + OP_STS) & STS_HALT != 0);
    hal::wr32(op + OP_CMD, CMD_HCRST);
    if !hal::wait_event(250, || hal::rd32(op + OP_CMD) & CMD_HCRST == 0) {
        kprintln!("ehci: {:02x}:{:02x}.{} reset timeout", d.bus, d.dev, d.func);
        return None;
    }

    let (pg, plist) = (hal::dma_alloc(1)?, hal::dma_alloc(1)?);
    let mut e = Ehci { op, nports, ppc: hs_ppc(hcs), pg, plist, int_head: 0, ints: [NO_INT; MAX_INT], handed: false };
    // Reclamation head: H bit, halted overlay, links to itself.
    let h = e.head();
    w(h, h as u32 | TYPE_QH);
    w(h + 4, 1 << 15 | 2 << 12 | 64 << 16);
    w(h + 8, 1 << 30);
    w(h + 20, T);
    w(h + 24, 0x40);
    e.set_frames(T);

    if hcc & 1 != 0 {
        hal::wr32(op + OP_CTRLDS, 0);
    }
    hal::wr32(op + OP_INTR, 0);
    hal::wr32(op + OP_PERIODIC, plist as u32);
    hal::wr32(op + OP_ASYNC, h as u32);
    hal::wr32(op + OP_STS, 0x3F);
    hal::wr32(op + OP_CMD, CMD_RS | CMD_ASE | CMD_PSE | CMD_ITC8);
    hal::wr32(op + OP_CFG, 1); // route every port to EHCI
    if !hal::wait_event(100, || hal::rd32(op + OP_STS) & STS_HALT == 0) {
        kprintln!("ehci: {:02x}:{:02x}.{} failed to start", d.bus, d.dev, d.func);
        return None;
    }
    Some(Box::new(e))
}

fn hs_ppc(hcs: u32) -> bool {
    hcs & (1 << 4) != 0
}
