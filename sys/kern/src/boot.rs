// SPDX-License-Identifier: GPL-3.0-or-later
//
// Rust mirror of include/prism/boot.h: the boot protocol between the PrismOS
// loader (BIOS and UEFI) and the kernel.  Keep both files in sync.

#![allow(dead_code)]

use core::ffi::CStr;

pub const BOOT_MAGIC: u64 = 0x4F4F_424D_5349_5250; // "PRISMBOO"
pub const BOOT_VERSION: u32 = 1;

pub const FW_BIOS: u32 = 1;
pub const FW_UEFI: u32 = 2;
pub const FW_DEVICE_TREE: u32 = 3;
pub const FW_QEMU: u32 = 4;

pub const FLAG_FB: u32 = 1 << 0;
pub const FLAG_VGATEXT: u32 = 1 << 1;
/// `BootInfo::display()` is valid (the loader ran its boot-time KMS).
pub const FLAG_DISPLAY: u32 = 1 << 2;
/// `BootInfo::root()` is valid (the kernel came from an ext4 volume).
pub const FLAG_ROOT: u32 = 1 << 3;

pub const MEM_USABLE: u32 = 1;
pub const MEM_RESERVED: u32 = 2;
pub const MEM_ACPI_RECL: u32 = 3;
pub const MEM_ACPI_NVS: u32 = 4;
pub const MEM_BAD: u32 = 5;
pub const MEM_LOADER: u32 = 6;
pub const MEM_KERNEL: u32 = 7;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MmapEntry {
    pub base: u64,
    pub length: u64,
    pub kind: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Module {
    pub phys: u64,
    pub size: u64,
    pub name: [u8; 32],
    pub kind: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub addr: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bpp: u32,
    pub red_shift: u8,
    pub red_bits: u8,
    pub green_shift: u8,
    pub green_bits: u8,
    pub blue_shift: u8,
    pub blue_bits: u8,
    pub reserved: u16,
}

/// Display hand-off ("boot-time KMS"): what the loader found, what it chose.
pub const DISPLAY_MAX_MODES: usize = 256;
pub const EDID_MAX: usize = 512;
/// "No mode" in `Display::current` / `Display::native`.
pub const DISP_NONE: u32 = 0xFFFF_FFFF;

pub const DMODE_CURRENT: u32 = 1 << 0;
pub const DMODE_NATIVE: u32 = 1 << 1;

pub const DISP_DRIVER_NONE: u32 = 0;
pub const DISP_DRIVER_GOP: u32 = 1;
pub const DISP_DRIVER_VBE: u32 = 2;

pub const DISP_EDID_VALID: u32 = 1 << 0;
pub const DISP_EDID_OVERRIDE: u32 = 1 << 1;
pub const DISP_MODESET: u32 = 1 << 2;
pub const DISP_FALLBACK: u32 = 1 << 3;

/// One mode the firmware can drive (always 32 bpp).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DisplayMode {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    pub pitch: u32,
    pub flags: u32,
    pub red_shift: u8,
    pub red_bits: u8,
    pub green_shift: u8,
    pub green_bits: u8,
    pub blue_shift: u8,
    pub blue_bits: u8,
    pub reserved: u16,
}

/// The tail of the boot info, right after `BootInfo` (see `BootInfo::display`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Display {
    pub size: u32,
    pub driver: u32,
    pub flags: u32,
    pub current: u32,
    pub native: u32,
    pub mode_count: u32,
    pub mode_entry_size: u32,
    pub edid_size: u32,
    pub modes_phys: u64,
    pub edid_phys: u64,
}

impl Display {
    /// The modes the firmware offered, in its own order.
    pub fn modes(&self) -> &[DisplayMode] {
        if self.modes_phys == 0
            || self.mode_entry_size as usize != core::mem::size_of::<DisplayMode>()
            || self.mode_count as usize > DISPLAY_MAX_MODES
        {
            return &[];
        }
        // SAFETY: loader memory (identity mapped), kept intact like the memory map.
        unsafe { core::slice::from_raw_parts(self.modes_phys as *const DisplayMode, self.mode_count as usize) }
    }

    /// The mode the loader left the screen in.
    pub fn current_mode(&self) -> Option<&DisplayMode> {
        self.modes().get(self.current as usize)
    }

    /// The monitor's preferred mode (from its EDID), when it is among the modes.
    pub fn native_mode(&self) -> Option<&DisplayMode> {
        self.modes().get(self.native as usize)
    }

    /// The monitor's EDID (a multiple of 128 bytes), empty when there is none.
    pub fn edid(&self) -> &[u8] {
        if self.edid_phys == 0 || self.edid_size == 0 || self.edid_size as usize > EDID_MAX || self.edid_size % 128 != 0 {
            return &[];
        }
        // SAFETY: as above.
        unsafe { core::slice::from_raw_parts(self.edid_phys as *const u8, self.edid_size as usize) }
    }
}

/// The ext4 volume the loader read the kernel from (after `Display`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Root {
    pub uuid: [u8; 16],
    /// Its first 512-byte sector, to tell two copies of a disk apart.
    pub lba: u64,
}

#[repr(C)]
pub struct BootInfo {
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    pub firmware: u32,
    pub flags: u32,
    pub kernel_phys: u64,
    pub kernel_virt: u64,
    pub kernel_size: u64,
    pub mmap_phys: u64,
    pub mmap_count: u32,
    pub mmap_entry_size: u32,
    pub modules_phys: u64,
    pub module_count: u32,
    pub module_entry_size: u32,
    pub cmdline_phys: u64,
    pub env_phys: u64,
    pub rsdp_phys: u64,
    pub smbios_phys: u64,
    pub efi_system_table: u64,
    pub pml4_phys: u64,
    pub fb: Framebuffer,
}

impl BootInfo {
    /// Validate the structure handed over by the loader.
    ///
    /// # Safety
    /// `ptr` must be the pointer received from the loader.
    pub unsafe fn from_ptr<'a>(ptr: *const BootInfo) -> Option<&'a BootInfo> {
        if ptr.is_null() {
            return None;
        }
        let bi = &*ptr;
        if bi.magic != BOOT_MAGIC || bi.version != BOOT_VERSION {
            return None;
        }
        if (bi.size as usize) < core::mem::size_of::<BootInfo>() {
            return None;
        }
        Some(bi)
    }

    /// The display hand-off, when the loader provided one.  It sits right after
    /// this structure; `from_ptr` deliberately does not require it, so a kernel
    /// still boots from a loader that predates it.
    pub fn display(&self) -> Option<&Display> {
        let need = core::mem::size_of::<BootInfo>() + core::mem::size_of::<Display>();
        if self.flags & FLAG_DISPLAY == 0 || (self.size as usize) < need {
            return None;
        }
        // SAFETY: `size` says the loader wrote the tail, in the same allocation.
        let d = unsafe {
            &*((self as *const BootInfo as *const u8).add(core::mem::size_of::<BootInfo>()) as *const Display)
        };
        if d.size as usize != core::mem::size_of::<Display>() {
            return None;
        }
        Some(d)
    }

    /// The volume to mount on "/", when the loader named one.
    pub fn root(&self) -> Option<&Root> {
        let at = core::mem::size_of::<BootInfo>() + core::mem::size_of::<Display>();
        if self.flags & FLAG_ROOT == 0 || (self.size as usize) < at + core::mem::size_of::<Root>() {
            return None;
        }
        // SAFETY: `size` says the loader wrote the tail, in the same allocation.
        Some(unsafe { &*((self as *const BootInfo as *const u8).add(at) as *const Root) })
    }

    pub fn firmware_name(&self) -> &'static str {
        match self.firmware {
            FW_BIOS => "BIOS",
            FW_UEFI => "UEFI",
            FW_DEVICE_TREE => "Device Tree",
            FW_QEMU => "QEMU virt",
            _ => "unknown",
        }
    }

    pub fn memory_map(&self) -> &[MmapEntry] {
        if self.mmap_phys == 0 || self.mmap_entry_size as usize != core::mem::size_of::<MmapEntry>() {
            return &[];
        }
        // SAFETY: the loader maps the table (identity) and keeps it intact.
        unsafe { core::slice::from_raw_parts(self.mmap_phys as *const MmapEntry, self.mmap_count as usize) }
    }

    pub fn modules(&self) -> &[Module] {
        if self.modules_phys == 0 || self.module_entry_size as usize != core::mem::size_of::<Module>() {
            return &[];
        }
        // SAFETY: as above.
        unsafe { core::slice::from_raw_parts(self.modules_phys as *const Module, self.module_count as usize) }
    }

    pub fn cmdline(&self) -> &str {
        if self.cmdline_phys == 0 {
            return "";
        }
        // SAFETY: the loader stores a NUL terminated string.
        unsafe { CStr::from_ptr(self.cmdline_phys as *const core::ffi::c_char) }
            .to_str()
            .unwrap_or("")
    }

    /// Total usable RAM in bytes (usable + reclaimable loader memory).
    pub fn usable_bytes(&self) -> u64 {
        self.memory_map()
            .iter()
            .filter(|e| e.kind == MEM_USABLE || e.kind == MEM_LOADER)
            .map(|e| e.length)
            .sum()
    }
}
