// SPDX-License-Identifier: GPL-3.0-or-later
//
// Host-side tests of the display hand-off in sys/kern/src/boot.rs: the Rust
// mirror must have exactly the layout the loader writes (include/prism/boot.h,
// whose _Static_asserts pin the C side to the same numbers).
//
//   rustc --edition 2021 --test tests/boot_display_host.rs -o /tmp/boot_display_host \
//     && /tmp/boot_display_host --test-threads=1

#![allow(dead_code)]

#[path = "../sys/kern/src/boot.rs"]
mod boot;

use boot::*;
use core::mem::{align_of, size_of};

#[test]
fn layout_matches_the_c_header() {
    assert_eq!(size_of::<Framebuffer>(), 32);
    assert_eq!(size_of::<DisplayMode>(), 32);
    assert_eq!(size_of::<Display>(), 48);
    assert_eq!(size_of::<BootInfo>(), 160); // offsetof(struct prism_bootinfo, display) in C
    assert_eq!(align_of::<BootInfo>(), 8);
    assert_eq!(align_of::<Display>(), 8);
}

/// A boot info followed by its display tail, laid out like the loader does.
#[repr(C)]
struct Blob {
    bi: [u64; 20], // 160 bytes of BootInfo
    disp: Display,
}

fn blob() -> Box<Blob> {
    let mut b: Box<Blob> = Box::new(unsafe { core::mem::zeroed() });
    b.bi[0] = BOOT_MAGIC;
    b.bi[1] = BOOT_VERSION as u64 | (((size_of::<BootInfo>() + size_of::<Display>()) as u64) << 32);
    b
}

fn info(b: &Blob) -> &BootInfo {
    unsafe { BootInfo::from_ptr(b as *const Blob as *const BootInfo) }.expect("valid boot info")
}

fn set_flags(b: &mut Blob, f: u32) {
    // flags is the 2nd u32 of the 3rd u64 (magic, version+size, firmware+flags)
    b.bi[2] = (b.bi[2] & 0xFFFF_FFFF) | ((f as u64) << 32);
}

#[test]
fn no_flag_no_display() {
    let mut b = blob();
    b.disp.size = size_of::<Display>() as u32;
    assert!(info(&b).display().is_none());
}

#[test]
fn an_old_loader_without_the_tail_still_validates() {
    let mut b = blob();
    b.bi[1] = BOOT_VERSION as u64 | ((size_of::<BootInfo>() as u64) << 32); // size says: no tail
    set_flags(&mut b, FLAG_FB);
    let bi = info(&b);
    assert!(bi.display().is_none());
}

#[test]
fn the_flag_without_room_for_the_tail_is_ignored() {
    let mut b = blob();
    b.bi[1] = BOOT_VERSION as u64 | ((size_of::<BootInfo>() as u64) << 32);
    set_flags(&mut b, FLAG_DISPLAY);
    b.disp.size = size_of::<Display>() as u32;
    assert!(info(&b).display().is_none());
}

#[test]
fn a_wrong_tail_size_is_rejected() {
    let mut b = blob();
    set_flags(&mut b, FLAG_DISPLAY);
    b.disp.size = 40;
    assert!(info(&b).display().is_none());
}

#[test]
fn reads_modes_current_native_and_edid() {
    let modes = [
        DisplayMode { id: 0x117, width: 1024, height: 768, bpp: 32, pitch: 4096, flags: DMODE_CURRENT,
                      red_shift: 16, red_bits: 8, green_shift: 8, green_bits: 8, blue_shift: 0, blue_bits: 8, reserved: 0 },
        DisplayMode { id: 0x11b, width: 1920, height: 1080, bpp: 32, pitch: 7680, flags: DMODE_NATIVE,
                      red_shift: 16, red_bits: 8, green_shift: 8, green_bits: 8, blue_shift: 0, blue_bits: 8, reserved: 0 },
    ];
    let edid = [0u8; 128];
    let mut b = blob();
    set_flags(&mut b, FLAG_DISPLAY | FLAG_FB);
    b.disp = Display {
        size: size_of::<Display>() as u32,
        driver: DISP_DRIVER_VBE,
        flags: DISP_EDID_VALID | DISP_MODESET,
        current: 0,
        native: 1,
        mode_count: 2,
        mode_entry_size: size_of::<DisplayMode>() as u32,
        edid_size: 128,
        modes_phys: modes.as_ptr() as u64,
        edid_phys: edid.as_ptr() as u64,
    };
    let d = info(&b).display().expect("display");
    assert_eq!(d.driver, DISP_DRIVER_VBE);
    assert_eq!(d.modes().len(), 2);
    assert_eq!(d.current_mode().map(|m| (m.width, m.height)), Some((1024, 768)));
    assert_eq!(d.native_mode().map(|m| (m.width, m.height)), Some((1920, 1080)));
    assert_eq!(d.edid().len(), 128);
}

#[test]
fn none_and_out_of_range_indices_give_no_mode() {
    let modes = [DisplayMode { id: 1, width: 800, height: 600, bpp: 32, pitch: 3200, flags: 0,
                               red_shift: 16, red_bits: 8, green_shift: 8, green_bits: 8, blue_shift: 0, blue_bits: 8, reserved: 0 }];
    let mut b = blob();
    set_flags(&mut b, FLAG_DISPLAY);
    b.disp = Display {
        size: size_of::<Display>() as u32, driver: DISP_DRIVER_GOP, flags: 0,
        current: DISP_NONE, native: 7, mode_count: 1,
        mode_entry_size: size_of::<DisplayMode>() as u32, edid_size: 0,
        modes_phys: modes.as_ptr() as u64, edid_phys: 0,
    };
    let d = info(&b).display().expect("display");
    assert!(d.current_mode().is_none());
    assert!(d.native_mode().is_none());
    assert!(d.edid().is_empty());
}

#[test]
fn a_mismatched_entry_size_or_huge_count_yields_nothing() {
    let mut b = blob();
    set_flags(&mut b, FLAG_DISPLAY);
    b.disp = Display {
        size: size_of::<Display>() as u32, driver: DISP_DRIVER_GOP, flags: 0,
        current: 0, native: 0, mode_count: 4, mode_entry_size: 24, edid_size: 100,
        modes_phys: 0x1000, edid_phys: 0x2000,
    };
    let d = info(&b).display().expect("display");
    assert!(d.modes().is_empty());        // 24 is not size_of::<DisplayMode>()
    assert!(d.edid().is_empty());         // 100 is not a multiple of 128
    let mut e = *d;
    e.mode_entry_size = 32;
    e.mode_count = 100_000;
    assert!(e.modes().is_empty());        // more than DISPLAY_MAX_MODES
}

#[test]
fn the_root_volume_follows_the_display() {
    #[repr(C)]
    struct Full {
        head: Blob,
        root: Root,
    }
    assert_eq!(size_of::<Root>(), 24);
    let mut f = Full { head: *blob(), root: Root { uuid: [7; 16], lba: 206848 } };
    set_flags(&mut f.head, FLAG_ROOT);
    let info = |f: &Full| unsafe { BootInfo::from_ptr(f as *const Full as *const BootInfo) }.unwrap().root().copied();
    assert!(info(&f).is_none()); // an older loader: `size` has no room for it
    f.head.bi[1] = BOOT_VERSION as u64 | ((size_of::<Full>() as u64) << 32);
    let r = info(&f).expect("root");
    assert_eq!((r.uuid, r.lba), ([7; 16], 206848));
    set_flags(&mut f.head, FLAG_DISPLAY);
    assert!(info(&f).is_none());
}
