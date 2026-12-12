// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// OHCI (USB 1.1) host controller driver, polling mode, behind the `Hc` trait
// of usbhc.rs.
//
// Layout: one HCCA page and one "pool" page of 16-byte slots holding the
// endpoint descriptors (EDs) and transfer descriptors (TDs):
//
//   ED 0        control          (control list)
//   ED 1 / 2    bulk IN / OUT    (bulk list, IN -> OUT)
//   ED 3..6     interrupt IN     (chained, every HCCA interrupt entry points
//                                 at ED 3; unused ones are skipped)
//   TD 8..16    interrupt TD pairs (active + dummy, swapped on every report)
//   TD 18/19/20 fixed dummy tails of the control / bulk IN / bulk OUT EDs
//   TD 24..     TDs of the transfer in flight (transfers are synchronous)
//
// Control / bulk transfers: the ED is empty (head == tail == its dummy), the
// TD chain ends at the dummy, so queuing is one write of HeadP.  The first TD
// carries an explicit data toggle, the others use the ED's carry; the carry
// is read back to keep the caller's toggle.  Completion = the TDs' condition
// codes in memory (the done queue and interrupts are never used).  Nothing
// here waits unbounded.

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::hw::hal::{self, mem_rd32, mem_wr32};
use crate::hw::pci;
use crate::hw::usbhc::{Hc, UsbDev, SPEED_FULL, SPEED_LOW};
use crate::hw::xhci::XErr;
use crate::kprintln;

// Registers.
const REV: u64 = 0x00;
const CONTROL: u64 = 0x04;
const CMDSTATUS: u64 = 0x08;
const INTSTATUS: u64 = 0x0C;
const INTDISABLE: u64 = 0x14;
const HCCA: u64 = 0x18;
const CTRL_HEAD: u64 = 0x20;
const CTRL_CUR: u64 = 0x24;
const BULK_HEAD: u64 = 0x28;
const BULK_CUR: u64 = 0x2C;
const FMINTERVAL: u64 = 0x34;
const PERIODIC_START: u64 = 0x40;
const LS_THRESHOLD: u64 = 0x44;
const RH_DESCA: u64 = 0x48;
const RH_STATUS: u64 = 0x50;
const RH_PORT: u64 = 0x54;

const CTL_PLE: u32 = 1 << 2;
const CTL_CLE: u32 = 1 << 4;
const CTL_BLE: u32 = 1 << 5;
const CTL_IR: u32 = 1 << 8;
const CTL_OPERATIONAL: u32 = 2 << 6;
const CMD_HCR: u32 = 1 << 0;
const CMD_CLF: u32 = 1 << 1;
const CMD_BLF: u32 = 1 << 2;
const CMD_OCR: u32 = 1 << 3;

const PS_CCS: u32 = 1 << 0;
const PS_PES: u32 = 1 << 1;
const PS_PRS: u32 = 1 << 4;
const PS_PPS: u32 = 1 << 8;
const PS_LSDA: u32 = 1 << 9;
const PS_PRSC: u32 = 1 << 20;
/// CSC, PESC, PSSC, OCIC, PRSC: write 1 to clear.
const PS_CHANGES: u32 = 0x001F_0000;

// ED dword 0.
const ED_SKIP: u32 = 1 << 14;
const ED_LOW: u32 = 1 << 13;

// Pool slots.
const ED_CTRL: usize = 0;
const ED_BIN: usize = 1;
const ED_BOUT: usize = 2;
const ED_INT0: usize = 3;
const NINT: usize = 4;
const TD_INT0: usize = 8;
const TD_DUMMY_CTRL: usize = 18;
const TD_DUMMY_BIN: usize = 19;
const TD_DUMMY_BOUT: usize = 20;
const TD_XFER: usize = 24;
const MAX_XFER_TDS: usize = 64;
const SETUP_OFF: u64 = 256 * 16 - 64; // 8-byte setup packet, near the end of the pool
const REPORT_OFF: u64 = 256 * 16 - 32; // 4 x 8-byte keyboard reports
const CC_NOT_ACCESSED: u32 = 0xF;

const BULK_TMO_MS: u64 = 5000;

#[derive(Clone, Copy)]
struct IntSlot {
    used: bool,
    dead: bool,
    addr: u8,
    cookie: usize,
    /// Pool slot of the TD the controller is working on / of the dummy.
    act: usize,
    dummy: usize,
    errs: u8,
}

const NO_INT: IntSlot = IntSlot { used: false, dead: false, addr: 0, cookie: 0, act: 0, dummy: 0, errs: 0 };

struct TdSpec {
    dp: u32,
    /// 0 = toggle from the ED carry, 2 / 3 = DATA0 / DATA1.
    t: u32,
    r: bool,
    buf: u64,
    len: usize,
}

enum Scan {
    Pending,
    Done,
    /// Short packet at TD i while more TDs are queued behind it.
    Short(usize),
    Err(u8),
}

pub struct Ohci {
    base: u64,
    pool: u64,
    hcca: u64,
    nports: u8,
    /// Last ED dword 0 (without the skip bit) written for ED 0..=2.
    cfg: [u32; 3],
    ints: [IntSlot; NINT],
}

// ------------------------------------------------------------------- probe

pub fn probe(d: &pci::PciDev) -> Option<Box<dyn Hc>> {
    let bar = d.bar(0)?;
    if bar.io || bar.size < 0x100 {
        return None;
    }
    d.enable(pci::CMD_MEM | pci::CMD_BUS_MASTER);
    let base = hal::map_bar(bar.addr, bar.size.min(0x1000))?;
    if hal::rd32(base + REV) & 0xFF != 0x10 {
        return None;
    }

    // BIOS / SMM -> OS ownership.
    if hal::rd32(base + CONTROL) & CTL_IR != 0 {
        hal::wr32(base + CMDSTATUS, CMD_OCR);
        if !hal::wait_event(500, || hal::rd32(base + CONTROL) & CTL_IR == 0) {
            kprintln!("ohci: firmware did not release the controller, taking it");
        }
    }
    let fi_old = hal::rd32(base + FMINTERVAL);
    let mut fi = fi_old & 0x3FFF;
    if fi < 0x2000 {
        fi = 0x2EDF; // 11999 bit times: nominal 1 ms
    }

    hal::wr32(base + INTDISABLE, 0xC000_007F); // no interrupts, ever
    hal::wr32(base + CMDSTATUS, CMD_HCR);
    if !hal::wait_event(100, || hal::rd32(base + CMDSTATUS) & CMD_HCR == 0) {
        kprintln!("ohci: {:02x}:{:02x}.{} reset timed out", d.bus, d.dev, d.func);
        return None;
    }
    // From here the controller is in USBSUSPEND: it must be operational within 2 ms.

    let hcca = hal::dma_alloc(1)?;
    let pool = hal::dma_alloc(1)?;
    let mut o = Ohci { base, pool, hcca, nports: 0, cfg: [0; 3], ints: [NO_INT; NINT] };
    o.init_pool();

    hal::wr32(base + HCCA, hcca as u32);
    hal::wr32(base + CTRL_HEAD, o.ed(ED_CTRL) as u32);
    hal::wr32(base + CTRL_CUR, 0);
    hal::wr32(base + BULK_HEAD, o.ed(ED_BIN) as u32);
    hal::wr32(base + BULK_CUR, 0);
    let fit = ((hal::rd32(base + FMINTERVAL) >> 31) ^ 1) & 1;
    let fslp = ((fi - 210) * 6 / 7) & 0x7FFF;
    hal::wr32(base + FMINTERVAL, fit << 31 | fslp << 16 | fi);
    hal::wr32(base + PERIODIC_START, fi * 9 / 10);
    hal::wr32(base + LS_THRESHOLD, 0x628);
    hal::wr32(base + INTSTATUS, 0x7F);
    hal::wr32(base + CONTROL, 3 | CTL_PLE | CTL_CLE | CTL_BLE | CTL_OPERATIONAL);

    let a = hal::rd32(base + RH_DESCA);
    o.nports = ((a & 0xFF) as u8).clamp(1, 15);
    Some(Box::new(o))
}

// ----------------------------------------------------------------- helpers

impl Ohci {
    fn ed(&self, i: usize) -> u64 {
        self.pool + 16 * i as u64
    }

    fn td(&self, i: usize) -> u64 {
        self.pool + 16 * i as u64
    }

    fn rd(&self, a: u64) -> u32 {
        // SAFETY: a is inside the pool or HCCA page we own.
        unsafe { mem_rd32(a) }
    }

    fn wr(&self, a: u64, v: u32) {
        // SAFETY: as above.
        unsafe { mem_wr32(a, v) }
    }

    fn port(&self, p: u8) -> u64 {
        self.base + RH_PORT + 4 * (p as u64 - 1)
    }

    fn init_pool(&mut self) {
        // Every ED starts skipped and empty (head == tail == its dummy TD).
        let dummies = [(ED_CTRL, TD_DUMMY_CTRL), (ED_BIN, TD_DUMMY_BIN), (ED_BOUT, TD_DUMMY_BOUT)];
        for (e, t) in dummies {
            let ed = self.ed(e);
            self.wr(ed, ED_SKIP);
            self.wr(ed + 4, self.td(t) as u32);
            self.wr(ed + 8, self.td(t) as u32);
        }
        self.wr(self.ed(ED_BIN) + 12, self.ed(ED_BOUT) as u32); // bulk list: IN -> OUT
        for s in 0..NINT {
            let ed = self.ed(ED_INT0 + s);
            let dummy = self.td(TD_INT0 + 2 * s + 1);
            self.wr(ed, ED_SKIP);
            self.wr(ed + 4, dummy as u32);
            self.wr(ed + 8, dummy as u32);
            let next = if s + 1 < NINT { self.ed(ED_INT0 + s + 1) as u32 } else { 0 };
            self.wr(ed + 12, next);
        }
        for i in 0..32 {
            self.wr(self.hcca + 4 * i, self.ed(ED_INT0) as u32);
        }
        hal::mb();
    }

    /// Condition codes of the queued TDs: how far did the controller get?
    fn scan(&self, specs: &[TdSpec], short_stop: bool) -> (Vec<usize>, Scan) {
        let n = specs.len();
        let mut got = alloc::vec![0usize; n];
        for (i, s) in specs.iter().enumerate() {
            let td = self.td(TD_XFER + i);
            let cc = self.rd(td) >> 28;
            if cc >= 0xE {
                return (got, Scan::Pending);
            }
            if cc != 0 {
                return (got, Scan::Err(cc as u8));
            }
            let (cbp, be) = (self.rd(td + 4) as u64, self.rd(td + 12) as u64);
            let rem = if cbp == 0 { 0 } else { (be + 1).saturating_sub(cbp) as usize };
            got[i] = s.len - rem.min(s.len);
            if rem > 0 && short_stop && i + 1 < n {
                return (got, Scan::Short(i));
            }
        }
        (got, Scan::Done)
    }

    /// Run a TD chain on ED `e` and wait for it.  Returns the bytes moved by
    /// each TD; `carry` gets the data toggle after the last packet.
    fn submit(
        &mut self,
        e: usize,
        wanted: u32,
        dummy: usize,
        list_bit: u32,
        specs: &[TdSpec],
        short_stop: bool,
        tmo: u64,
        carry: &mut bool,
    ) -> Result<Vec<usize>, XErr> {
        let n = specs.len();
        if n == 0 || n > MAX_XFER_TDS {
            return Err(XErr::Fail(0));
        }
        let ed = self.ed(e);
        let dummy_addr = self.td(dummy);
        for (i, s) in specs.iter().enumerate() {
            let td = self.td(TD_XFER + i);
            let next = if i + 1 < n { self.td(TD_XFER + i + 1) } else { dummy_addr };
            let (cbp, be) = if s.len == 0 { (0, 0) } else { (s.buf as u32, (s.buf + s.len as u64 - 1) as u32) };
            self.wr(td, CC_NOT_ACCESSED << 28 | s.t << 24 | 7 << 21 | s.dp << 19 | (s.r as u32) << 18);
            self.wr(td + 4, cbp);
            self.wr(td + 8, next as u32);
            self.wr(td + 12, be);
        }
        hal::mb();
        let slot = e.min(2);
        if self.cfg[slot] != wanted {
            self.wr(ed, wanted | ED_SKIP); // the ED is empty: skipping it costs nothing
            self.cfg[slot] = wanted;
            hal::mb();
        }
        self.wr(ed + 8, self.td(TD_XFER) as u32); // HeadP: queue the chain
        hal::mb();
        self.wr(ed, wanted); // clears skip
        hal::mb();
        hal::wr32(self.base + CMDSTATUS, list_bit);

        let mut st = (Vec::new(), Scan::Pending);
        let finished = hal::wait_event(tmo, || {
            st = self.scan(specs, short_stop);
            !matches!(st.1, Scan::Pending)
        });
        hal::wr32(self.base + INTSTATUS, 0x7F);
        if !finished {
            self.unlink(ed, wanted, dummy_addr);
            return Err(XErr::Timeout);
        }
        let head = self.rd(ed + 8);
        *carry = head & 2 != 0;
        match st.1 {
            Scan::Done => Ok(st.0),
            Scan::Short(_) => {
                // The controller goes on with the TDs behind the short packet
                // (and would wait for data forever): cut the chain.
                self.unlink(ed, wanted, dummy_addr);
                Ok(st.0)
            }
            Scan::Err(cc) => {
                self.wr(ed + 8, dummy_addr as u32); // clears the halt bit
                hal::mb();
                Err(if cc == 4 { XErr::Stall } else { XErr::Fail(cc) })
            }
            Scan::Pending => Err(XErr::Timeout),
        }
    }

    /// Take a running ED out of service and make it empty again.
    fn unlink(&mut self, ed: u64, wanted: u32, dummy_addr: u64) {
        self.wr(ed, wanted | ED_SKIP);
        hal::mb();
        hal::delay_ms(2); // let the controller get off the ED
        self.wr(ed + 8, dummy_addr as u32);
        hal::mb();
        self.wr(ed, wanted);
    }
}

// ---------------------------------------------------------------- Hc trait

impl Hc for Ohci {
    fn kind(&self) -> &'static str {
        "OHCI"
    }

    fn num_ports(&self) -> u8 {
        self.nports
    }

    fn power_ports(&mut self) -> u64 {
        let a = hal::rd32(self.base + RH_DESCA);
        if a & (1 << 9) != 0 {
            return 0; // no power switching: always powered
        }
        let mut need = false;
        for p in 1..=self.nports {
            need |= hal::rd32(self.port(p)) & PS_PPS == 0;
        }
        if !need {
            return 0;
        }
        hal::wr32(self.base + RH_STATUS, 1 << 16); // SetGlobalPower
        for p in 1..=self.nports {
            hal::wr32(self.port(p), PS_PPS);
        }
        ((a >> 24) as u64) * 2 + 50
    }

    fn port_connected(&mut self, port: u8) -> bool {
        let st = hal::rd32(self.port(port));
        if st & PS_CHANGES != 0 {
            hal::wr32(self.port(port), st & PS_CHANGES);
        }
        st & PS_CCS != 0
    }

    fn port_reset(&mut self, port: u8) -> Option<u8> {
        let ps = self.port(port);
        if hal::rd32(ps) & PS_CCS == 0 {
            return None;
        }
        hal::wr32(ps, PS_PRS);
        if !hal::wait_event(150, || hal::rd32(ps) & PS_PRSC != 0) {
            return None;
        }
        hal::wr32(ps, PS_CHANGES); // acknowledge PRSC and friends
        hal::delay_ms(10); // reset recovery
        let mut st = hal::rd32(ps);
        if st & PS_PES == 0 && st & PS_CCS != 0 {
            hal::wr32(ps, PS_PES); // SetPortEnable
            st = hal::rd32(ps);
        }
        if st & PS_CCS == 0 || st & PS_PES == 0 {
            return None;
        }
        Some(if st & PS_LSDA != 0 { SPEED_LOW } else { SPEED_FULL })
    }

    fn control(&mut self, d: &UsbDev, setup: [u8; 8], buf: u64, tmo_ms: u64) -> Result<usize, XErr> {
        let len = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let dev_in = setup[0] & 0x80 != 0;
        if len > 4096 {
            return Err(XErr::Fail(0));
        }
        let sp = self.pool + SETUP_OFF;
        for (i, b) in setup.iter().enumerate() {
            // SAFETY: inside the pool page.
            unsafe { ((sp + i as u64) as *mut u8).write_volatile(*b) };
        }
        let s = if d.speed == SPEED_LOW { ED_LOW } else { 0 };
        let wanted = d.addr as u32 | s | (d.mps0 as u32) << 16; // EN 0, D from the TDs
        let mut specs = alloc::vec![TdSpec { dp: 0, t: 2, r: false, buf: sp, len: 8 }];
        if len > 0 {
            specs.push(TdSpec { dp: if dev_in { 2 } else { 1 }, t: 3, r: dev_in, buf, len });
        }
        specs.push(TdSpec { dp: if len > 0 && !dev_in { 2 } else { 1 }, t: 3, r: false, buf: 0, len: 0 });
        let mut carry = false;
        let got = self.submit(ED_CTRL, wanted, TD_DUMMY_CTRL, CMD_CLF, &specs, false, tmo_ms, &mut carry)?;
        Ok(if len > 0 { got[1] } else { 0 })
    }

    fn bulk(&mut self, d: &UsbDev, ep: u8, mps: u16, toggle: &mut bool, phys: u64, len: usize) -> Result<usize, XErr> {
        let dir_in = ep & 0x80 != 0;
        let s = if d.speed == SPEED_LOW { ED_LOW } else { 0 };
        let dir = if dir_in { 2 } else { 1 };
        let wanted = d.addr as u32 | ((ep & 0xF) as u32) << 7 | dir << 11 | s | (mps as u32) << 16;
        let (e, dummy) = if dir_in { (ED_BIN, TD_DUMMY_BIN) } else { (ED_BOUT, TD_DUMMY_BOUT) };
        let mut specs: Vec<TdSpec> = Vec::new();
        let (mut a, mut rem) = (phys, len);
        loop {
            let n = rem.min(4096); // a TD buffer may span two pages
            let t = if specs.is_empty() { 2 | *toggle as u32 } else { 0 };
            specs.push(TdSpec { dp: dir, t, r: dir_in, buf: a, len: n });
            a += n as u64;
            rem -= n;
            if rem == 0 {
                break;
            }
        }
        let list = CMD_BLF;
        let mut carry = *toggle;
        let r = self.submit(e, wanted, dummy, list, &specs, dir_in, BULK_TMO_MS, &mut carry);
        *toggle = carry;
        r.map(|g| g.iter().sum())
    }

    fn int_start(&mut self, d: &UsbDev, ep: u8, mps: u16, _interval_ms: u8, cookie: usize) -> bool {
        // Every interrupt ED is polled each frame (the keyboard just NAKs).
        let Some(s) = self.ints.iter().position(|i| !i.used && !i.dead) else { return false };
        let ed = self.ed(ED_INT0 + s);
        let (a, b) = (TD_INT0 + 2 * s, TD_INT0 + 2 * s + 1);
        let rb = self.pool + REPORT_OFF + 8 * s as u64;
        let td = self.td(a);
        let ls = if d.speed == SPEED_LOW { ED_LOW } else { 0 };
        self.wr(td, CC_NOT_ACCESSED << 28 | 2 << 24 | 7 << 21 | 2 << 19 | 1 << 18);
        self.wr(td + 4, rb as u32);
        self.wr(td + 8, self.td(b) as u32);
        self.wr(td + 12, (rb + 7) as u32);
        self.wr(ed + 4, self.td(b) as u32);
        self.wr(ed + 8, td as u32);
        hal::mb();
        self.wr(ed, d.addr as u32 | ((ep & 0xF) as u32) << 7 | 2 << 11 | ls | (mps.max(8) as u32) << 16);
        self.ints[s] = IntSlot { used: true, dead: false, addr: d.addr, cookie, act: a, dummy: b, errs: 0 };
        true
    }

    fn int_poll(&mut self, sink: &mut dyn FnMut(usize, &[u8; 8])) {
        hal::wr32(self.base + INTSTATUS, 0x7F);
        for s in 0..NINT {
            let sl = self.ints[s];
            if !sl.used {
                continue;
            }
            let ed = self.ed(ED_INT0 + s);
            let head = self.rd(ed + 8);
            let tail = self.rd(ed + 4);
            let halted = head & 1 != 0;
            if !halted && head & !0xF != tail & !0xF {
                continue; // still waiting for the device
            }
            let act = self.td(sl.act);
            let cc = self.rd(act) >> 28;
            if cc == CC_NOT_ACCESSED || cc == 0xE {
                continue;
            }
            if halted {
                self.ints[s].errs = sl.errs.saturating_add(1);
                if self.ints[s].errs >= 8 {
                    self.wr(ed, self.rd(ed) | ED_SKIP); // dead endpoint: stop polling it
                    self.ints[s].used = false;
                    self.ints[s].dead = true;
                    continue;
                }
                self.wr(ed + 8, head & !1); // clear the halt, keep the carry
            } else if cc == 0 {
                let rb = self.pool + REPORT_OFF + 8 * s as u64;
                let mut rep = [0u8; 8];
                for (i, b) in rep.iter_mut().enumerate() {
                    // SAFETY: report area of the pool page.
                    *b = unsafe { ((rb + i as u64) as *const u8).read_volatile() };
                }
                self.ints[s].errs = 0;
                sink(sl.cookie, &rep);
            }
            // Re-arm: the dummy becomes the active TD, the old active one the
            // new dummy (written to TailP last, which is what starts it).
            let rb = self.pool + REPORT_OFF + 8 * s as u64;
            let nt = self.td(sl.dummy);
            self.wr(nt, CC_NOT_ACCESSED << 28 | 7 << 21 | 2 << 19 | 1 << 18);
            self.wr(nt + 4, rb as u32);
            self.wr(nt + 8, act as u32);
            self.wr(nt + 12, (rb + 7) as u32);
            hal::mb();
            self.wr(ed + 4, act as u32);
            self.ints[s].act = sl.dummy;
            self.ints[s].dummy = sl.act;
        }
    }

    fn forget(&mut self, addr: u8) {
        for s in 0..NINT {
            if self.ints[s].used && self.ints[s].addr == addr {
                let ed = self.ed(ED_INT0 + s);
                self.wr(ed, self.rd(ed) | ED_SKIP);
                hal::mb();
                hal::delay_ms(2);
                let tail = self.rd(ed + 4);
                self.wr(ed + 8, tail);
                self.ints[s].used = false;
            }
        }
    }
}
