// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Generic USB stack for the "classic" host controllers: EHCI (USB 2.0),
// OHCI and UHCI (USB 1.1, the companion controllers of EHCI and the only
// controllers of older machines).  The xHCI driver has its own core
// (hw/xhci.rs); this file does for the three others what that one does:
//
//   * root-port enumeration, hub-less: reset, address, descriptors, config;
//   * HID boot keyboards -> `usbhid` (a persistent interrupt IN transfer);
//   * Bulk-Only mass storage -> `usbmsc` (through `xhci::control / bulk /
//     clear_halt`, which route to this file for the handles it hands out).
//
// What differs between the controllers lives behind the small `Hc` trait:
// ports, and three kinds of transfer (control, bulk, interrupt IN).  Each
// driver (uhci.rs, ohci.rs, ehci.rs) implements it with polling; there are
// no interrupts.  Everything is synchronous under one spin lock per
// controller, `poll()` runs from the timer tick (try_lock, never waits).
//
// Handles: `Handle.ctrl = BASE + index` (the xHCI controllers own 0..BASE),
// `Handle.slot = device index + 1`.

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::hw::xhci::{DevInfo, Found, Handle, XErr};
use crate::hw::{ehci, hal, ohci, pci, uhci, usbhid, usbmsc};
use crate::kprintln;
use crate::lib::spin::SpinLock;

/// First `Handle.ctrl` value owned by this file.
pub const BASE: u8 = 2;
pub const MAX_HC: usize = 4;
/// Devices per controller (no hubs: root ports only).
pub const MAX_DEV: usize = 8;

pub const SPEED_FULL: u8 = 1;
pub const SPEED_LOW: u8 = 2;
pub const SPEED_HIGH: u8 = 3;

/// Control transfer timeout while enumerating a device (a healthy device
/// answers in a few ms; a dead one must not stall the boot for seconds).
const ENUM_TMO_MS: u64 = 500;
/// Control transfer timeout once the device is up.
const CTRL_TMO_MS: u64 = 3000;

/// What a controller driver needs to know about a device to talk to it.
#[derive(Clone, Copy, Debug)]
pub struct UsbDev {
    /// USB address (0 while it is being addressed).
    pub addr: u8,
    /// `SPEED_*`.
    pub speed: u8,
    /// Root port (1-based) the device hangs off.
    pub port: u8,
    /// EP0 max packet size.
    pub mps0: u16,
}

/// One host controller.  Implemented by `uhci`, `ohci` and `ehci`.
///
/// Rules for implementors: every wait is bounded (`hal::wait_event`), nothing
/// blocks forever, DMA structures come from `hal::dma_alloc` (below 4 GiB,
/// identity mapped, zeroed), and `int_poll` never waits.
pub trait Hc: Send {
    /// "UHCI", "OHCI" or "EHCI".
    fn kind(&self) -> &'static str;

    /// Number of root ports, numbered 1..=n.
    fn num_ports(&self) -> u8;

    /// Power the ports.  Returns how many ms the caller should wait for
    /// devices to show up (0 when nothing had to be powered).
    fn power_ports(&mut self) -> u64;

    /// Is a device connected to `port` right now?  Acknowledges (clears)
    /// the port's status-change bits.  A port the driver has handed to a
    /// companion controller reports "not connected".
    fn port_connected(&mut self, port: u8) -> bool;

    /// Reset and enable `port` (reset recovery time included).  Returns the
    /// device speed (`SPEED_*`) when the port is enabled afterwards.  None
    /// when it failed, or when the device is not ours (EHCI: a low / full
    /// speed device is released to the companion controller).
    fn port_reset(&mut self, port: u8) -> Option<u8>;

    /// Did `port_reset` release a port to a companion controller since the
    /// last call?  (The companion then needs a debounce delay and a scan.)
    fn handed_over(&mut self) -> bool {
        false
    }

    /// A whole control transfer: SETUP, the data stage when `setup[6..8]`
    /// (wLength) is non-zero (direction from `setup[0]` bit 7, data at bus
    /// address `buf`, below 4 GiB), then the status stage.  Returns the byte
    /// count of the data stage.  `XErr::Stall` when the device stalled (the
    /// endpoint must be usable again afterwards), `Timeout` after `tmo_ms`.
    fn control(&mut self, d: &UsbDev, setup: [u8; 8], buf: u64, tmo_ms: u64) -> Result<usize, XErr>;

    /// A bulk transfer of up to 64 KiB at bus address `phys` (physically
    /// contiguous).  `ep` is the endpoint address (bit 7 = IN), `toggle` the
    /// data toggle of the next packet: updated by the driver.  IN ends at a
    /// short packet.  Returns the byte count moved.
    fn bulk(&mut self, d: &UsbDev, ep: u8, mps: u16, toggle: &mut bool, phys: u64, len: usize) -> Result<usize, XErr>;

    /// Start polling an interrupt IN endpoint every `interval_ms` ms for
    /// reports of up to 8 bytes (HID boot keyboard).  `cookie` comes back
    /// with every report.  False when the controller cannot do it.
    fn int_start(&mut self, d: &UsbDev, ep: u8, mps: u16, interval_ms: u8, cookie: usize) -> bool;

    /// Timer tick: hand every completed interrupt transfer to `sink` as
    /// `(cookie, report)` and re-arm it.  Never waits.
    fn int_poll(&mut self, sink: &mut dyn FnMut(usize, &[u8; 8]));

    /// The device at `addr` is gone: drop every endpoint resource it had
    /// (interrupt transfers first of all).
    fn forget(&mut self, addr: u8);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Other,
    Hid,
    Msc,
}

struct DevEnt {
    dev: UsbDev,
    kind: Kind,
    vid: u16,
    pid: u16,
    class: u8,
    hid_idx: u8,
    // Mass storage endpoints.
    iface: u8,
    ein: u8,
    eout: u8,
    mps_in: u16,
    mps_out: u16,
    tog_in: bool,
    tog_out: bool,
}

struct Core {
    hc: Box<dyn Hc>,
    devs: [Option<DevEnt>; MAX_DEV],
    next_addr: u8,
    /// One page: control data bounce.
    buf: u64,
}

static HCS: [SpinLock<Option<Core>>; MAX_HC] = [const { SpinLock::new(None) }; MAX_HC];
static ANY: AtomicBool = AtomicBool::new(false);

pub fn any() -> bool {
    ANY.load(Ordering::Acquire)
}

fn class_name(c: u8, kind: Kind) -> &'static str {
    match (kind, c) {
        (Kind::Hid, _) => "keyboard",
        (Kind::Msc, _) => "mass storage",
        (_, 0x09) => "hub (unsupported)",
        (_, 0x03) => "hid",
        (_, 0x08) => "storage",
        (_, 0x01) => "audio",
        (_, 0x0E) => "video",
        (_, 0xE0) => "wireless",
        _ => "other",
    }
}

fn speed_name(s: u8) -> &'static str {
    match s {
        SPEED_FULL => "full",
        SPEED_LOW => "low",
        SPEED_HIGH => "high",
        _ => "?",
    }
}

// --------------------------------------------------------------- core logic

impl Core {
    fn ctl(&mut self, d: &UsbDev, bm: u8, req: u8, val: u16, idx: u16, len: u16, tmo: u64) -> Result<usize, XErr> {
        let setup = [bm, req, val as u8, (val >> 8) as u8, idx as u8, (idx >> 8) as u8, len as u8, (len >> 8) as u8];
        let buf = self.buf;
        self.hc.control(d, setup, buf, tmo)
    }

    fn get_desc(&mut self, d: &UsbDev, ty: u8, len: u16, out: &mut [u8], tmo: u64) -> Result<usize, XErr> {
        let n = self.ctl(d, 0x80, 6, (ty as u16) << 8, 0, len, tmo)?;
        let n = n.min(out.len());
        // SAFETY: bounce page, n <= len <= 4096.
        unsafe { core::ptr::copy_nonoverlapping(self.buf as *const u8, out.as_mut_ptr(), n) };
        Ok(n)
    }

    fn remove(&mut self, ctrl: u8, i: usize) {
        if let Some(e) = self.devs[i].take() {
            match e.kind {
                Kind::Hid => usbhid::detach(e.hid_idx as usize),
                Kind::Msc => usbmsc::detach(Handle { ctrl, slot: i as u8 + 1 }),
                Kind::Other => {}
            }
            self.hc.forget(e.dev.addr);
        }
    }

    /// Full enumeration of the device on `port`.
    fn enumerate(&mut self, ctrl: u8, port: u8, found: &mut Vec<Found>) {
        let Some(i) = self.devs.iter().position(|d| d.is_none()) else {
            kprintln!("usb: {} port {}: too many devices", self.hc.kind(), port);
            return;
        };
        let mut desc = [0u8; 18];
        let mut dev = UsbDev { addr: 0, speed: SPEED_FULL, port, mps0: 8 };
        let mut tries = 0;
        loop {
            let Some(speed) = self.hc.port_reset(port) else { return };
            dev = UsbDev { addr: 0, speed, port, mps0: if speed == SPEED_HIGH { 64 } else { 8 } };
            // First 8 bytes at address 0: they hold the real EP0 packet size.
            let ok = self.get_desc(&dev, 1, 8, &mut desc, ENUM_TMO_MS).map_or(false, |n| n >= 8);
            if ok && matches!(desc[7], 8 | 16 | 32 | 64) {
                dev.mps0 = desc[7] as u16;
                break;
            }
            tries += 1;
            if tries >= 2 {
                kprintln!("usb: {} port {}: no answer at address 0", self.hc.kind(), port);
                return;
            }
        }
        // Address 1..=127, never reused while the controller runs.
        let addr = self.next_addr;
        self.next_addr = if self.next_addr >= 127 { 1 } else { self.next_addr + 1 };
        if self.ctl(&dev, 0x00, 5, addr as u16, 0, 0, ENUM_TMO_MS).is_err() {
            kprintln!("usb: {} port {}: SET_ADDRESS failed", self.hc.kind(), port);
            return;
        }
        hal::delay_ms(3); // SET_ADDRESS recovery (spec: 2 ms)
        dev.addr = addr;
        if self.get_desc(&dev, 1, 18, &mut desc, ENUM_TMO_MS).map_or(true, |n| n < 18) {
            kprintln!("usb: {} port {}: cannot read the device descriptor", self.hc.kind(), port);
            return;
        }
        self.devs[i] = Some(DevEnt {
            dev,
            kind: Kind::Other,
            vid: u16::from_le_bytes([desc[8], desc[9]]),
            pid: u16::from_le_bytes([desc[10], desc[11]]),
            class: desc[4],
            hid_idx: 0,
            iface: 0,
            ein: 0,
            eout: 0,
            mps_in: 0,
            mps_out: 0,
            tog_in: false,
            tog_out: false,
        });
        // Nothing we drive: the entry stays (it shows in `usb`), harmless.
        let _ = self.bring_up_class(ctrl, i, found);
    }

    fn bring_up_class(&mut self, ctrl: u8, i: usize, found: &mut Vec<Found>) -> bool {
        let dev = self.devs[i].as_ref().unwrap().dev;
        let mut hdr = [0u8; 9];
        if self.get_desc(&dev, 2, 9, &mut hdr, CTRL_TMO_MS).map_or(true, |n| n < 9) {
            return false;
        }
        let total = (u16::from_le_bytes([hdr[2], hdr[3]]) as usize).clamp(9, 1024);
        let mut cfg = alloc::vec![0u8; total];
        let n = match self.get_desc(&dev, 2, total as u16, &mut cfg, CTRL_TMO_MS) {
            Ok(n) => n,
            Err(_) => return false,
        };
        let cfg_value = hdr[5];

        struct Ep {
            addr: u8,
            attr: u8,
            mps: u16,
            interval: u8,
        }
        let mut best: Option<(u8, u8)> = None; // interface, class
        let mut eps: Vec<Ep> = Vec::new();
        let mut take = false;
        let mut p = 0;
        while p + 2 <= n {
            let l = cfg[p] as usize;
            if l < 2 || p + l > n {
                break;
            }
            match cfg[p + 1] {
                4 if l >= 9 => {
                    let (num, alt, cl, sub, pr) = (cfg[p + 2], cfg[p + 3], cfg[p + 5], cfg[p + 6], cfg[p + 7]);
                    take = false;
                    if alt == 0 && best.is_none() {
                        let kbd = cl == 3 && sub == 1 && pr == 1;
                        let msc = cl == 8 && sub == 6 && pr == 0x50;
                        if kbd || msc {
                            best = Some((num, cl));
                            take = true;
                        }
                    }
                }
                5 if l >= 7 && take => eps.push(Ep {
                    addr: cfg[p + 2],
                    attr: cfg[p + 3],
                    mps: u16::from_le_bytes([cfg[p + 4], cfg[p + 5]]) & 0x7FF,
                    interval: cfg[p + 6],
                }),
                _ => {}
            }
            p += l;
        }
        let Some((iface, cl)) = best else {
            if self.devs[i].as_ref().unwrap().class == 9 {
                kprintln!("usb: port {}: USB hubs are not supported yet", dev.port);
            }
            return false;
        };
        if self.ctl(&dev, 0x00, 9, cfg_value as u16, 0, 0, CTRL_TMO_MS).is_err() {
            return false;
        }

        if cl == 3 {
            // HID boot keyboard: one interrupt IN endpoint.
            let Some(e) = eps.iter().find(|e| e.attr & 3 == 3 && e.addr & 0x80 != 0) else { return false };
            let interval_ms = if dev.speed == SPEED_HIGH {
                // 2^(bInterval-1) microframes of 125 us.
                (((1u32 << (e.interval.clamp(1, 16) - 1)) / 8).max(1)).min(255) as u8
            } else {
                e.interval.max(1)
            };
            // SET_PROTOCOL(boot), SET_IDLE(0): best effort, some keyboards stall.
            let _ = self.ctl(&dev, 0x21, 0x0B, 0, iface as u16, 0, CTRL_TMO_MS);
            let _ = self.ctl(&dev, 0x21, 0x0A, 0, iface as u16, 0, CTRL_TMO_MS);
            let Some(idx) = usbhid::attach() else {
                kprintln!("usb: too many USB keyboards");
                return false;
            };
            if !self.hc.int_start(&dev, e.addr, e.mps, interval_ms, idx) {
                usbhid::detach(idx);
                kprintln!("usb: {} cannot poll the keyboard", self.hc.kind());
                return false;
            }
            let d = self.devs[i].as_mut().unwrap();
            d.kind = Kind::Hid;
            d.hid_idx = idx as u8;
            return true;
        }

        // Mass storage: bulk IN + bulk OUT.
        let bin = eps.iter().find(|e| e.attr & 3 == 2 && e.addr & 0x80 != 0);
        let bout = eps.iter().find(|e| e.attr & 3 == 2 && e.addr & 0x80 == 0);
        let (Some(bi), Some(bo)) = (bin, bout) else { return false };
        let d = self.devs[i].as_mut().unwrap();
        d.kind = Kind::Msc;
        d.iface = iface;
        d.ein = bi.addr;
        d.eout = bo.addr;
        d.mps_in = bi.mps.max(8);
        d.mps_out = bo.mps.max(8);
        d.tog_in = false;
        d.tog_out = false;
        let dci = |e: u8| (e & 0xF) * 2 + (e >> 7);
        found.push(Found { h: Handle { ctrl, slot: i as u8 + 1 }, iface, in_dci: dci(bi.addr), out_dci: dci(bo.addr) });
        true
    }

    /// Look at every port: enumerate new devices, drop the ones that left.
    fn scan(&mut self, ctrl: u8, found: &mut Vec<Found>) {
        for port in 1..=self.hc.num_ports() {
            let connected = self.hc.port_connected(port);
            let known = (0..MAX_DEV).find(|&s| self.devs[s].as_ref().map_or(false, |d| d.dev.port == port));
            match (known, connected) {
                (Some(s), false) => self.remove(ctrl, s),
                (None, true) => self.enumerate(ctrl, port, found),
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------- public API

/// Probe the classic controllers (EHCI first: it hands its low / full speed
/// devices to the OHCI / UHCI companions, which are scanned afterwards),
/// enumerate what is plugged in and bring up keyboards and mass storage.
/// Returns the number of controllers running.  `want_*` = false skips a type.
pub fn init(want_ehci: bool, want_ohci: bool, want_uhci: bool) -> usize {
    let mut n = 0;
    let mut kinds: [bool; MAX_HC] = [false; MAX_HC];
    for (progif, want) in [(0x20u8, want_ehci), (0x10, want_ohci), (0x00, want_uhci)] {
        if !want {
            continue;
        }
        for d in pci::devices() {
            if d.class != 0x0C || d.subclass != 0x03 || d.progif != progif {
                continue;
            }
            if n >= MAX_HC {
                break;
            }
            let hc: Option<Box<dyn Hc>> = match progif {
                0x20 => ehci::probe(d),
                0x10 => ohci::probe(d),
                _ => uhci::probe(d),
            };
            let Some(hc) = hc else { continue };
            let Some(buf) = hal::dma_alloc(1) else { continue };
            *HCS[n].lock() = Some(Core { hc, devs: [const { None }; MAX_DEV], next_addr: 1, buf });
            kinds[n] = progif == 0x20;
            n += 1;
        }
    }
    if n == 0 {
        return 0;
    }
    ANY.store(true, Ordering::Release);
    // Power every port first, then wait once for all of them.
    let mut settle = 0;
    for c in 0..n {
        if let Some(core) = HCS[c].lock().as_mut() {
            settle = settle.max(core.hc.power_ports());
        }
    }
    if settle > 0 {
        hal::delay_ms(settle);
    }
    // EHCI first, then wait for the companions to see what it released.
    let mut handed = false;
    for c in 0..n {
        if kinds[c] {
            handed |= scan_one(c);
        }
    }
    if handed {
        hal::delay_ms(100); // companion connect debounce
    }
    for c in 0..n {
        if !kinds[c] {
            scan_one(c);
        }
    }
    n
}

/// Scan controller `c`; true when it released ports to a companion.
fn scan_one(c: usize) -> bool {
    let mut found = Vec::new();
    let mut handed = false;
    {
        let mut g = HCS[c].lock();
        let Some(core) = g.as_mut() else { return false };
        core.scan(BASE + c as u8, &mut found);
        handed = core.hc.handed_over() || handed;
    }
    attach_found(found);
    handed
}

fn attach_found(found: Vec<Found>) -> usize {
    let mut attached = 0;
    for f in found {
        if usbmsc::attach(&f) {
            attached += 1;
        } else if let Some(mut g) = lock_of(f.h) {
            if let Some(d) = g.as_mut().and_then(|c| c.devs.get_mut(f.h.slot as usize - 1)).and_then(|d| d.as_mut()) {
                d.kind = Kind::Other; // not usable as a disk: inert
            }
        }
    }
    attached
}

fn lock_of(h: Handle) -> Option<crate::lib::spin::Guard<'static, Option<Core>>> {
    let c = h.ctrl.checked_sub(BASE)? as usize;
    let g = HCS.get(c)?.lock();
    if g.is_some() {
        Some(g)
    } else {
        None
    }
}

/// Re-examine the root ports (hot plug is not interrupt driven).  Returns
/// the number of mass storage devices newly attached.
pub fn rescan() -> usize {
    let mut attached = 0;
    let mut handed = false;
    for c in 0..MAX_HC {
        let mut found = Vec::new();
        {
            let mut g = HCS[c].lock();
            let Some(core) = g.as_mut() else { continue };
            core.scan(BASE + c as u8, &mut found);
            handed |= core.hc.handed_over();
        }
        attached += attach_found(found);
    }
    if handed {
        // A port went over to a companion: let it see the device, then scan.
        hal::delay_ms(100);
        for c in 0..MAX_HC {
            let mut found = Vec::new();
            {
                let mut g = HCS[c].lock();
                let Some(core) = g.as_mut() else { continue };
                core.scan(BASE + c as u8, &mut found);
            }
            attached += attach_found(found);
        }
    }
    attached
}

pub fn controllers() -> usize {
    HCS.iter().filter(|c| c.try_lock().map_or(true, |g| g.is_some())).count()
}

/// (handle base, "EHCI" / "OHCI" / "UHCI", port count) per controller.
pub fn controller_info() -> Vec<(u8, &'static str, u8)> {
    let mut v = Vec::new();
    for (c, m) in HCS.iter().enumerate() {
        if let Some(core) = m.lock().as_ref() {
            v.push((BASE + c as u8, core.hc.kind(), core.hc.num_ports()));
        }
    }
    v
}

pub fn list() -> Vec<DevInfo> {
    let mut v = Vec::new();
    for (c, m) in HCS.iter().enumerate() {
        let g = m.lock();
        let Some(core) = g.as_ref() else { continue };
        for (i, d) in core.devs.iter().enumerate() {
            if let Some(d) = d {
                v.push(DevInfo {
                    h: Handle { ctrl: BASE + c as u8, slot: i as u8 + 1 },
                    port: d.dev.port,
                    speed: speed_name(d.dev.speed),
                    vid: d.vid,
                    pid: d.pid,
                    class: class_name(d.class, d.kind),
                });
            }
        }
    }
    v
}

/// Timer tick: collect keyboard reports.  Never waits.
pub fn poll() {
    if !any() {
        return;
    }
    for m in HCS.iter() {
        if let Some(mut g) = m.try_lock() {
            if let Some(core) = g.as_mut() {
                core.hc.int_poll(&mut |cookie, rep| usbhid::on_report(cookie, rep));
            }
        }
    }
}

// ------------------------------------------ routed from xhci::control / bulk

pub fn control(h: Handle, bm: u8, req: u8, val: u16, idx: u16, data: &mut [u8]) -> Result<usize, XErr> {
    if data.len() > 2048 {
        return Err(XErr::Fail(0));
    }
    let mut g = lock_of(h).ok_or(XErr::NoDev)?;
    let core = g.as_mut().unwrap();
    let dev = core.devs.get(h.slot as usize - 1).and_then(|d| d.as_ref()).ok_or(XErr::NoDev)?.dev;
    let buf = core.buf;
    if bm & 0x80 == 0 && !data.is_empty() {
        // SAFETY: bounce page, length checked above.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), buf as *mut u8, data.len()) };
    }
    let n = core.ctl(&dev, bm, req, val, idx, data.len() as u16, CTRL_TMO_MS)?;
    if bm & 0x80 != 0 && n > 0 {
        // SAFETY: as above.
        unsafe { core::ptr::copy_nonoverlapping(buf as *const u8, data.as_mut_ptr(), n.min(data.len())) };
    }
    Ok(n)
}

pub fn bulk(h: Handle, dci: u8, phys: u64, len: usize, dir_in: bool) -> Result<usize, XErr> {
    let mut g = lock_of(h).ok_or(XErr::NoDev)?;
    let core = g.as_mut().unwrap();
    let Core { hc, devs, .. } = core;
    let e = devs.get_mut(h.slot as usize - 1).and_then(|d| d.as_mut()).ok_or(XErr::NoDev)?;
    let (ep, mps) = if dir_in { (e.ein, e.mps_in) } else { (e.eout, e.mps_out) };
    if ep & 0xF != dci / 2 {
        return Err(XErr::NoDev);
    }
    let dev = e.dev;
    let toggle = if dir_in { &mut e.tog_in } else { &mut e.tog_out };
    hc.bulk(&dev, ep, mps, toggle, phys, len)
}

/// CLEAR_FEATURE(ENDPOINT_HALT) on the device; the data toggle restarts at 0.
pub fn clear_halt(h: Handle, dci: u8) -> Result<(), XErr> {
    let ep_addr = (dci / 2) | if dci & 1 != 0 { 0x80 } else { 0 };
    {
        let mut g = lock_of(h).ok_or(XErr::NoDev)?;
        let core = g.as_mut().unwrap();
        let e = core.devs.get_mut(h.slot as usize - 1).and_then(|d| d.as_mut()).ok_or(XErr::NoDev)?;
        if ep_addr & 0x80 != 0 {
            e.tog_in = false;
        } else {
            e.tog_out = false;
        }
    }
    control(h, 0x02, 1, 0, ep_addr as u16, &mut []).map(|_| ())
}
