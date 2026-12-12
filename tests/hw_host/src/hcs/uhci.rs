// UHCI controller model + scenario.  The model walks the frame list the
// driver built (one frame per register access), honours Vf (depth first) and
// the QH element update, and executes TDs against usbdev::Device.

#![allow(dead_code)]

use crate::hw::blk::BlockDev;
use crate::hw::{disk, hal, kbd, pci, usbhc, xhci};
use crate::models::*;
use crate::scenarios::{exercise, pat, NO_BAR};
use crate::usbdev::{self, Device};
use crate::xmodel::{Dev, Kbd, Msc};
use std::sync::{Arc, Mutex};

const NPORTS: usize = 4;
const ACTIVE: u32 = 1 << 23;

#[derive(Default)]
struct Cs {
    setup: [u8; 8],
    resp: Vec<u8>,
    out: Vec<u8>,
    stall: bool,
    pending_addr: Option<u8>,
    deferred: bool,
}

#[derive(Default)]
struct Port {
    dev: Option<Device>,
    ccs: bool,
    csc: bool,
    ped: bool,
    pec: bool,
    pr: bool,
    cs: Cs,
    /// Expected data toggle per (ep, dir): index ep*2 + dir_in.
    tog: [bool; 32],
}

pub struct Uhci {
    cmd: u16,
    sts: u16,
    frnum: u16,
    frbase: u32,
    ports: Vec<Port>,
    /// Bulk OUT packets collected during one queue walk: (port, ep, bytes).
    out_acc: Option<(usize, u8, Vec<u8>)>,
    pub frames: u64,
    pub saw_ls: bool,
}

enum R {
    Inactive,
    Done,
    Nak,
    Stall,
    Short,
    NoDev,
}

impl Uhci {
    pub fn new() -> Uhci {
        let mut ports = Vec::new();
        for _ in 0..NPORTS { ports.push(Port::default()); }
        Uhci { cmd: 0, sts: 0, frnum: 0, frbase: 0, ports, out_acc: None, frames: 0, saw_ls: false }
    }

    pub fn plug(&mut self, port: usize, d: Device) {
        let p = &mut self.ports[port - 1];
        p.dev = Some(d);
        p.ccs = true;
        p.csc = true;
    }

    pub fn unplug(&mut self, port: usize) {
        let p = &mut self.ports[port - 1];
        p.dev = None;
        p.ccs = false;
        p.ped = false;
        p.csc = true;
        p.cs = Cs::default();
    }

    pub fn dev(&mut self, port: usize) -> &mut Device {
        self.ports[port - 1].dev.as_mut().unwrap()
    }

    fn portsc(&self, i: usize) -> u16 {
        let p = &self.ports[i];
        let mut v = 0x80;
        if p.ccs { v |= 1; }
        if p.csc { v |= 2; }
        if p.ped { v |= 4; }
        if p.pec { v |= 8; }
        if p.dev.as_ref().map_or(false, |d| d.speed == usbdev::LOW) && p.ccs { v |= 1 << 8; }
        if p.pr { v |= 1 << 9; }
        v
    }

    // ------------------------------------------------------------ schedule
    fn run(&mut self) {
        if self.cmd & 1 == 0 || self.frbase == 0 { return; }
        self.frnum = (self.frnum + 1) & 0x3FF;
        self.frames += 1;
        let mut e = unsafe { m32(self.frbase as u64 + 4 * self.frnum as u64) };
        for _ in 0..64 {
            if e & 1 != 0 { break; }
            if e & 2 != 0 {
                let qh = (e & !0xF) as u64;
                self.walk_qh(qh);
                self.flush_out();
                e = unsafe { m32(qh) };
            } else {
                let td = (e & !0xF) as u64;
                self.exec_td(td);
                e = unsafe { m32(td) };
            }
        }
    }

    fn walk_qh(&mut self, qh: u64) {
        let mut el = unsafe { m32(qh + 4) };
        for _ in 0..2048 {
            if el & 1 != 0 { return; }
            let td = (el & !0xF) as u64;
            let r = self.exec_td(td);
            match r {
                R::Done => {
                    let link = unsafe { m32(td) };
                    unsafe { w32(qh + 4, link) };
                    if link & 4 == 0 { return; } // breadth first: next frame
                    el = link;
                }
                _ => return,
            }
        }
    }

    fn flush_out(&mut self) {
        if let Some((pi, ep, bytes)) = self.out_acc.take() {
            let _ = ep;
            let d = self.ports[pi].dev.as_mut().unwrap();
            d.bulk_out(0x02, &bytes).expect("bulk out");
        }
    }

    fn exec_td(&mut self, a: u64) -> R {
        let ctl = unsafe { m32(a + 4) };
        if ctl & ACTIVE == 0 { return R::Inactive; }
        let tok = unsafe { m32(a + 8) };
        let buf = unsafe { m32(a + 12) } as u64;
        let pid = tok & 0xFF;
        let addr = ((tok >> 8) & 0x7F) as u8;
        let ep = ((tok >> 15) & 0xF) as u8;
        let tog = (tok >> 19) & 1 != 0;
        let maxlen = (((tok >> 21) + 1) & 0x7FF) as usize;
        let ls = ctl & (1 << 26) != 0;
        let Some(pi) = self.ports.iter().position(|p| p.ped && p.dev.as_ref().map_or(false, |d| d.addr == addr)) else {
            return self.finish(a, ctl, R::NoDev, 0);
        };
        let speed = self.ports[pi].dev.as_ref().unwrap().speed;
        assert_eq!(ls, speed == usbdev::LOW, "TD LS bit does not match the device speed");
        if ls { self.saw_ls = true; }
        assert!(maxlen <= if speed == usbdev::LOW { 8 } else { 64 } || ep != 0 && maxlen <= 64, "TD larger than the max packet");
        let (r, n) = if ep == 0 { self.ep0(pi, pid, buf, maxlen) } else { self.epn(pi, pid, ep, tog, buf, maxlen) };
        self.finish(a, ctl, r, n)
    }

    fn finish(&mut self, a: u64, ctl: u32, r: R, n: usize) -> R {
        let keep = ctl & !(0x7FF | 0x00FF_0000);
        let act = if n == 0 { 0x7FF } else { (n as u32 - 1) & 0x7FF };
        let new = match r {
            R::Nak => { unsafe { w32(a + 4, ctl | 1 << 19) }; return R::Nak; }
            R::Stall => keep & !ACTIVE | 1 << 22 | 0x7FF,
            R::NoDev => keep & !ACTIVE | 1 << 18 | 0x7FF,
            R::Done | R::Short => keep & !ACTIVE | act,
            R::Inactive => return R::Inactive,
        };
        unsafe { w32(a + 4, new) };
        // A short IN packet with SPD stops the queue.
        if matches!(r, R::Short) { return R::Short; }
        r
    }

    fn ep0(&mut self, pi: usize, pid: u32, buf: u64, maxlen: usize) -> (R, usize) {
        let p = &mut self.ports[pi];
        let d = p.dev.as_mut().unwrap();
        match pid {
            0x2D => {
                let mut s = [0u8; 8];
                s.copy_from_slice(unsafe { mbytes(buf, 8) });
                assert_eq!(maxlen, 8);
                p.cs = Cs { setup: s, ..Default::default() };
                let len = u16::from_le_bytes([s[6], s[7]]) as usize;
                if len > 0 && s[0] & 0x80 == 0 {
                    p.cs.deferred = true;
                } else {
                    let old = d.addr;
                    match d.control(s, &[]) {
                        Ok(mut r) => { r.truncate(len); p.cs.resp = r; }
                        Err(()) => p.cs.stall = true,
                    }
                    if s[0] == 0 && s[1] == 5 {
                        p.cs.pending_addr = Some(d.addr);
                        d.addr = old;
                    }
                    if s[0] == 0x02 && s[1] == 1 {
                        let idx = u16::from_le_bytes([s[4], s[5]]) as u8;
                        p.tog[((idx & 0xF) * 2 + (idx >> 7)) as usize] = false;
                    }
                }
                (R::Done, 8)
            }
            _ => {
                let s = p.cs.setup;
                let len = u16::from_le_bytes([s[6], s[7]]) as usize;
                let data_in = s[0] & 0x80 != 0 && len > 0;
                if p.cs.stall { return (R::Stall, 0); }
                let is_data = (pid == 0x69) == data_in && len > 0;
                if is_data && pid == 0x69 {
                    let n = maxlen.min(p.cs.resp.len());
                    let chunk: Vec<u8> = p.cs.resp.drain(..n).collect();
                    unsafe { mbytes(buf, n).copy_from_slice(&chunk) };
                    (if n < maxlen { R::Short } else { R::Done }, n)
                } else if is_data {
                    p.cs.out.extend_from_slice(unsafe { mbytes(buf, maxlen) });
                    (R::Done, maxlen)
                } else {
                    // Status stage.
                    assert_eq!(maxlen, 0, "status stage must be zero length");
                    if p.cs.deferred {
                        p.cs.deferred = false;
                        let out = std::mem::take(&mut p.cs.out);
                        if d.control(s, &out).is_err() {
                            p.cs.stall = true;
                            return (R::Stall, 0);
                        }
                    }
                    if let Some(a) = p.cs.pending_addr.take() { d.addr = a; }
                    (R::Done, 0)
                }
            }
        }
    }

    fn epn(&mut self, pi: usize, pid: u32, ep: u8, tog: bool, buf: u64, maxlen: usize) -> (R, usize) {
        let p = &mut self.ports[pi];
        let dir_in = pid == 0x69;
        let ti = (ep * 2 + dir_in as u8) as usize;
        let d = p.dev.as_mut().unwrap();
        if let Dev::Kbd(_) = d.dev {
            assert!(dir_in && ep == 1);
            assert_eq!(tog, p.tog[ti], "keyboard data toggle");
            return match d.int_in() {
                Some(r) => {
                    unsafe { mbytes(buf, 8).copy_from_slice(&r) };
                    p.tog[ti] = !tog;
                    (R::Done, 8)
                }
                None => (R::Nak, 0),
            };
        }
        assert_eq!(tog, p.tog[ti], "bulk data toggle (ep {} in {})", ep, dir_in);
        if dir_in {
            // Flush pending OUT bytes of this device before answering.
            if let Some((i, _, _)) = self.out_acc.as_ref() { if *i == pi { self.flush_out(); } }
            let p = &mut self.ports[pi];
            let d = p.dev.as_mut().unwrap();
            match d.bulk_in(0x80 | ep, maxlen) {
                Ok(v) => {
                    unsafe { mbytes(buf, v.len()).copy_from_slice(&v) };
                    p.tog[ti] = !tog;
                    (if v.len() < maxlen { R::Short } else { R::Done }, v.len())
                }
                Err(()) => (R::Stall, 0),
            }
        } else {
            let bytes = unsafe { mbytes(buf, maxlen) }.to_vec();
            p.tog[ti] = !tog;
            match self.out_acc.as_mut() {
                Some((i, e, v)) if *i == pi && *e == ep => v.extend_from_slice(&bytes),
                _ => { self.flush_out(); self.out_acc = Some((pi, ep, bytes)); }
            }
            (R::Done, maxlen)
        }
    }

    // ------------------------------------------------------------ registers
    fn reg_read(&mut self, off: u64) -> u16 {
        self.run();
        match off {
            0x00 => self.cmd,
            0x02 => self.sts | if self.cmd & 1 == 0 { 0x20 } else { 0 },
            0x04 => 0,
            0x06 => self.frnum,
            o if (0x10..0x10 + 2 * 8).contains(&o) => {
                let i = ((o - 0x10) / 2) as usize;
                if i < NPORTS { self.portsc(i) } else { 0xFFFF }
            }
            _ => 0,
        }
    }

    fn reg_write(&mut self, off: u64, v: u16) {
        match off {
            0x00 => {
                if v & 2 != 0 {
                    self.cmd = 0;
                    self.sts = 0;
                    self.frbase = 0;
                } else {
                    self.cmd = v & !2;
                }
            }
            0x02 => self.sts &= !v,
            o if (0x10..0x10 + 2 * NPORTS as u64).contains(&o) => {
                let p = &mut self.ports[((o - 0x10) / 2) as usize];
                if v & 2 != 0 { p.csc = false; }
                if v & 8 != 0 { p.pec = false; }
                let pr = v & (1 << 9) != 0;
                if p.pr && !pr {
                    // Reset done: the device is back at address 0, port disabled.
                    if let Some(d) = p.dev.as_mut() { d.addr = 0; }
                    p.cs = Cs::default();
                    p.tog = [false; 32];
                    p.ped = false;
                }
                p.pr = pr;
                if !pr && v & 4 != 0 && p.ccs { p.ped = true; }
                if !pr && v & 4 == 0 && p.ped && !p.pr { p.ped = false; }
            }
            _ => {}
        }
    }
}

impl Mmio for Uhci {
    fn rd32(&mut self, off: u64) -> u32 { if off == 8 { self.frbase } else { self.reg_read(off) as u32 } }
    fn wr32(&mut self, off: u64, v: u32) { if off == 8 { self.frbase = v; } }
    fn rd16(&mut self, off: u64) -> u16 { self.reg_read(off) }
    fn wr16(&mut self, off: u64, v: u16) { self.reg_write(off, v) }
    fn rd8(&mut self, off: u64) -> u8 { self.reg_read(off & !1) as u8 }
    fn wr8(&mut self, _off: u64, _v: u8) {}
}

struct UHandle(Arc<Mutex<Uhci>>);
impl Mmio for UHandle {
    fn rd32(&mut self, o: u64) -> u32 { self.0.lock().unwrap().rd32(o) }
    fn wr32(&mut self, o: u64, v: u32) { self.0.lock().unwrap().wr32(o, v) }
    fn rd16(&mut self, o: u64) -> u16 { self.0.lock().unwrap().rd16(o) }
    fn wr16(&mut self, o: u64, v: u16) { self.0.lock().unwrap().wr16(o, v) }
    fn rd8(&mut self, o: u64) -> u8 { self.0.lock().unwrap().rd8(o) }
    fn wr8(&mut self, o: u64, v: u8) { self.0.lock().unwrap().wr8(o, v) }
}

fn msc_bytes(x: &Arc<Mutex<Uhci>>, port: usize) -> Vec<u8> {
    match &x.lock().unwrap().dev(port).dev { Dev::Msc(m) => m.disk.clone(), _ => panic!() }
}

pub fn run() {
    let mut u = Uhci::new();
    u.plug(1, Device::new(Dev::Kbd(Kbd { reports: Default::default(), stall_set_idle: true, protocol_set: None }), usbdev::LOW));
    u.plug(2, Device::new(Dev::Msc(Msc::new(512, 4 << 20)), usbdev::FULL));
    u.plug(3, Device::new(Dev::Msc(Msc::new(4096, 4 << 20)), usbdev::FULL));
    let u = Arc::new(Mutex::new(u));
    let io = 0xC040u16;
    add_io_region(io, 0x20, Box::new(UHandle(u.clone())));
    pci::DEVS.lock().unwrap().push(pci::PciDev {
        bus: 0, dev: 0x1d, func: 0, vendor: 0x8086, device: 0x2934, class: 0x0C, subclass: 3, progif: 0x00,
        bar0: NO_BAR, bar4: pci::Bar { addr: io as u64, size: 0x20, io: true, prefetch: false, is64: false },
    });
    assert_eq!(usbhc::init(false, false, true), 1);
    disk::rescan();
    let list = usbhc::list();
    for d in &list { println!("uhci: slot {} port {} {} {:04x}:{:04x} {}", d.h.slot, d.port, d.speed, d.vid, d.pid, d.class); }
    assert_eq!(list.len(), 3);
    assert!(u.lock().unwrap().saw_ls, "no low speed TD seen");
    assert_eq!(disk::count(), 2);
    let (a, b) = (disk::get(0).unwrap(), disk::get(1).unwrap());
    assert_eq!((a.block_size(), b.block_size()), (512, 4096));
    println!("uhci: disk0 \"{}\" bs {} sectors {}; disk1 bs {} sectors {}", a.model(), a.block_size(), a.sectors(), b.block_size(), b.sectors());

    let xa = u.clone();
    exercise(&a, &move || msc_bytes(&xa, 2));
    let xb = u.clone();
    exercise(&b, &move || msc_bytes(&xb, 3));

    // A data-in stall: cleared, retried.
    if let Dev::Msc(m) = &mut u.lock().unwrap().dev(2).dev { m.stall_next_data_in = true; }
    let mut buf = vec![0u8; 8 * 512];
    a.read(40, &mut buf).expect("read after a stall");
    assert!(buf[..] == msc_bytes(&u, 2)[40 * 512..48 * 512]);
    println!("uhci: stall recovery ok");

    // Keyboard.
    let log = || { let mut l = kbd::LOG.lock().unwrap(); let v = l.clone(); l.clear(); v };
    log();
    // The keyboard TD is visited once per interval: poll until it shows.
    let pump = || { for _ in 0..40 { xhci::poll(); if !kbd::LOG.lock().unwrap().is_empty() { break; } } };
    let rep = |mods: u8, k: [u8; 6]| { let mut r = [0u8; 8]; r[0] = mods; r[2..].copy_from_slice(&k); r };
    u.lock().unwrap().dev(1).push_report(rep(0, [4, 0, 0, 0, 0, 0]));
    pump();
    assert_eq!(log(), vec![(0x1E, false, false)]);
    u.lock().unwrap().dev(1).push_report(rep(0, [0; 6]));
    pump();
    assert_eq!(log(), vec![(0x1E, false, true)]);
    u.lock().unwrap().dev(1).push_report(rep(2, [4, 0, 0, 0, 0, 0]));
    pump();
    assert_eq!(log(), vec![(0x2A, false, false), (0x1E, false, false)]);
    u.lock().unwrap().dev(1).push_report(rep(0, [0; 6]));
    xhci::poll();
    log();
    u.lock().unwrap().dev(1).push_report(rep(0, [5, 0, 0, 0, 0, 0]));
    for _ in 0..200 { xhci::poll(); }
    let presses = log().iter().filter(|e| **e == (0x30, false, false)).count();
    assert!(presses >= 4, "expected repeats, got {}", presses);
    u.lock().unwrap().unplug(1);
    usbhc::rescan();
    assert!(log().contains(&(0x30, false, true)));
    println!("uhci: keyboard ok");

    // Hot unplug / replug of a storage device.
    u.lock().unwrap().unplug(2);
    assert_eq!(usbhc::rescan(), 0);
    disk::rescan();
    assert_eq!(disk::count(), 1);
    assert_eq!(disk::get(0).unwrap().block_size(), 4096);
    u.lock().unwrap().plug(2, Device::new(Dev::Msc(Msc::new(512, 2 << 20)), usbdev::FULL));
    assert_eq!(usbhc::rescan(), 1);
    disk::rescan();
    assert_eq!(disk::count(), 2);
    let n = disk::get(0).unwrap();
    assert_eq!(n.sectors(), 4096);
    let data = pat(7, 3 * 512);
    n.write(5, &data).unwrap();
    assert!(msc_bytes(&u, 2)[5 * 512..8 * 512] == data[..]);
    println!("uhci: hotplug ok; frames run: {}", u.lock().unwrap().frames);
}
