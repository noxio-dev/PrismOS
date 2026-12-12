// EHCI controller model: registers, ports (with the companion hand-over),
// the async schedule (QH / qTD chains) and the periodic list, in front of
// usbdev::Device.  Commands run synchronously whenever the driver reads
// USBSTS (async) or a keyboard report is injected (periodic).

#![allow(dead_code)]

use crate::hw::blk::BlockDev;
use crate::hw::{disk, hal, kbd, pci, usbhc, xhci};
use crate::models::*;
use crate::scenarios::{exercise, pat, NO_BAR};
use crate::usbdev::*;
use crate::xmodel::{Dev, Kbd, Msc};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const OP: u64 = 0x20;
const NPORTS: usize = 4;

struct Port {
    dev: Option<Device>,
    pp: bool,
    ped: bool,
    csc: bool,
    owner: bool,
    pr: bool,
}

pub struct Ehci {
    ports: Vec<Port>,
    cmd: u32,
    iaa: bool,
    async_addr: u32,
    per_base: u32,
    cfg: u32,
    running: bool,
    cur_port: usize,
    pending_out: Option<[u8; 8]>,
    resp: Vec<u8>,
    out_acc: Vec<u8>,
    tog: BTreeMap<(usize, u8), bool>,
    pub xacts: u64,
    pub owner_sets: u32,
}

impl Ehci {
    pub fn new() -> Ehci {
        let ports = (0..NPORTS).map(|_| Port { dev: None, pp: false, ped: false, csc: false, owner: true, pr: false }).collect();
        Ehci { ports, cmd: 0, iaa: false, async_addr: 0, per_base: 0, cfg: 0, running: false, cur_port: 0,
               pending_out: None, resp: Vec::new(), out_acc: Vec::new(), tog: BTreeMap::new(), xacts: 0, owner_sets: 0 }
    }

    pub fn plug(&mut self, port: usize, dev: Device) {
        let p = &mut self.ports[port - 1];
        p.dev = Some(dev);
        p.csc = true;
    }

    pub fn unplug(&mut self, port: usize) {
        let p = &mut self.ports[port - 1];
        p.dev = None;
        p.ped = false;
        p.csc = true;
        if self.cfg & 1 != 0 { p.owner = false; }
    }

    pub fn owner(&self, port: usize) -> bool { self.ports[port - 1].owner }
    pub fn dev(&mut self, port: usize) -> &mut Device { self.ports[port - 1].dev.as_mut().unwrap() }

    pub fn kbd_report(&mut self, port: usize, r: [u8; 8]) {
        self.dev(port).push_report(r);
        self.service_periodic();
    }

    fn portsc(&self, i: usize) -> u32 {
        let p = &self.ports[i];
        let ccs = p.dev.is_some() && p.pp && !p.owner;
        let mut v = 0;
        if ccs { v |= 1; }
        if p.csc && p.pp { v |= 2; }
        if p.ped { v |= 4; }
        if p.pr { v |= 1 << 8; }
        if p.pp { v |= 1 << 12; }
        if p.owner { v |= 1 << 13; }
        if let Some(d) = &p.dev { if ccs && !p.ped && d.speed == LOW { v |= 1 << 10; } }
        v
    }

    fn wr_port(&mut self, i: usize, v: u32) {
        let p = &mut self.ports[i];
        if v & 2 != 0 { p.csc = false; }
        p.pp = v & (1 << 12) != 0;
        if v & 4 == 0 { p.ped = false; }
        if v & (1 << 8) != 0 {
            if !p.pr {
                p.pr = true;
                p.ped = false;
                if let Some(d) = p.dev.as_mut() { d.addr = 0; d.configured = false; }
            }
        } else if p.pr {
            p.pr = false;
            if p.pp && !p.owner { if let Some(d) = &p.dev { if d.speed == HIGH { p.ped = true; } } }
        }
        let own = v & (1 << 13) != 0;
        if own && !p.owner { self.owner_sets += 1; }
        p.owner = own;
        if own { p.ped = false; }
    }

    fn find(&self, addr: u8) -> Option<usize> {
        self.ports.iter().position(|p| p.ped && !p.owner && p.dev.as_ref().map_or(false, |d| d.addr == addr))
    }

    fn service_async(&mut self) {
        if !self.running || self.cmd & (1 << 5) == 0 { return; }
        let head = self.async_addr as u64;
        assert!(head != 0, "ASE with no ASYNCLISTADDR");
        // SAFETY: the driver's DMA memory.
        unsafe {
            assert!(m32(head + 4) & (1 << 15) != 0, "async list head must have the H bit");
            let mut qh = (m32(head) & !0x1F) as u64;
            for _ in 0..16 {
                if qh == head { break; }
                self.exec_qh(qh);
                qh = (m32(qh) & !0x1F) as u64;
            }
        }
    }

    fn service_periodic(&mut self) {
        if !self.running || self.cmd & (1 << 4) == 0 { return; }
        // SAFETY: the driver's DMA memory.
        unsafe {
            let mut qh = m32(self.per_base as u64);
            for _ in 0..16 {
                if qh & 1 != 0 { break; }
                assert_eq!(qh & 6, 2, "periodic entry must be a QH");
                let a = (qh & !0x1F) as u64;
                assert!(m32(a + 8) & 0xFF != 0, "interrupt QH needs an S-mask");
                self.exec_qh(a);
                qh = m32(a);
            }
        }
    }

    /// Run the qTDs queued on `qh` until it is empty, NAKs or halts.
    unsafe fn exec_qh(&mut self, qh: u64) {
        let info = m32(qh + 4);
        let (addr, epn, mps) = ((info & 0x7F) as u8, ((info >> 8) & 0xF) as u8, (info >> 16) & 0x7FF);
        assert_eq!((info >> 12) & 3, 2, "EPS must be high speed");
        assert!(info & (1 << 14) != 0, "DTC expected");
        for _ in 0..64 {
            if m32(qh + 24) & 0x40 != 0 { return; } // halted overlay
            let nxt = m32(qh + 16);
            if nxt & 1 != 0 { return; }
            let q = (nxt & !0x1F) as u64;
            let tok = m32(q + 8);
            if tok & 0x80 == 0 { return; }
            let (pid, len, dt) = ((tok >> 8) & 3, ((tok >> 16) & 0x7FFF) as usize, tok >> 31 != 0);
            let bp0 = m32(q + 12) as u64;
            for k in 1..5u64 { assert_eq!(m32(q + 12 + 4 * k) as u64, (bp0 & !0xFFF) + 4096 * k, "buffer pointers must be contiguous"); }
            let (next, alt) = (m32(q), m32(q + 4));
            let mut remaining = len;
            let mut halted = false;
            let mut short = false;
            self.xacts += 1;
            if epn == 0 {
                match pid {
                    2 => {
                        assert!(!dt && len == 8, "SETUP is DATA0, 8 bytes");
                        let mut s = [0u8; 8];
                        s.copy_from_slice(mbytes(bp0, 8));
                        let Some(port) = self.find(addr).or_else(|| if self.cur_port < NPORTS && self.ports[self.cur_port].ped && addr == 0 { Some(self.cur_port) } else { None }).or_else(|| self.ports.iter().position(|p| p.ped && !p.owner && addr == 0 && p.dev.is_some())) else { panic!("SETUP to nobody, addr {}", addr) };
                        self.cur_port = port;
                        let wlen = u16::from_le_bytes([s[6], s[7]]);
                        if s[0] & 0x80 == 0 && wlen > 0 {
                            self.pending_out = Some(s);
                        } else {
                            let d = self.ports[port].dev.as_mut().unwrap();
                            match d.control(s, &[]) {
                                Ok(v) => { self.resp = v; if (s[0], s[1]) == (0x02, 1) { let ep = s[4]; self.tog.retain(|k, _| !(k.0 == port && k.1 == ep)); } }
                                Err(()) => halted = true,
                            }
                            self.resp.truncate(wlen as usize);
                        }
                    }
                    1 | 0 => {
                        let port = self.cur_port;
                        if len == 0 {
                            // STATUS stage
                        } else if pid == 1 {
                            assert!(dt, "data stage is DATA1");
                            let n = self.resp.len().min(len);
                            mbytes(bp0, n).copy_from_slice(&self.resp[..n]);
                            remaining = len - n;
                            short = n < len;
                        } else {
                            let s = self.pending_out.take().expect("OUT data without SETUP");
                            let data = mbytes(bp0, len).to_vec();
                            if self.ports[port].dev.as_mut().unwrap().control(s, &data).is_err() { halted = true; }
                        }
                    }
                    _ => panic!("bad PID"),
                }
            } else {
                let port = match self.find(addr) { Some(p) => p, None => panic!("transfer to nobody, addr {}", addr) };
                let key = (port, epn | if pid == 1 { 0x80 } else { 0 });
                let want = *self.tog.get(&key).unwrap_or(&false);
                assert_eq!(dt, want, "data toggle mismatch ep {:#x} len {} xact {} pid {}", key.1, len, self.xacts, pid);
                let dev = self.ports[port].dev.as_mut().unwrap();
                let is_kbd = matches!(dev.dev, Dev::Kbd(_));
                if pid == 1 {
                    if is_kbd {
                        let Some(r) = dev.int_in() else { return }; // NAK
                        mbytes(bp0, 8).copy_from_slice(&r);
                        remaining = len - 8;
                    } else {
                        match dev.bulk_in(0x80 | epn, len) {
                            Ok(v) => { mbytes(bp0, v.len()).copy_from_slice(&v); remaining = len - v.len(); short = v.len() < len; }
                            Err(()) => halted = true,
                        }
                    }
                } else {
                    self.out_acc.extend_from_slice(mbytes(bp0, len));
                    remaining = 0;
                    if next & 1 != 0 {
                        let data = std::mem::take(&mut self.out_acc);
                        if dev.bulk_out(epn, &data).is_err() { halted = true; }
                    }
                }
                if !halted {
                    let moved = len - remaining;
                    let pk = ((moved + mps as usize - 1) / mps as usize).max(1);
                    if pk & 1 == 1 { self.tog.insert(key, !want); }
                }
            }
            // Retire the qTD.
            let status = if halted { 0x40 } else { 0 };
            w32(q + 8, (tok & 0x8000_FF00 & !0xFF) | (remaining as u32) << 16 | status | (tok & 0x8000 ));
            if halted { w32(qh + 24, 0x40); return; }
            w32(qh + 16, if short { alt } else { next });
        }
    }
}

impl Mmio for Ehci {
    fn rd32(&mut self, off: u64) -> u32 {
        match off {
            0x00 => 0x0100_0000 | OP as u32,
            0x04 => NPORTS as u32 | 1 << 4,
            0x08 => 0x68 << 8,
            o if o == OP + 4 => {
                self.service_async();
                (if self.running { 0 } else { 1 << 12 }) | (self.iaa as u32) << 5
                    | if self.running && self.cmd & (1 << 4) != 0 { 1 << 14 } else { 0 }
                    | if self.running && self.cmd & (1 << 5) != 0 { 1 << 15 } else { 0 }
            }
            o if o == OP => self.cmd,
            o if o == OP + 0x40 => self.cfg,
            o if o >= OP + 0x44 && o < OP + 0x44 + 4 * NPORTS as u64 => self.portsc(((o - OP - 0x44) / 4) as usize),
            _ => 0,
        }
    }

    fn wr32(&mut self, off: u64, v: u32) {
        match off {
            o if o == OP => {
                if v & 2 != 0 {
                    self.cmd = 0;
                    self.running = false;
                    self.cfg = 0;
                    for p in self.ports.iter_mut() { p.owner = true; p.ped = false; p.pr = false; p.pp = false; }
                    return;
                }
                if v & (1 << 6) != 0 { self.iaa = true; }
                self.cmd = v & !(1 << 6);
                self.running = v & 1 != 0;
            }
            o if o == OP + 4 => { if v & (1 << 5) != 0 { self.iaa = false; } }
            o if o == OP + 0x14 => self.per_base = v,
            o if o == OP + 0x18 => self.async_addr = v,
            o if o == OP + 0x40 => {
                self.cfg = v & 1;
                for p in self.ports.iter_mut() { p.owner = v & 1 == 0; if p.owner { p.ped = false; } }
            }
            o if o >= OP + 0x44 && o < OP + 0x44 + 4 * NPORTS as u64 => self.wr_port(((o - OP - 0x44) / 4) as usize, v),
            _ => {}
        }
    }
}

struct EHandle(Arc<Mutex<Ehci>>);
impl Mmio for EHandle {
    fn rd32(&mut self, o: u64) -> u32 { self.0.lock().unwrap().rd32(o) }
    fn wr32(&mut self, o: u64, v: u32) { self.0.lock().unwrap().wr32(o, v) }
}

fn msc_bytes(x: &Arc<Mutex<Ehci>>, port: usize) -> Vec<u8> {
    match &x.lock().unwrap().dev(port).dev { Dev::Msc(m) => m.disk.clone(), _ => panic!() }
}

pub fn run() {
    let mut e = Ehci::new();
    e.plug(1, Device::new(Dev::Msc(Msc::new(512, 4 << 20)), HIGH));
    e.plug(2, Device::new(Dev::Kbd(Kbd { reports: Default::default(), stall_set_idle: true, protocol_set: None }), HIGH));
    e.plug(3, Device::new(Dev::Kbd(Kbd { reports: Default::default(), stall_set_idle: false, protocol_set: None }), FULL));
    let x = Arc::new(Mutex::new(e));
    let bar = 0xFC00_0000u64;
    add_region(bar, 0x100, Box::new(EHandle(x.clone())));
    pci::DEVS.lock().unwrap().push(pci::PciDev {
        bus: 0, dev: 6, func: 0, vendor: 0x8086, device: 0x265c, class: 0x0C, subclass: 3, progif: 0x20,
        bar0: pci::Bar { addr: bar, size: 0x100, io: false, prefetch: false, is64: false }, bar4: NO_BAR,
    });
    // Legacy support capability at 0x68, BIOS owned and never letting go.
    pci::cfg_write32(0, 6, 0, 0x68, 1 | 1 << 16);

    assert_eq!(usbhc::init(true, false, false), 1);
    disk::rescan();
    let list = usbhc::list();
    for d in &list { println!("ehci: slot {} port {} {} {:04x}:{:04x} {}", d.h.slot, d.port, d.speed, d.vid, d.pid, d.class); }
    assert_eq!(list.len(), 2, "only the two high speed devices are enumerated");
    assert!(list.iter().all(|d| d.port != 3), "the full speed device must not be ours");
    {
        let g = x.lock().unwrap();
        assert!(g.owner(3) && g.owner_sets == 1, "full speed port handed to the companion");
        assert!(!g.owner(1) && !g.owner(2));
    }
    assert_eq!(disk::count(), 1);
    let d = disk::get(0).unwrap();
    assert_eq!(d.block_size(), 512);
    let xa = x.clone();
    exercise(&d, &move || msc_bytes(&xa, 1));
    println!("ehci: disk ok");

    // A stall in the middle of a read: cleared, retried.
    if let Dev::Msc(m) = &mut x.lock().unwrap().dev(1).dev { m.stall_next_data_in = true; }
    let mut buf = vec![0u8; 8 * 512];
    d.read(40, &mut buf).expect("read after a stall");
    assert!(buf[..] == msc_bytes(&x, 1)[40 * 512..48 * 512]);
    println!("ehci: stall recovery ok");

    // Keyboard.
    let log = || { let mut l = kbd::LOG.lock().unwrap(); let v = l.clone(); l.clear(); v };
    log();
    let rep = |mods: u8, k: [u8; 6]| { let mut r = [0u8; 8]; r[0] = mods; r[2..].copy_from_slice(&k); r };
    x.lock().unwrap().kbd_report(2, rep(0, [4, 0, 0, 0, 0, 0]));
    usbhc::poll();
    assert_eq!(log(), vec![(0x1E, false, false)]);
    x.lock().unwrap().kbd_report(2, rep(0, [0; 6]));
    usbhc::poll();
    assert_eq!(log(), vec![(0x1E, false, true)]);
    x.lock().unwrap().kbd_report(2, rep(0, [5, 0, 0, 0, 0, 0]));
    usbhc::poll();
    assert_eq!(log(), vec![(0x30, false, false)]);
    for _ in 0..60 { xhci::poll(); } // auto-repeat needs no new report
    assert!(log().iter().filter(|e| **e == (0x30, false, false)).count() >= 4);
    x.lock().unwrap().unplug(2);
    usbhc::rescan();
    assert!(log().contains(&(0x30, false, true)), "held key released on unplug");
    println!("ehci: keyboard ok");

    // Hot unplug / replug of the storage device.
    x.lock().unwrap().unplug(1);
    assert_eq!(usbhc::rescan(), 0);
    disk::rescan();
    assert_eq!(disk::count(), 0);
    x.lock().unwrap().plug(1, Device::new(Dev::Msc(Msc::new(4096, 2 << 20)), HIGH));
    assert_eq!(usbhc::rescan(), 1);
    disk::rescan();
    assert_eq!(disk::count(), 1);
    let n = disk::get(0).unwrap();
    let data = pat(7, 3 * 512);
    n.write(5, &data).unwrap();
    assert!(msc_bytes(&x, 1)[5 * 512..8 * 512] == data[..]);
    println!("ehci: hotplug ok; qTDs run: {}", x.lock().unwrap().xacts);
}
