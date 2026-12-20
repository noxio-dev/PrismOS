// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// arm64 entry point.  Booted by QEMU `-kernel` (or any loader following the
// Linux arm64 boot protocol): MMU off, x0 = physical address of the DTB, at
// EL1 or EL2.  Only CPU 0 continues; the others park until arch::smp exists.
//
// _arm64_start:  park secondaries -> drop EL2 to EL1 -> stack -> zero .bss
//                -> arm64_early(dtb)

use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use crate::boot::{BootInfo, Framebuffer, MmapEntry, BOOT_MAGIC, BOOT_VERSION, FW_DEVICE_TREE, FW_QEMU, MEM_USABLE, FLAG_FB};

const FB_ADDR: u64 = 0x4300_0000;
const FB_WIDTH: u32 = 1920;
const FB_HEIGHT: u32 = 1080;
const FB_PITCH: u32 = FB_WIDTH * 4;

static mut ARM64_MMAP: [MmapEntry; 2] = [
    MmapEntry { base: 0x4000_0000, length: 0x0100_0000, kind: MEM_USABLE, reserved: 0 },
    MmapEntry { base: 0x4200_0000, length: 0x0c00_0000, kind: MEM_USABLE, reserved: 0 },
];

static mut ARM64_BOOT_INFO: BootInfo = BootInfo {
    magic: BOOT_MAGIC, version: BOOT_VERSION, size: core::mem::size_of::<BootInfo>() as u32,
    firmware: FW_QEMU, flags: FLAG_FB, kernel_phys: 0, kernel_virt: 0, kernel_size: 0,
    mmap_phys: 0, mmap_count: 2, mmap_entry_size: core::mem::size_of::<MmapEntry>() as u32,
    modules_phys: 0, module_count: 0, module_entry_size: 0, cmdline_phys: 0, env_phys: 0,
    rsdp_phys: 0, smbios_phys: 0, efi_system_table: 0, pml4_phys: 0,
    fb: Framebuffer { addr: FB_ADDR, width: FB_WIDTH, height: FB_HEIGHT, pitch: FB_PITCH, bpp: 32,
        red_shift: 16, red_bits: 8, green_shift: 8, green_bits: 8,
        blue_shift: 0, blue_bits: 8, reserved: 0 },
};

static mut ARM64_CMDLINE: [u8; 1024] = [0; 1024];
// QEMU's direct ELF loader enters with x0=0. When the machine exposes its
// generated FDT through fw_cfg, stage it here and parse it with the same
// bounded parser used for the normal arm64 boot protocol handoff.
static mut FWCFG_DTB: [u8; 1024 * 1024] = [0; 1024 * 1024];
static DTB_VALID: AtomicBool = AtomicBool::new(false);
static QEMU_VIRT: AtomicBool = AtomicBool::new(false);
static DTB_ADDR: AtomicUsize = AtomicUsize::new(0);
// 1=null pointer, 2=bad magic, 3=bad header bounds, 4=bad structure,
// 5=no usable memory node, 6=no FDT provided through fw_cfg, 0=valid.
static DTB_ERROR: AtomicUsize = AtomicUsize::new(0);
static UART_BASE: AtomicUsize = AtomicUsize::new(0x0900_0000);
static MAILBOX_BASE: AtomicUsize = AtomicUsize::new(0);
static GICD_BASE: AtomicUsize = AtomicUsize::new(0x0800_0000);
static GICR_BASE: AtomicUsize = AtomicUsize::new(0x080A_0000);
static GICC_BASE: AtomicUsize = AtomicUsize::new(0x0801_0000);
static GIC_VERSION: AtomicU8 = AtomicU8::new(0);
static TIMER_PPI: AtomicUsize = AtomicUsize::new(27);
static CPU_COUNT: AtomicUsize = AtomicUsize::new(4);
static CPU_IDS: [AtomicU64; 8] = [const { AtomicU64::new(u64::MAX) }; 8];

pub fn dtb_valid() -> bool { DTB_VALID.load(Ordering::Acquire) }
pub fn qemu_virt() -> bool { QEMU_VIRT.load(Ordering::Acquire) }
pub fn dtb_diagnostic() -> (usize, usize) {
    (DTB_ADDR.load(Ordering::Relaxed), DTB_ERROR.load(Ordering::Relaxed))
}
pub fn uart_base() -> usize { UART_BASE.load(Ordering::Acquire) }
pub fn mailbox_base() -> usize { MAILBOX_BASE.load(Ordering::Acquire) }
pub fn gic_bases() -> (usize, usize, usize, u8) {
    (GICD_BASE.load(Ordering::Acquire), GICR_BASE.load(Ordering::Acquire),
     GICC_BASE.load(Ordering::Acquire), GIC_VERSION.load(Ordering::Acquire))
}
pub fn timer_ppi() -> usize { TIMER_PPI.load(Ordering::Acquire) }
pub fn cpu_count() -> usize { CPU_COUNT.load(Ordering::Acquire) }
pub fn cpu_id(index: usize) -> u64 {
    CPU_IDS.get(index).map_or(index as u64, |id| {
        let value = id.load(Ordering::Acquire);
        if value == u64::MAX { index as u64 } else { value }
    })
}

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
    static __framebuffer_start: u8;
}

/// Construct the common loader hand-off for the QEMU virt direct boot.
/// The two usable extents exclude the image/heap and the top 32 MiB where
/// QEMU places its DTB and firmware data.
pub fn boot_info() -> &'static BootInfo {
    unsafe {
        let bi = core::ptr::addr_of_mut!(ARM64_BOOT_INFO);
        (*bi).kernel_phys = core::ptr::addr_of!(__kernel_start) as u64;
        (*bi).kernel_virt = (*bi).kernel_phys;
        (*bi).kernel_size = core::ptr::addr_of!(__kernel_end) as u64 - (*bi).kernel_phys;
        (*bi).mmap_phys = core::ptr::addr_of!(ARM64_MMAP) as u64;
        &*bi
    }
}

fn be32(p: *const u8) -> u32 {
    unsafe { u32::from_be_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]) }
}

fn be_cells(p: *const u8, cells: u32) -> u64 {
    let mut value = 0u64;
    for i in 0..cells.min(2) {
        value = (value << 32) | be32(unsafe { p.add(i as usize * 4) }) as u64;
    }
    value
}

/// Read a flattened device tree passed according to the arm64 boot protocol.
/// Some QEMU direct ELF boots pass x0=0; those use `parse_dtb_sized` after
/// retrieving a bounded file through fw_cfg instead.
pub fn parse_dtb(dtb: usize) -> bool {
    parse_dtb_sized(dtb, usize::MAX)
}

fn parse_dtb_sized(dtb: usize, available: usize) -> bool {
    DTB_ADDR.store(dtb, Ordering::Relaxed);
    if dtb == 0 { DTB_ERROR.store(1, Ordering::Release); return false; }
    let base = dtb as *const u8;
    if be32(base) != 0xD00D_FEED { DTB_ERROR.store(2, Ordering::Release); return false; }
    let total = be32(unsafe { base.add(4) }) as usize;
    let struct_off = be32(unsafe { base.add(8) }) as usize;
    let strings_off = be32(unsafe { base.add(12) }) as usize;
    let strings_len = be32(unsafe { base.add(32) }) as usize;
    let struct_len = be32(unsafe { base.add(36) }) as usize;
    if total < 40 || total > available || struct_off.checked_add(struct_len).is_none_or(|x| x > total)
        || strings_off.checked_add(strings_len).is_none_or(|x| x > total) {
        DTB_ERROR.store(3, Ordering::Release);
        return false;
    }

    let mut mem_base = 0u64;
    let mut mem_size = 0u64;
    let mut memory_found = false;
    let mut chosen = [false; 16];
    let mut memory = [false; 16];
    let mut cpus = [false; 16];
    let mut cpu_node = [false; 16];
    let mut cpu_enabled = [true; 16];
    let mut cpu_reg = [u64::MAX; 16];
    let mut pl011 = [false; 16];
    let mut gicv2 = [false; 16];
    let mut gicv3 = [false; 16];
    let mut timer = [false; 16];
    let mut node_reg = [0u64; 16];
    let mut node_reg2 = [0u64; 16];
    let mut soc_bus = [false; 16];
    let mut addr_cells = [2u32; 16];
    let mut size_cells = [2u32; 16];
    let (mut soc_child_base, mut soc_parent_base, mut soc_range_size) = (0u64, 0u64, 0u64);
    let mut soc_ranges_valid = false;
    let mut cpu_count = 0usize;
    let (mut depth, mut off) = (0usize, 0usize);
    while off + 4 <= struct_len {
        let token = be32(unsafe { base.add(struct_off + off) });
        off += 4;
        match token {
            1 => { // FDT_BEGIN_NODE
                let start = off;
                while off < struct_len && unsafe { *base.add(struct_off + off) } != 0 { off += 1; }
                if off >= struct_len || depth + 1 >= chosen.len() {
                    DTB_ERROR.store(4, Ordering::Release);
                    return false;
                }
                let name = unsafe { core::slice::from_raw_parts(base.add(struct_off + start), off - start) };
                off = (off + 4) & !3;
                let parent = depth;
                depth += 1;
                chosen[depth] = chosen[parent] || (parent == 1 && name == b"chosen");
                memory[depth] = memory[parent] || (parent == 1 && (name == b"memory" || name.starts_with(b"memory@")));
                cpus[depth] = cpus[parent] || (parent == 1 && name == b"cpus");
                soc_bus[depth] = parent == 1 && name.starts_with(b"soc@");
                cpu_node[depth] = cpus[parent] && (name == b"cpu" || name.starts_with(b"cpu@"));
                cpu_enabled[depth] = true;
                pl011[depth] = false;
                gicv2[depth] = false;
                gicv3[depth] = false;
                timer[depth] = false;
                node_reg[depth] = 0;
                node_reg2[depth] = 0;
                cpu_reg[depth] = u64::MAX;
                addr_cells[depth] = addr_cells[parent];
                size_cells[depth] = size_cells[parent];
            }
            2 => {
                if depth == 0 { break; }
                if cpu_node[depth] && cpu_enabled[depth] && cpu_count < CPU_IDS.len() {
                    CPU_IDS[cpu_count].store(cpu_reg[depth], Ordering::Relaxed);
                    cpu_count += 1;
                }
                depth -= 1;
            }
            3 => { // FDT_PROP
                if off + 8 > struct_len { DTB_ERROR.store(4, Ordering::Release); return false; }
                let len = be32(unsafe { base.add(struct_off + off) }) as usize;
                let nameoff = be32(unsafe { base.add(struct_off + off + 4) }) as usize;
                off += 8;
                if off.checked_add(len).is_none_or(|x| x > struct_len) || nameoff >= strings_len {
                    DTB_ERROR.store(4, Ordering::Release);
                    return false;
                }
                let val = unsafe { base.add(struct_off + off) };
                let namep = unsafe { base.add(strings_off + nameoff) };
                let mut namelen = 0;
                while nameoff + namelen < strings_len && unsafe { *namep.add(namelen) } != 0 { namelen += 1; }
                let name = unsafe { core::slice::from_raw_parts(namep, namelen) };
                if name == b"#address-cells" && len >= 4 { addr_cells[depth] = be32(val); }
                if name == b"#size-cells" && len >= 4 { size_cells[depth] = be32(val); }
                if name == b"ranges" && soc_bus[depth] {
                    let parent_ac = addr_cells[depth.saturating_sub(1)] as usize;
                    // Some DTBs emit `ranges` before the bus's
                    // #address-cells/#size-cells properties. BCM2712's
                    // single 16-byte entry is unambiguously 1/2/1 cells.
                    let (child_ac, sc) = if len == 16 && parent_ac == 2 {
                        (1usize, 1usize)
                    } else {
                        (addr_cells[depth] as usize, size_cells[depth] as usize)
                    };
                    let stride = (child_ac + parent_ac + sc) * 4;
                    if stride != 0 && len >= stride {
                        soc_child_base = be_cells(val, child_ac as u32);
                        soc_parent_base = be_cells(unsafe { val.add(child_ac * 4) }, parent_ac as u32);
                        soc_range_size = be_cells(unsafe { val.add((child_ac + parent_ac) * 4) }, sc as u32);
                        soc_ranges_valid = soc_range_size != 0;
                    }
                }
                if chosen[depth] && name == b"bootargs" {
                    let n = len.min(1023);
                    unsafe {
                        let dst = core::ptr::addr_of_mut!(ARM64_CMDLINE).cast::<u8>();
                        core::ptr::copy_nonoverlapping(val, dst, n);
                        *dst.add(n) = 0;
                    }
                }
                if name == b"status" && cpu_node[depth] {
                    cpu_enabled[depth] = len >= 5 && unsafe { core::slice::from_raw_parts(val, len).starts_with(b"okay\0") };
                }
                if name == b"reg" {
                    let ac = addr_cells[depth.saturating_sub(1)];
                    let sc = size_cells[depth.saturating_sub(1)];
                    let stride = (ac + sc) as usize * 4;
                    if stride != 0 && len >= stride {
                        let translate_soc = |address: u64| {
                            if depth > 1 && soc_bus[depth - 1] && soc_ranges_valid
                                && address >= soc_child_base
                                && address - soc_child_base < soc_range_size {
                                soc_parent_base + (address - soc_child_base)
                            } else {
                                address
                            }
                        };
                        node_reg[depth] = translate_soc(be_cells(val, ac));
                        if len >= stride * 2 {
                            node_reg2[depth] = translate_soc(be_cells(unsafe { val.add(stride) }, ac));
                        }
                        if memory[depth] {
                            mem_base = node_reg[depth];
                            mem_size = be_cells(unsafe { val.add(ac as usize * 4) }, sc);
                            memory_found = true;
                        }
                        if cpu_node[depth] { cpu_reg[depth] = node_reg[depth]; }
                        if pl011[depth] { UART_BASE.store(node_reg[depth] as usize, Ordering::Relaxed); }
                        if gicv2[depth] {
                            GICD_BASE.store(node_reg[depth] as usize, Ordering::Relaxed);
                            GICC_BASE.store(node_reg2[depth] as usize, Ordering::Relaxed);
                            GIC_VERSION.store(2, Ordering::Relaxed);
                        }
                        if gicv3[depth] {
                            GICD_BASE.store(node_reg[depth] as usize, Ordering::Relaxed);
                            GICR_BASE.store(node_reg2[depth] as usize, Ordering::Relaxed);
                            GIC_VERSION.store(3, Ordering::Relaxed);
                        }
                    }
                }
                if name == b"compatible" {
                    let bytes = unsafe { core::slice::from_raw_parts(val, len) };
                    let has = |needle: &[u8]| bytes.split(|&b| b == 0).any(|s| s == needle);
                    if depth == 1 {
                        QEMU_VIRT.store(has(b"linux,dummy-virt"), Ordering::Relaxed);
                    }
                    pl011[depth] = has(b"arm,pl011");
                    if has(b"brcm,bcm2835-mbox") && node_reg[depth] != 0 {
                        MAILBOX_BASE.store(node_reg[depth] as usize, Ordering::Relaxed);
                    }
                    gicv2[depth] = has(b"arm,cortex-a15-gic") || has(b"arm,gic-400");
                    gicv3[depth] = has(b"arm,gic-v3");
                    timer[depth] = has(b"arm,armv8-timer") || has(b"arm,armv7-timer");
                    if pl011[depth] && node_reg[depth] != 0 { UART_BASE.store(node_reg[depth] as usize, Ordering::Relaxed); }
                    if gicv2[depth] && node_reg[depth] != 0 {
                        GICD_BASE.store(node_reg[depth] as usize, Ordering::Relaxed);
                        GICC_BASE.store(node_reg2[depth] as usize, Ordering::Relaxed);
                        GIC_VERSION.store(2, Ordering::Relaxed);
                    }
                    if gicv3[depth] && node_reg[depth] != 0 {
                        GICD_BASE.store(node_reg[depth] as usize, Ordering::Relaxed);
                        GICR_BASE.store(node_reg2[depth] as usize, Ordering::Relaxed);
                        GIC_VERSION.store(3, Ordering::Relaxed);
                    }
                }
                if timer[depth] && name == b"interrupts" && len >= 36 {
                    // arm,armv8-timer lists virtual timer as the third PPI tuple.
                    let number = be32(unsafe { val.add(7 * 4) });
                    if number < 32 { TIMER_PPI.store((16 + number) as usize, Ordering::Relaxed); }
                }
                off = (off + len + 3) & !3;
            }
            4 => {}
            9 => break,
            _ => { DTB_ERROR.store(4, Ordering::Release); return false; },
        }
    }
    if memory_found && mem_size > 64 * 1024 * 1024 {
        unsafe {
            ARM64_MMAP[0] = MmapEntry { base: mem_base, length: 16 * 1024 * 1024, kind: MEM_USABLE, reserved: 0 };
            ARM64_MMAP[1] = MmapEntry {
                base: mem_base + 32 * 1024 * 1024,
                length: mem_size - 64 * 1024 * 1024,
                kind: MEM_USABLE,
                reserved: 0,
            };
            (*core::ptr::addr_of_mut!(ARM64_BOOT_INFO)).cmdline_phys = core::ptr::addr_of!(ARM64_CMDLINE) as u64;
        }
    }
    let _ = parse_fwcfg_cmdline();
    // Raspberry Pi DTBs commonly describe RAM starting at physical address 0.
    // Presence of a valid memory node, rather than a nonzero base, determines
    // whether the DTB supplied usable RAM information.
    let valid = memory_found && mem_size != 0;
    if cpu_count != 0 { CPU_COUNT.store(cpu_count, Ordering::Relaxed); }
    DTB_VALID.store(valid, Ordering::Release);
    DTB_ERROR.store(if valid { 0 } else { 5 }, Ordering::Release);
    if valid {
        unsafe { core::ptr::addr_of_mut!(ARM64_BOOT_INFO.firmware).write(FW_DEVICE_TREE); }
    }
    valid
}

/// QEMU's direct ELF loader does not populate x0 with an FDT. Accept an
/// explicit boot argument through `-fw_cfg name=opt/prismos/cmdline,string=…`.
pub fn parse_fwcfg_cmdline() -> bool {
    let cmdline = unsafe { core::ptr::addr_of!(ARM64_CMDLINE).cast::<u8>() };
    if unsafe { *cmdline } != 0 { return true; }
    let out = unsafe { core::slice::from_raw_parts_mut(cmdline as *mut u8, 1024) };
    let Some(n) = fwcfg_read_file(b"opt/prismos/cmdline", out) else { return false; };
    if n == 0 { return false; }
    let end = n.min(1023);
    out[end] = 0;
    unsafe { (*core::ptr::addr_of_mut!(ARM64_BOOT_INFO)).cmdline_phys = cmdline as u64; }
    true
}

#[repr(C, align(8))]
struct FwCfgDma {
    control_be: u32,
    length_be: u32,
    address_be: u64,
}

// QEMU's RAMFB config is a packed 28-byte fw_cfg item.
#[repr(C, packed)]
struct RamFbConfig {
    address_be: u64,
    fourcc_be: u32,
    flags_be: u32,
    width_be: u32,
    height_be: u32,
    stride_be: u32,
}

unsafe fn fwcfg_dma(control: u32, len: u32, address: u64) -> Result<(), u32> {
    const FWCFG_DMA: usize = 0x0902_0010;
    let mut dma = FwCfgDma {
        control_be: control.to_be(),
        length_be: len.to_be(),
        address_be: address.to_be(),
    };
    let descriptor = &mut dma as *mut FwCfgDma as u64;
    unsafe {
        core::arch::asm!("dsb sy", options(nostack));
        core::ptr::write_volatile(FWCFG_DMA as *mut u64, descriptor.to_be());
        core::arch::asm!("dsb sy", options(nostack));
        loop {
            let ctl = u32::from_be(core::ptr::read_volatile(&dma.control_be));
            if ctl & !1 == 0 { return if ctl == 0 { Ok(()) } else { Err(ctl) }; }
            core::hint::spin_loop();
        }
    }
}

fn fwcfg_read_file(name: &[u8], out: &mut [u8]) -> Option<usize> {
    const DIR: u16 = 0x0019;
    const READ: u32 = 1 << 1;
    const SELECT: u32 = 1 << 3;
    let mut count_be = 0u32;
    unsafe { fwcfg_dma(((DIR as u32) << 16) | SELECT | READ, 4, &mut count_be as *mut u32 as u64).ok()?; }
    let count = u32::from_be(count_be).min(512);
    let mut found = None;
    for _ in 0..count {
        let mut ent = [0u8; 64];
        unsafe { fwcfg_dma(READ, 64, ent.as_mut_ptr() as u64).ok()?; }
        let end = ent[8..].iter().position(|&b| b == 0).map(|n| n + 8).unwrap_or(64);
        if &ent[8..end] == name {
            found = Some((
                u16::from_be_bytes([ent[4], ent[5]]),
                u32::from_be_bytes([ent[0], ent[1], ent[2], ent[3]]),
            ));
        }
    }
    let (selector, size) = found?;
    let len = (size as usize).min(out.len());
    unsafe { fwcfg_dma(((selector as u32) << 16) | SELECT | READ, len as u32, out.as_mut_ptr() as u64).ok()?; }
    Some(len)
}

#[repr(C, align(16))]
struct PiFramebufferRequest {
    words: [u32; 32],
}

/// Ask the Raspberry Pi firmware for a simple linear framebuffer. This is an
/// early console path only; it does not initialize the BCM2712 display engine.
fn init_pi_framebuffer() -> Result<(), u32> {
    const CHANNEL_PROPERTY: u32 = 8;
    const STATUS_FULL: u32 = 1 << 31;
    const STATUS_EMPTY: u32 = 1 << 30;
    const TAG_SET_PHYSICAL_SIZE: u32 = 0x0004_8003;
    const TAG_SET_VIRTUAL_SIZE: u32 = 0x0004_8004;
    const TAG_SET_DEPTH: u32 = 0x0004_8005;
    const TAG_SET_PIXEL_ORDER: u32 = 0x0004_8006;
    const TAG_ALLOCATE_BUFFER: u32 = 0x0004_0001;
    const TAG_GET_PITCH: u32 = 0x0004_0008;

    let mailbox = mailbox_base();
    if mailbox == 0 {
        unsafe { (*core::ptr::addr_of_mut!(ARM64_BOOT_INFO)).flags &= !FLAG_FB; }
        return Err(0x40000);
    }

    let mut request = PiFramebufferRequest { words: [0; 32] };
    let request_address = (&request as *const PiFramebufferRequest) as usize;
    let w = &mut request.words;
    w[0] = 120;
    w[1] = 0;
    w[2] = TAG_SET_PHYSICAL_SIZE; w[3] = 8; w[4] = 8; w[5] = 1280; w[6] = 720;
    w[7] = TAG_SET_VIRTUAL_SIZE;  w[8] = 8; w[9] = 8; w[10] = 1280; w[11] = 720;
    w[12] = TAG_SET_DEPTH;        w[13] = 4; w[14] = 4; w[15] = 32;
    w[16] = TAG_SET_PIXEL_ORDER;  w[17] = 4; w[18] = 4; w[19] = 1;
    w[20] = TAG_ALLOCATE_BUFFER;  w[21] = 8; w[22] = 4; w[23] = 4096; w[24] = 0;
    w[25] = TAG_GET_PITCH;        w[26] = 4; w[27] = 0; w[28] = 0;
    w[29] = 0;

    if request_address > u32::MAX as usize || request_address & 0xf != 0 {
        unsafe { (*core::ptr::addr_of_mut!(ARM64_BOOT_INFO)).flags &= !FLAG_FB; }
        return Err(0x40001);
    }

    unsafe {
        // Make the property buffer visible to the VideoCore before sending it.
        for offset in (0..120usize).step_by(64) {
            let line = request_address + offset;
            core::arch::asm!("dc cvac, {line}", line = in(reg) line as u64, options(nostack));
        }
        core::arch::asm!("dsb sy", options(nostack));

        let status = (mailbox + 0x18) as *const u32;
        let write = (mailbox + 0x20) as *mut u32;
        let read = mailbox as *const u32;
        let message = (request_address as u32 & !0xf) | CHANNEL_PROPERTY;
        let mut ready = false;
        for _ in 0..5_000_000 {
            if core::ptr::read_volatile(status) & STATUS_FULL == 0 {
                core::ptr::write_volatile(write, message);
                ready = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !ready {
            (*core::ptr::addr_of_mut!(ARM64_BOOT_INFO)).flags &= !FLAG_FB;
            return Err(0x40002);
        }

        let mut received = false;
        for _ in 0..20_000_000 {
            if core::ptr::read_volatile(status) & STATUS_EMPTY == 0 {
                if core::ptr::read_volatile(read) == message {
                    received = true;
                    break;
                }
            }
            core::hint::spin_loop();
        }
        if !received {
            (*core::ptr::addr_of_mut!(ARM64_BOOT_INFO)).flags &= !FLAG_FB;
            return Err(0x40003);
        }
        core::arch::asm!("dsb sy", options(nostack));
        for offset in (0..120usize).step_by(64) {
            let line = request_address + offset;
            core::arch::asm!("dc ivac, {line}", line = in(reg) line as u64, options(nostack));
        }
        core::arch::asm!("dsb sy", options(nostack));
    }

    let width = w[5];
    let height = w[6];
    let pitch = w[28];
    // The framebuffer tag returns a VideoCore bus alias on Raspberry Pi.
    // The low 30 bits are the ARM physical address in the standard RAM map.
    let address = (w[23] & 0x3fff_ffff) as u64;
    let size = w[24] as u64;
    if w[1] != 0x8000_0000 || w[22] & 0x8000_0000 == 0
        || width < 640 || height < 480 || pitch < width * 4
        || address == 0 || size < pitch as u64 * height as u64 {
        unsafe { (*core::ptr::addr_of_mut!(ARM64_BOOT_INFO)).flags &= !FLAG_FB; }
        return Err(0x40004);
    }

    unsafe {
        let bi = &mut *core::ptr::addr_of_mut!(ARM64_BOOT_INFO);
        bi.flags |= FLAG_FB;
        bi.fb = Framebuffer {
            addr: address, width, height, pitch, bpp: 32,
            red_shift: 16, red_bits: 8, green_shift: 8, green_bits: 8,
            blue_shift: 0, blue_bits: 8, reserved: 0,
        };
    }
    Ok(())
}

/// Configure the optional `-device ramfb` scanout through QEMU fw_cfg DMA.
pub fn init_ramfb() -> Result<(), u32> {
    if !qemu_virt() {
        return init_pi_framebuffer();
    }
    const FWCFG: usize = 0x0902_0000;
    const FILE_DIR: u16 = 0x0019;
    const DMA_READ: u32 = 1 << 1;
    const DMA_SELECT: u32 = 1 << 3;
    const DMA_WRITE: u32 = 1 << 4;

    unsafe fn transfer(control: u32, len: u32, address: u64) -> Result<(), u32> {
        const FWCFG: usize = 0x0902_0000;
        let mut dma = FwCfgDma {
            control_be: control.to_be(),
            length_be: len.to_be(),
            address_be: address.to_be(),
        };
        let descriptor = &mut dma as *mut FwCfgDma as u64;
        unsafe {
            core::arch::asm!("dsb sy", options(nostack));
            core::ptr::write_volatile((FWCFG + 16) as *mut u64, descriptor.to_be());
            core::arch::asm!("dsb sy", options(nostack));
            loop {
                let ctl = u32::from_be(core::ptr::read_volatile(&dma.control_be));
                if ctl & !1 == 0 {
                    return if ctl == 0 { Ok(()) } else { Err(ctl) };
                }
                core::hint::spin_loop();
            }
        }
    }

    unsafe {
        let mut count_be = 0u32;
        transfer(((FILE_DIR as u32) << 16) | DMA_SELECT | DMA_READ, 4,
            &mut count_be as *mut u32 as u64)?;
        let count = u32::from_be(count_be) as usize;
        if count > 512 { return Err(0x10000 | count as u32); }
        let mut selected = None;
        for _ in 0..count {
            let mut entry = [0u8; 64];
            transfer(DMA_READ, 64, entry.as_mut_ptr() as u64)?;
            if &entry[8..17] == b"etc/ramfb" {
                selected = Some(u16::from_be_bytes([entry[4], entry[5]]));
            }
        }
        let Some(select) = selected else { return Err(0x20000 | count as u32) };

        let cfg = RamFbConfig {
            address_be: FB_ADDR.to_be(),
            // DRM_FORMAT_XRGB8888 (fourcc "XR24")
            fourcc_be: 0x3432_5258u32.to_be(),
            flags_be: 0,
            width_be: FB_WIDTH.to_be(),
            height_be: FB_HEIGHT.to_be(),
            stride_be: FB_PITCH.to_be(),
        };
        transfer(((select as u32) << 16) | DMA_SELECT | DMA_WRITE,
            core::mem::size_of::<RamFbConfig>() as u32, &cfg as *const RamFbConfig as u64)?;
        core::ptr::write_volatile(core::ptr::addr_of!(__framebuffer_start) as *mut u32, 0);
        Ok(())
    }
}


global_asm!(
    r#"
    .section .text._start_arm64, "ax"
    .global _arm64_start
_arm64_start:
    mov     x19, x0                 // keep the DTB pointer

    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbnz    x1, 9f                  // not CPU 0: park

    mrs     x1, CurrentEL
    lsr     x1, x1, #2
    cmp     x1, #2
    b.ne    1f

    // EL2 -> EL1h (AArch64), all of DAIF masked.
    mov     x1, #(1 << 31)          // HCR_EL2.RW
    msr     hcr_el2, x1
    mov     x1, #0x3c5              // SPSR_EL2: D A I F masked, EL1h
    msr     spsr_el2, x1
    adr     x1, 1f
    msr     elr_el2, x1
    eret

1:  msr     daifset, #0xf
    ldr     x1, =__stack_top
    mov     sp, x1

    ldr     x1, =__bss_start
    ldr     x2, =__bss_end
2:  cmp     x1, x2
    b.hs    3f
    str     xzr, [x1], #8
    b       2b

3:  mov     x0, x19
    bl      arm64_early
9:  wfe
    b       9b
"#
);

/// First Rust code on arm64. The current ARM64 bring-up console uses the
/// PL011 directly while the portable kernel's x86 boot sequence is being
/// split into architecture-neutral stages.
#[no_mangle]
pub extern "C" fn arm64_early(dtb: usize) -> ! {
    if !parse_dtb(dtb) {
        let out = unsafe {
            let p = core::ptr::addr_of_mut!(FWCFG_DTB).cast::<u8>();
            core::slice::from_raw_parts_mut(p, 1024 * 1024)
        };
        if let Some(len) = fwcfg_read_file(b"etc/fdt", out) {
            if len >= 40 { let _ = parse_dtb_sized(out.as_ptr() as usize, len); }
        }
        if !dtb_valid() {
            if let Some(len) = fwcfg_read_file(b"opt/prismos/dtb", out) {
                if len >= 40 { let _ = parse_dtb_sized(out.as_ptr() as usize, len); }
            }
        }
        if !dtb_valid() {
            DTB_ERROR.store(6, Ordering::Release);
            let _ = parse_fwcfg_cmdline();
        }
    }
    crate::arm64_main()
}
