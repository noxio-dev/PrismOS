// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// What the kernel offers its modules: the functions of
// sys/modules/include/prismos/module.h, C calling convention, and the table
// the loader resolves names in.  Nothing else of the kernel is reachable.
//
// `ABI` changes when a function or a structure changes in a way an old module
// would not survive; adding a function does not change it.

use crate::hw::driver::{self, DevInfo, PciDriver};
use crate::hw::hal::{self, PAGE};
use crate::hw::msi;
use crate::hw::netdev::{self, NetDev};
use crate::hw::pci;
use core::ffi::{c_int, c_void};

pub const ABI: &str = "1";

/// `struct km_bar`.
#[repr(C)]
pub struct KmBar {
    addr: u64,
    size: u64,
    /// Bit 0: I/O ports, not memory.
    flags: u32,
}

/// One line for the kernel log (and the console with `-v`).
#[no_mangle]
pub unsafe extern "C" fn km_log(text: *const u8, len: usize) {
    let b = core::slice::from_raw_parts(text, len.min(512));
    super::say(alloc::string::String::from_utf8_lossy(b).trim_end());
}

/// Zeroed memory, 16-byte aligned; NULL when there is none.
#[no_mangle]
pub extern "C" fn km_alloc(size: usize) -> *mut c_void {
    let Some(total) = size.checked_add(16) else { return core::ptr::null_mut() };
    let Ok(l) = core::alloc::Layout::from_size_align(total, 16) else { return core::ptr::null_mut() };
    // SAFETY: `total` is not zero; the size is kept in front for km_free.
    unsafe {
        let p = alloc::alloc::alloc_zeroed(l);
        if p.is_null() {
            return core::ptr::null_mut();
        }
        (p as *mut usize).write(total);
        p.add(16) as *mut c_void
    }
}

#[no_mangle]
pub unsafe extern "C" fn km_free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    let p = (p as *mut u8).sub(16);
    let total = (p as *const usize).read();
    alloc::alloc::dealloc(p, core::alloc::Layout::from_size_align_unchecked(total, 16));
}

/// Zeroed, physically contiguous pages for `size` bytes, below 4 GiB.
/// `*bus` is the address to give the device: a driver must not assume it is
/// the pointer's value (it will not be behind an IOMMU).
#[no_mangle]
pub unsafe extern "C" fn km_dma_alloc(size: usize, bus: *mut u64) -> *mut c_void {
    if size == 0 || size > 4 << 20 {
        return core::ptr::null_mut();
    }
    let Some(p) = hal::dma_alloc(size.div_ceil(PAGE)) else { return core::ptr::null_mut() };
    *bus = p;
    p as *mut c_void
}

#[no_mangle]
pub extern "C" fn km_dma_free(p: *mut c_void, size: usize) {
    if !p.is_null() {
        hal::dma_free(p as u64, size.div_ceil(PAGE));
    }
}

/// Uncached mapping of device registers, NULL when it cannot be made.
#[no_mangle]
pub extern "C" fn km_mmio_map(addr: u64, len: u64) -> *mut c_void {
    hal::map_bar(addr, len).map_or(core::ptr::null_mut(), |v| v as *mut c_void)
}

#[no_mangle]
pub unsafe extern "C" fn km_pci_read32(dev: *const DevInfo, off: u8) -> u32 {
    pci::cfg_read32((*dev).bus, (*dev).slot, (*dev).func, off & !3)
}

#[no_mangle]
pub unsafe extern "C" fn km_pci_write32(dev: *const DevInfo, off: u8, v: u32) {
    pci::cfg_write32((*dev).bus, (*dev).slot, (*dev).func, off & !3, v)
}

/// Set bits of the PCI command register (I/O 1, memory 2, bus master 4) and
/// turn the legacy interrupt pin off.
#[no_mangle]
pub unsafe extern "C" fn km_pci_enable(dev: *const DevInfo, bits: u16) {
    if let Some(d) = driver::find(&*dev) {
        d.enable(bits | pci::CMD_INTX_DISABLE);
    }
}

/// 0, or -ENODEV when the device has no such BAR.
#[no_mangle]
pub unsafe extern "C" fn km_pci_bar(dev: *const DevInfo, index: u32, out: *mut KmBar) -> c_int {
    match driver::find(&*dev).and_then(|d| d.bar(index as usize)) {
        Some(b) if b.addr != 0 => {
            *out = KmBar { addr: b.addr, size: b.size, flags: b.io as u32 };
            0
        }
        _ => -19,
    }
}

/// Returns how many devices the driver took (0 is not an error).
#[no_mangle]
pub unsafe extern "C" fn km_pci_register(drv: *const PciDriver) -> c_int {
    driver::register(drv)
}

#[no_mangle]
pub extern "C" fn km_pci_unregister(drv: *const PciDriver) {
    driver::unregister(drv as usize)
}

/// 0, -EBUSY when a network card is in service already, -ENODEV with `nonet`.
#[no_mangle]
pub unsafe extern "C" fn km_net_register(nd: *const NetDev) -> c_int {
    netdev::register(nd)
}

#[no_mangle]
pub extern "C" fn km_net_unregister(nd: *const NetDev) {
    netdev::unregister(nd as usize)
}

/// Have message `index` of the device call `handler(data)`: `kind` 1 for MSI
/// (index 0 only), 2 for MSI-X.  0; -ENODEV when the device has none, -EBUSY
/// when it is taken, or the device uses the other kind.
#[no_mangle]
pub unsafe extern "C" fn km_irq_request(
    dev: *const DevInfo,
    kind: u32,
    index: u32,
    handler: msi::Handler,
    data: *mut c_void,
) -> c_int {
    let kind = match kind {
        1 => msi::Kind::Msi,
        2 => msi::Kind::Msix,
        _ => return -22,
    };
    let (Some(d), Ok(index)) = (driver::find(&*dev), u16::try_from(index)) else { return -22 };
    msi::request(d, kind, index, handler, data).err().unwrap_or(0)
}

/// Once it returns the handler does not run any more.
#[no_mangle]
pub unsafe extern "C" fn km_irq_free(dev: *const DevInfo, index: u32) {
    if let (Some(d), Ok(index)) = (driver::find(&*dev), u16::try_from(index)) {
        msi::free(d, index);
    }
}

/// Frames are waiting: `recv` is called soon.  For interrupt handlers.
#[no_mangle]
pub extern "C" fn km_net_rx(_nd: *const NetDev) {
    crate::net::kick();
}

/// Microseconds since boot.
#[no_mangle]
pub extern "C" fn km_now_us() -> u64 {
    hal::now_us()
}

/// Busy wait.
#[no_mangle]
pub extern "C" fn km_udelay(us: u32) {
    let t0 = hal::now_us();
    while hal::now_us().wrapping_sub(t0) < us as u64 {
        core::hint::spin_loop();
    }
}

#[no_mangle]
pub extern "C" fn km_msleep(ms: u32) {
    hal::delay_ms(ms as u64)
}

/// A module's own fatal error (the panic handler of the Rust ones).
#[no_mangle]
pub unsafe extern "C" fn km_panic(text: *const u8, len: usize) -> ! {
    let b = core::slice::from_raw_parts(text, len.min(512));
    panic!("module: {}", alloc::string::String::from_utf8_lossy(b));
}

#[cfg(target_arch = "x86_64")]
extern "C" {
    fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8;
    fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8;
    fn memset(d: *mut u8, c: c_int, n: usize) -> *mut u8;
}

/// Address of an exported symbol.
#[cfg(target_arch = "x86_64")]
pub fn symbol(name: &str) -> Option<u64> {
    macro_rules! table {
        ($($f:path),* $(,)?) => {
            match name { $(n if n == last(stringify!($f)) => Some($f as *const () as u64),)* _ => None }
        };
    }
    fn last(s: &str) -> &str {
        s.rsplit([':', ' ']).next().unwrap_or(s)
    }
    table!(
        km_log, km_alloc, km_free, km_dma_alloc, km_dma_free, km_mmio_map, km_pci_read32, km_pci_write32,
        km_pci_enable, km_pci_bar, km_pci_register, km_pci_unregister, km_net_register, km_net_unregister,
        km_irq_request, km_irq_free, km_net_rx,
        km_now_us, km_udelay, km_msleep, km_panic, memcpy, memmove, memset, crate::memcmp, crate::bcmp,
    )
}
