// OHCI controller model (root hub with ports, control / bulk / periodic list
// walking, TD retirement, ED carry / halt bits) plus the scenario.  Lists run
// when the driver rings CLF / BLF and when a keyboard report is pushed.

#![allow(dead_code)]

use crate::models::*;
use crate::scenarios::{exercise, pat, NO_BAR};
use crate::usbdev::{self, Device};
use crate::xmodel::{Dev, Kbd, Msc};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Port {
    dev: Option<Device>,
    pp: bool,
    ccs: bool,
    pes: bool,
    csc: bool,
    prsc: bool,
}

pub struct Ohci {
    ports: Vec<Port>,
    control: u32,
    cmd: u32,
    hcca: u32,
    ctrl_head: u32,
    bulk_head: u32,
    fm: u32,
    pstart: u32,
    pub handoffs: u32,
    pub resets: u32,
    /// Expected next data toggle per (address, endpoint | dir<<7).
    exp: BTreeMap<(u8, u8), bool>,
    pub packets: u64,
}

const ED_SKIP: u32 = 1 << 14;

impl Ohci {
    pub fn new(n: usize) -> Ohci {
        let mut ports = Vec::new();
        for _ in 0..n { ports.push(Port::default()); }
        Ohci { ports, control: 1 << 8 /* BIOS owns it (IR) */, cmd: 0, hcca: 0, ctrl_head: 0, bulk_head: 0,
               fm: 0x2EDF, pstart: 0, handoffs: 0, resets: 0, exp: BTreeMap::new(), packets: 0 }
    }

    pub fn plug(&mut self, p: usize, d: Device) {
        let q = &mut self.ports[p - 1];
        q.dev = Some(d);
        q.ccs = true;
        q.csc = true;
    }

    pub fn unplug(&mut self, p: usize) {
        let q = &mut self.ports[p - 1];
        q.dev = None;
        q.ccs = false;
        q.pes = false;
        q.csc = true;
    }

    pub fn dev(&mut self, p: usize) -> &mut Device {
        self.ports[p - 1].dev.as_mut().unwrap()
    }

    pub fn kbd_report(&mut self, p: usize, r: [u8; 8]) {
        self.dev(p).push_report(r);
        self.run_periodic();
    }

    fn operational(&self) -> bool { self.control >> 6 & 3 == 2 }

    fn find(&mut self, fa: u8, low: bool) -> &mut Device {
        for p in self.ports.iter_mut() {
            if p.pes && p.pp {
                if let Some(d) = p.dev.as_mut() {
                    if d.addr == fa {
                        assert_eq!(d.speed == usbdev::LOW, low, "ED speed bit does not match the device");
                        return d;
                    }
                }
            }
        }
        panic!("no enabled device at address {}", fa);
    }

    // ---- list walking -------------------------------------------------

    fn run_control(&mut self) {
        if !self.operational() || self.control & (1 << 4) == 0 { return; }
        assert!(self.hcca != 0 && self.fm & 0x3FFF != 0);
        let mut ed = self.ctrl_head as u64;
        while ed != 0 {
            unsafe { self.control_ed(ed); }
            ed = unsafe { m32(ed + 12) } as u64;
        }
    }

    fn run_bulk(&mut self) {
        if !self.operational() || self.control & (1 << 5) == 0 { return; }
        let mut ed = self.bulk_head as u64;
        while ed != 0 {
            unsafe { self.bulk_ed(ed); }
            ed = unsafe { m32(ed + 12) } as u64;
        }
    }

    fn run_periodic(&mut self) {
        if !self.operational() || self.control & (1 << 2) == 0 || self.hcca == 0 { return; }
        let mut seen = Vec::new();
        for i in 0..32u64 {
            let mut ed = unsafe { m32(self.hcca as u64 + 4 * i) } as u64;
            while ed != 0 {
                if !seen.contains(&ed) { seen.push(ed); }
                ed = unsafe { m32(ed + 12) } as u64;
            }
        }
        for ed in seen { unsafe { self.int_ed(ed); } }
    }

    /// Retire a TD: condition code, new CBP, and trash the NextTD field the
    /// way a real controller does when it links the TD into the done queue.
    unsafe fn retire(td: u64, cc: u32, cbp: u32) {
        let d = m32(td);
        w32(td, (d & 0x0FFF_FFFF) | cc << 28);
        w32(td + 4, cbp);
        w32(td + 8, 0xDEAD_0000);
    }

    unsafe fn tds(ed: u64) -> Option<Vec<u64>> {
        let (tail, mut head) = ((m32(ed + 4) & !0xF) as u64, m32(ed + 8));
        if m32(ed) & ED_SKIP != 0 || head & 1 != 0 { return None; }
        let mut v = Vec::new();
        let mut h = (head & !0xF) as u64;
        head = 0; let _ = head;
        while h != tail {
            assert!(v.len() < 100, "TD chain does not reach the tail");
            v.push(h);
            h = (m32(h + 8) & !0xF) as u64;
        }
        if v.is_empty() { None } else { Some(v) }
    }

    unsafe fn set_head(ed: u64, next: u64, carry: bool, halt: bool) {
        w32(ed + 8, next as u32 | (carry as u32) << 1 | halt as u32);
    }

    fn toggle_of(td_dw0: u32, head: u32) -> bool {
        let t = td_dw0 >> 24 & 3;
        if t & 2 != 0 { t & 1 != 0 } else { head & 2 != 0 }
    }

    unsafe fn control_ed(&mut self, ed: u64) {
        let Some(tds) = Self::tds(ed) else { return };
        let dw0 = m32(ed);
        let (fa, low) = ((dw0 & 0x7F) as u8, dw0 & (1 << 13) != 0);
        assert!(dw0 >> 16 & 0x7FF >= 8, "control mps");
        assert_eq!(dw0 >> 7 & 0xF, 0, "control ED endpoint");
        let tail_next = |i: usize| if i + 1 < tds.len() { tds[i + 1] } else { (m32(ed + 4) & !0xF) as u64 };
        // SETUP.
        let t0 = m32(tds[0]);
        assert_eq!(t0 >> 19 & 3, 0, "first control TD must be SETUP");
        assert_eq!(t0 >> 24 & 3, 2, "SETUP must be DATA0");
        let (cbp, be) = (m32(tds[0] + 4) as u64, m32(tds[0] + 12) as u64);
        assert_eq!(be - cbp + 1, 8);
        let mut setup = [0u8; 8];
        setup.copy_from_slice(mbytes(cbp, 8));
        let wlen = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let dir_in = setup[0] & 0x80 != 0;
        let has_data = wlen > 0;
        assert_eq!(tds.len(), if has_data { 3 } else { 2 }, "control TD count");
        let mut out_data = Vec::new();
        let dtd = if has_data { Some(tds[1]) } else { None };
        if let Some(t) = dtd {
            let (c, b) = (m32(t + 4) as u64, m32(t + 12) as u64);
            assert_eq!((b - c + 1) as usize, wlen);
            assert_eq!(m32(t) >> 19 & 3, if dir_in { 2 } else { 1 }, "data stage direction");
            assert_eq!(m32(t) >> 24 & 3, 3, "data stage must be DATA1");
            if dir_in { assert!(m32(t) & (1 << 18) != 0, "IN data TD needs rounding"); }
            else { out_data = mbytes(c, wlen).to_vec(); }
        }
        let st = *tds.last().unwrap();
        assert_eq!(m32(st) >> 19 & 3, if has_data && !dir_in { 2 } else { 1 }, "status direction");
        assert_eq!(m32(st) >> 24 & 3, 3, "status must be DATA1");
        if setup[0] == 0x02 && setup[1] == 1 { self.exp.insert((fa, setup[4]), false); } // CLEAR_HALT: DATA0 next
        let res = self.find(fa, low).control(setup, &out_data);
        self.packets += 1;
        Self::retire(tds[0], 0, 0);
        match res {
            Err(()) => {
                // STALL on the data stage (or status when there is none).
                let bad = if has_data { tds[1] } else { st };
                Self::retire(bad, 4, m32(bad + 4));
                Self::set_head(ed, tail_next(tds.iter().position(|&t| t == bad).unwrap()), false, true);
            }
            Ok(resp) => {
                if let Some(t) = dtd {
                    if dir_in {
                        let c = m32(t + 4) as u64;
                        let n = resp.len().min(wlen);
                        mbytes(c, n).copy_from_slice(&resp[..n]);
                        Self::retire(t, 0, if n == wlen { 0 } else { (c + n as u64) as u32 });
                    } else {
                        Self::retire(t, 0, 0);
                    }
                }
                Self::retire(st, 0, 0);
                Self::set_head(ed, (m32(ed + 4) & !0xF) as u64, false, false);
            }
        }
    }

    /// Whole bulk transfer on one ED: concatenates the TDs (the device models
    /// work per transfer), then distributes the data over them.
    unsafe fn bulk_ed(&mut self, ed: u64) {
        let Some(tds) = Self::tds(ed) else { return };
        let dw0 = m32(ed);
        let (fa, en, dir, low, mps) = ((dw0 & 0x7F) as u8, (dw0 >> 7 & 0xF) as u8, dw0 >> 11 & 3, dw0 & (1 << 13) != 0, (dw0 >> 16 & 0x7FF) as usize);
        assert!(dir == 1 || dir == 2, "bulk ED needs a direction");
        let dir_in = dir == 2;
        let tail = (m32(ed + 4) & !0xF) as u64;
        let lens: Vec<usize> = tds.iter().map(|&t| { let (c, b) = (m32(t + 4) as u64, m32(t + 12) as u64); if c == 0 { 0 } else { (b - c + 1) as usize } }).collect();
        let total: usize = lens.iter().sum();
        let head = m32(ed + 8);
        let start = Self::toggle_of(m32(tds[0]), head);
        let key = (fa, en | (dir_in as u8) << 7);
        if let Some(&e) = self.exp.get(&key) { assert_eq!(e, start, "data toggle mismatch on ep {:#x}", key.1); }
        for &t in &tds { assert_eq!(m32(t) >> 19 & 3, dir, "TD direction vs ED"); }
        let epa = en | if dir_in { 0x80 } else { 0 };
        self.packets += 1;
        let dev = self.find(fa, low);
        let mut moved = total;
        let mut stall = false;
        let mut data = Vec::new();
        if dir_in {
            match dev.bulk_in(epa, total) { Ok(d) => { moved = d.len(); data = d; } Err(()) => stall = true }
        } else {
            let mut all = Vec::new();
            for (i, &t) in tds.iter().enumerate() { let c = m32(t + 4) as u64; all.extend_from_slice(mbytes(c, lens[i])); }
            if dev.bulk_out(epa, &all).is_err() { stall = true; }
        }
        let npk = |n: usize| (n.div_ceil(mps.max(1))).max(1);
        if stall {
            // STALL on the first TD; the controller halts the ED behind it.
            Self::retire(tds[0], 4, m32(tds[0] + 4));
            let nx = if tds.len() > 1 { tds[1] } else { tail };
            Self::set_head(ed, nx, start, true);
            return;
        }
        let mut off = 0usize;
        let mut tog = start;
        for (i, &t) in tds.iter().enumerate() {
            let got = lens[i].min(moved.saturating_sub(off));
            if i > 0 && got == 0 && lens[i] > 0 { // data ended: the rest keeps waiting
                let nx = t;
                Self::set_head(ed, nx, tog, false);
                self.exp.insert(key, tog);
                return;
            }
            if dir_in && got > 0 { mbytes(m32(t + 4) as u64, got).copy_from_slice(&data[off..off + got]); }
            let short = got < lens[i];
            if short { assert!(m32(t) & (1 << 18) != 0, "short packet without rounding"); }
            Self::retire(t, 0, if lens[i] == 0 || !short { 0 } else { (m32(t + 4) as u64 + got as u64) as u32 });
            off += got;
            if npk(got) % 2 == 1 { tog = !tog; }
            if short && i + 1 < tds.len() {
                Self::set_head(ed, tds[i + 1], tog, false);
                self.exp.insert(key, tog);
                return;
            }
        }
        self.exp.insert(key, tog);
        Self::set_head(ed, tail, tog, false);
    }

    unsafe fn int_ed(&mut self, ed: u64) {
        let Some(tds) = Self::tds(ed) else { return };
        let dw0 = m32(ed);
        if dw0 >> 11 & 3 != 2 { return; }
        let (fa, low) = ((dw0 & 0x7F) as u8, dw0 & (1 << 13) != 0);
        let t = tds[0];
        let head = m32(ed + 8);
        let dev = self.find(fa, low);
        let Some(rep) = dev.int_in() else { return };
        let (c, b) = (m32(t + 4) as u64, m32(t + 12) as u64);
        let len = (b - c + 1) as usize;
        mbytes(c, 8.min(len)).copy_from_slice(&rep[..8.min(len)]);
        let tog = !Self::toggle_of(m32(t), head);
        Self::retire(t, 0, if len > 8 { (c + 8) as u32 } else { 0 });
        // next TD: TD memory was trashed by retire(), so use the tail (single TD queued).
        let tail = (m32(ed + 4) & !0xF) as u64;
        Self::set_head(ed, tail, tog, false);
    }

    fn port_reg(&mut self, i: usize) -> u32 {
        let p = &self.ports[i];
        let mut v = 0;
        if p.ccs && p.pp { v |= 1; }
        if p.pes { v |= 2; }
        if p.pp { v |= 1 << 8; }
        if p.dev.as_ref().map_or(false, |d| d.speed == usbdev::LOW) && p.ccs { v |= 1 << 9; }
        if p.csc { v |= 1 << 16; }
        if p.prsc { v |= 1 << 20; }
        v
    }

    fn reset_hc(&mut self) {
        self.resets += 1;
        self.control = 0; // USBRESET state
        self.hcca = 0; self.ctrl_head = 0; self.bulk_head = 0;
        self.fm = 0x2EDF; self.pstart = 0;
    }
}

impl Mmio for Ohci {
    fn rd32(&mut self, off: u64) -> u32 {
        match off {
            0x00 => 0x10,
            0x04 => self.control,
            0x08 => self.cmd,
            0x18 => self.hcca,
            0x20 => self.ctrl_head,
            0x28 => self.bulk_head,
            0x34 => self.fm,
            0x40 => self.pstart,
            0x48 => self.ports.len() as u32, // NDP, PSM = 0, NPS = 0, POTPGT = 1 ->
            0x4C => 0,
            0x50 => 0,
            o if o >= 0x54 && o < 0x54 + 4 * self.ports.len() as u64 => self.port_reg(((o - 0x54) / 4) as usize),
            _ => 0,
        }
    }

    fn wr32(&mut self, off: u64, v: u32) {
        match off {
            0x04 => {
                // IR is owned by the "SMM": the driver cannot set it.
                self.control = (v & !(1 << 8)) | (self.control & (1 << 8));
            }
            0x08 => {
                if v & 1 != 0 { self.reset_hc(); }
                if v & 8 != 0 { self.handoffs += 1; self.control &= !(1 << 8); }
                if v & 2 != 0 { self.run_control(); }
                if v & 4 != 0 { self.run_bulk(); }
            }
            0x18 => self.hcca = v,
            0x20 => self.ctrl_head = v,
            0x28 => self.bulk_head = v,
            0x34 => self.fm = v,
            0x40 => self.pstart = v,
            0x50 => if v & (1 << 16) != 0 { for p in self.ports.iter_mut() { p.pp = true; } },
            o if o >= 0x54 && o < 0x54 + 4 * self.ports.len() as u64 => {
                let p = &mut self.ports[((o - 0x54) / 4) as usize];
                p.csc &= v & (1 << 16) == 0;
                p.prsc &= v & (1 << 20) == 0;
                if v & (1 << 8) != 0 { p.pp = true; }
                if v & 1 != 0 { p.pes = false; }
                if v & 2 != 0 && p.ccs && p.pp { p.pes = true; }
                if v & (1 << 4) != 0 && p.ccs && p.pp {
                    p.pes = true;
                    p.prsc = true;
                    if let Some(d) = p.dev.as_mut() { d.addr = 0; d.configured = false; }
                }
            }
            _ => {}
        }
    }
}

pub struct OHandle(pub Arc<Mutex<Ohci>>);
impl Mmio for OHandle {
    fn rd32(&mut self, o: u64) -> u32 { self.0.lock().unwrap().rd32(o) }
    fn wr32(&mut self, o: u64, v: u32) { self.0.lock().unwrap().wr32(o, v) }
}

fn msc_bytes(x: &Arc<Mutex<Ohci>>, port: usize) -> Vec<u8> {
    match &x.lock().unwrap().dev(port).dev { Dev::Msc(m) => m.disk.clone(), _ => panic!() }
}

pub fn run() {
    use crate::hw::blk::BlockDev;
    use crate::hw::{disk, kbd, pci, usbhc, xhci};
    let mut m = Ohci::new(4);
    m.plug(1, Device::new(Dev::Msc(Msc::new(512, 4 << 20)), usbdev::FULL));
    m.plug(2, Device::new(Dev::Kbd(Kbd { reports: Default::default(), stall_set_idle: true, protocol_set: None }), usbdev::LOW));
    let x = Arc::new(Mutex::new(m));
    let bar = 0xFC00_0000u64;
    add_region(bar, 0x1000, Box::new(OHandle(x.clone())));
    pci::DEVS.lock().unwrap().push(pci::PciDev {
        bus: 0, dev: 6, func: 0, vendor: 0x1b36, device: 0x0e, class: 0x0C, subclass: 3, progif: 0x10,
        bar0: pci::Bar { addr: bar, size: 0x1000, io: false, prefetch: false, is64: false }, bar4: NO_BAR,
    });
    assert_eq!(usbhc::init(false, true, false), 1);
    assert_eq!(x.lock().unwrap().handoffs, 1, "BIOS handoff");
    disk::rescan();
    let list = usbhc::list();
    for d in &list { println!("ohci: slot {} port {} {} {:04x}:{:04x} {}", d.h.slot, d.port, d.speed, d.vid, d.pid, d.class); }
    assert_eq!(list.len(), 2);
    assert_eq!(disk::count(), 1);
    let a = disk::get(0).unwrap();
    assert_eq!(a.bus(), disk::Bus::Usb);
    assert_eq!((a.block_size(), a.model()), (512, "PRISMOS USB TEST DISK"));
    let xa = x.clone();
    exercise(&a, &move || msc_bytes(&xa, 1));

    // Stall in a data-in stage: cleared, retried.
    if let Dev::Msc(m) = &mut x.lock().unwrap().dev(1).dev { m.stall_next_data_in = true; }
    let mut buf = vec![0u8; 8 * 512];
    a.read(40, &mut buf).expect("read after a stall");
    assert!(buf[..] == msc_bytes(&x, 1)[40 * 512..48 * 512]);
    if let Dev::Msc(m) = &x.lock().unwrap().dev(1).dev { assert_eq!(m.stalls, 1); }
    println!("ohci: stall recovery ok");

    // Keyboard (low speed, interrupt IN through the periodic list).
    let log = || { let mut l = kbd::LOG.lock().unwrap(); let v = l.clone(); l.clear(); v };
    log();
    let rep = |mods: u8, k: [u8; 6]| { let mut r = [0u8; 8]; r[0] = mods; r[2..].copy_from_slice(&k); r };
    x.lock().unwrap().kbd_report(2, rep(0, [4, 0, 0, 0, 0, 0]));
    xhci::poll();
    assert_eq!(log(), vec![(0x1E, false, false)]);
    x.lock().unwrap().kbd_report(2, rep(0, [0; 6]));
    xhci::poll();
    assert_eq!(log(), vec![(0x1E, false, true)]);
    // Two reports back to back: each is re-armed after the previous one.
    x.lock().unwrap().kbd_report(2, rep(2, [4, 0, 0, 0, 0, 0]));
    xhci::poll();
    assert_eq!(log(), vec![(0x2A, false, false), (0x1E, false, false)]);
    x.lock().unwrap().kbd_report(2, rep(0, [0; 6]));
    xhci::poll();
    log();
    x.lock().unwrap().kbd_report(2, rep(0, [5, 0, 0, 0, 0, 0]));
    for _ in 0..60 { xhci::poll(); }
    let presses = log().iter().filter(|e| **e == (0x30, false, false)).count();
    assert!(presses >= 4, "expected repeats, got {}", presses);
    x.lock().unwrap().unplug(2);
    usbhc::rescan();
    assert!(log().contains(&(0x30, false, true)));
    println!("ohci: keyboard ok");

    // Hot unplug / replug of the storage device.
    x.lock().unwrap().unplug(1);
    assert_eq!(usbhc::rescan(), 0);
    disk::rescan();
    assert_eq!(disk::count(), 0);
    assert_eq!(usbhc::list().len(), 0);
    x.lock().unwrap().plug(1, Device::new(Dev::Msc(Msc::new(512, 2 << 20)), usbdev::FULL));
    assert_eq!(usbhc::rescan(), 1);
    disk::rescan();
    assert_eq!(disk::count(), 1);
    let n = disk::get(0).unwrap();
    assert_eq!(n.sectors(), 4096);
    let data = pat(7, 3 * 512);
    n.write(5, &data).unwrap();
    assert!(msc_bytes(&x, 1)[5 * 512..8 * 512] == data[..]);
    println!("ohci: hotplug ok; packets {}", x.lock().unwrap().packets);
}
