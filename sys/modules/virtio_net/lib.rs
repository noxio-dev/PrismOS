// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// virtio_net.kmod: driver.rs as a module.

#![no_std]

#[path = "../kmod.rs"]
pub mod kmod;
pub mod driver;

modinfo!(
    "abi=1",
    "name=virtio_net",
    "license=GPL-3.0-or-later",
    "description=virtio network card (QEMU), legacy interface",
);

#[used]
#[link_section = ".modinfo"]
static LEGACY: [u8; 14] = kmod::pci_alias(driver::IDS[0]);
#[used]
#[link_section = ".modinfo"]
static MODERN: [u8; 14] = kmod::pci_alias(driver::IDS[1]);

#[no_mangle]
pub extern "C" fn km_init() -> core::ffi::c_int {
    driver::init();
    0
}

#[no_mangle]
pub extern "C" fn km_exit() {
    driver::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut l = kmod::Line::new();
    let _ = core::fmt::write(&mut l, format_args!("virtio_net: {}", info));
    // SAFETY: the pointer and the length of one slice.
    unsafe { kmod::km_panic(l.bytes().as_ptr(), l.bytes().len()) }
}
