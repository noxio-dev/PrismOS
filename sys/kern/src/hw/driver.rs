// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Which driver has which PCI function.  A driver gives a table of the devices
// it knows and two functions; `register` calls `probe` for each match that
// nobody has yet, `unregister` calls `remove` for each device it took.  The
// device's interrupts go with it.
//
// The storage and USB drivers built into the kernel find their controllers by
// class, before any module is loaded: `built_in` keeps those out of reach.

use crate::hw::pci::{self, PciDev};
use crate::lib::spin::SpinLock;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_void};

/// `struct km_pci_id`; the table ends with {0, 0}.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PciId {
    pub vendor: u16,
    pub device: u16,
}

/// `struct km_pci_dev`: how a driver names a device.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DevInfo {
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub progif: u8,
    pub revision: u8,
    pub bus: u8,
    pub slot: u8,
    pub func: u8,
    pub irq_line: u8,
}

/// `struct km_pci_driver`.
#[repr(C)]
pub struct PciDriver {
    pub name: *const c_char,
    pub ids: *const PciId,
    /// 0 when the device is taken, with the driver's own pointer for it in
    /// `*data`; a negative errno otherwise.
    pub probe: extern "C" fn(dev: *const DevInfo, data: *mut *mut c_void) -> c_int,
    pub remove: extern "C" fn(dev: *const DevInfo, data: *mut c_void),
}

struct Bound {
    info: DevInfo,
    data: usize,
    /// Address of the `PciDriver`, and of its code.
    driver: usize,
    remove: extern "C" fn(*const DevInfo, *mut c_void),
}

static BOUND: SpinLock<Vec<Bound>> = SpinLock::new(Vec::new());

fn built_in(d: &PciDev) -> bool {
    // AHCI, NVMe, USB host controllers; bridges are nobody's.
    matches!((d.class, d.subclass), (0x01, 0x06) | (0x01, 0x08) | (0x0C, 0x03) | (0x06, _))
}

pub fn info(d: &PciDev) -> DevInfo {
    DevInfo {
        vendor: d.vendor,
        device: d.device,
        class: d.class,
        subclass: d.subclass,
        progif: d.progif,
        revision: d.revision,
        bus: d.bus,
        slot: d.dev,
        func: d.func,
        irq_line: d.irq_line,
    }
}

/// The scanned device a driver means.
pub fn find(i: &DevInfo) -> Option<&'static PciDev> {
    pci::devices().iter().find(|d| (d.bus, d.dev, d.func) == (i.bus, i.slot, i.func))
}

/// Offer every free device in its table to the driver.  Returns how many it
/// took.
///
/// # Safety
/// `drv` points to a valid `PciDriver` whose functions stay callable until
/// `unregister`.
pub unsafe fn register(drv: *const PciDriver) -> i32 {
    let (ids, probe, remove) = ((*drv).ids, (*drv).probe, (*drv).remove);
    let mut taken = 0;
    for d in pci::devices().iter().filter(|d| !built_in(d)) {
        let mut p = ids;
        let known = loop {
            let id = *p;
            if id.vendor == 0 {
                break false;
            }
            if (id.vendor, id.device) == (d.vendor, d.device) {
                break true;
            }
            p = p.add(1);
        };
        let i = info(d);
        if !known || BOUND.lock().iter().any(|b| (b.info.bus, b.info.slot, b.info.func) == (i.bus, i.slot, i.func)) {
            continue;
        }
        let mut data = core::ptr::null_mut();
        if probe(&i, &mut data) == 0 {
            BOUND.lock().push(Bound { info: i, data: data as usize, driver: drv as usize, remove });
            taken += 1;
        } else {
            crate::hw::msi::free_device(i.bus, i.slot, i.func);
        }
    }
    taken
}

pub fn unregister(driver: usize) {
    loop {
        let b = {
            let mut g = BOUND.lock();
            let Some(i) = g.iter().position(|b| b.driver == driver) else { return };
            g.remove(i)
        };
        (b.remove)(&b.info, b.data as *mut c_void);
        crate::hw::msi::free_device(b.info.bus, b.info.slot, b.info.func);
    }
}

/// A driver whose code is in `code` (a module about to be unmapped), if any.
pub fn owned_by(code: core::ops::Range<u64>) -> Option<usize> {
    BOUND.lock().iter().find(|b| code.contains(&(b.remove as usize as u64))).map(|b| b.driver)
}

/// How many devices the driver code in `code` has.
pub fn count(code: core::ops::Range<u64>) -> usize {
    BOUND.lock().iter().filter(|b| code.contains(&(b.remove as usize as u64))).count()
}
