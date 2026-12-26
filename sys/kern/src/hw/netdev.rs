// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The network card, whatever its driver: what `net/` talks to.  A driver, in
// the kernel or in a module, fills a `NetDev` and registers it (`km_net_register`,
// sys/modules/include/prismos/module.h); its functions are only called with
// `DEV` locked, never two at once.  The stack has one interface, so the first
// card registered is the one in use.
//
// Lock order: `NET` (net/mod.rs), then `DEV`.

use crate::lib::spin::SpinLock;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_long, c_void, CStr};

/// `struct km_netdev`.
#[repr(C)]
pub struct NetDev {
    pub name: *const c_char,
    pub data: *mut c_void,
    pub mac: [u8; 6],
    /// 0, or a negative errno.
    pub send: extern "C" fn(data: *mut c_void, frame: *const u8, len: usize) -> c_int,
    /// Length of the frame, 0 when there is none, negative for a bad frame.
    pub recv: extern "C" fn(data: *mut c_void, buf: *mut u8, cap: usize) -> c_long,
    /// Optional: log what the card can tell about itself.  Nobody answers us.
    pub report: Option<extern "C" fn(data: *mut c_void)>,
}

const FRAME_MAX: usize = 2048;

struct Dev {
    /// The driver's own structure: what identifies it to `unregister`.
    id: usize,
    name: String,
    data: *mut c_void,
    mac: [u8; 6],
    send: extern "C" fn(*mut c_void, *const u8, usize) -> c_int,
    recv: extern "C" fn(*mut c_void, *mut u8, usize) -> c_long,
    report: Option<extern "C" fn(*mut c_void)>,
    buf: Box<[u8; FRAME_MAX]>,
    sent: u64,
    received: u64,
    dropped: u64,
}

// SAFETY: `data` belongs to the driver, which only sees it with DEV locked.
unsafe impl Send for Dev {}

static DEV: SpinLock<Option<Dev>> = SpinLock::new(None);

/// Take `nd` into service and bring the interface up.
///
/// # Safety
/// `nd` points to a valid `NetDev` whose functions stay callable until
/// `unregister`.
pub unsafe fn register(nd: *const NetDev) -> i32 {
    if !crate::net::enabled() {
        return -19; // ENODEV: `nonet` on the command line
    }
    let d = &*nd;
    let name = String::from(CStr::from_ptr(d.name).to_str().unwrap_or("?"));
    {
        let mut g = DEV.lock();
        if g.is_some() {
            return -16; // EBUSY
        }
        *g = Some(Dev {
            id: nd as usize,
            name: name.clone(),
            data: d.data,
            mac: d.mac,
            send: d.send,
            recv: d.recv,
            report: d.report,
            buf: Box::new([0; FRAME_MAX]),
            sent: 0,
            received: 0,
            dropped: 0,
        });
    }
    crate::net::attach(&name, d.mac);
    0
}

/// Take the card out of service: once this returns its driver is not called.
pub fn unregister(id: usize) {
    if DEV.lock().as_ref().is_some_and(|d| d.id == id) {
        crate::net::detach();
        *DEV.lock() = None;
    }
}

/// The card whose code is in `code` (a module about to be unmapped), if any.
pub fn owned_by(code: core::ops::Range<u64>) -> Option<usize> {
    DEV.lock().as_ref().filter(|d| code.contains(&(d.send as usize as u64))).map(|d| d.id)
}

/// (frames sent, received, dropped) since the card was registered.
pub fn stats() -> Option<(u64, u64, u64)> {
    DEV.lock().as_ref().map(|d| (d.sent, d.received, d.dropped))
}

/// Have the driver log the card's state.
pub fn report() {
    if let Some(d) = DEV.lock().as_mut() {
        if let Some(f) = d.report {
            f(d.data);
        }
    }
}

/// The driver's name for the card.
pub fn name() -> Option<String> {
    DEV.lock().as_ref().map(|d| d.name.clone())
}

/// Transmit one Ethernet frame (without FCS).  A frame that cannot leave is
/// dropped, like on the wire; false then (no cable, mostly).
pub fn send(frame: &[u8]) -> bool {
    let mut g = DEV.lock();
    let Some(d) = g.as_mut() else { return false };
    let ok = (d.send)(d.data, frame.as_ptr(), frame.len()) == 0;
    if ok {
        d.sent += 1;
    } else {
        d.dropped += 1;
    }
    ok
}

/// Take the next received frame, if one is waiting.  Never blocks.
pub fn recv() -> Option<Vec<u8>> {
    let mut g = DEV.lock();
    let d = g.as_mut()?;
    for _ in 0..16 {
        let n = (d.recv)(d.data, d.buf.as_mut_ptr(), FRAME_MAX);
        if n == 0 {
            return None;
        }
        if n > 0 && n as usize <= FRAME_MAX {
            d.received += 1;
            return Some(d.buf[..n as usize].to_vec());
        }
        d.dropped += 1;
    }
    None
}
