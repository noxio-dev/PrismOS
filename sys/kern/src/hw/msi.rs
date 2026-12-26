// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Message-signalled interrupts: a PCI device writes to an address, and the boot
// CPU takes the vector named in the data.  `VECTORS` vectors are handed out on
// request, one per message, for as long as the driver keeps them; nothing is
// shared.  MSI gives a device one message here, MSI-X one per table entry.
//
// The old interrupt pins are not offered: which line a pin is wired to is only
// written in the ACPI tables' byte code.  A device without MSI is polled.
//
// Handlers run with interrupts masked and may have interrupted the kernel
// anywhere: they quiet the device, note what happened, and take no lock.

use crate::hw::{hal, pci::{self, PciDev}};
use crate::lib::spin::SpinLock;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub const VECTORS: usize = 32;
/// The CPU vector of the first one (arch/amd64/idt.rs).
pub const FIRST: u8 = 0x40;

const CAP_MSI: u8 = 0x05;
const CAP_MSIX: u8 = 0x11;
const MSIX_ENABLE: u16 = 1 << 15;
const MSIX_MASK_ALL: u16 = 1 << 14;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Msi,
    Msix,
}

pub type Handler = extern "C" fn(data: *mut c_void);

struct Slot {
    /// 0 when free.
    handler: AtomicUsize,
    data: AtomicUsize,
    count: AtomicU32,
}

static SLOTS: [Slot; VECTORS] =
    [const { Slot { handler: AtomicUsize::new(0), data: AtomicUsize::new(0), count: AtomicU32::new(0) } }; VECTORS];

struct Owner {
    slot: usize,
    at: (u8, u8, u8),
    kind: Kind,
    index: u16,
    /// The MSI-X table, 0 with MSI.
    table: u64,
    name: String,
}

/// Never locked by an interrupt.
static OWNERS: SpinLock<Vec<Owner>> = SpinLock::new(Vec::new());

fn at(d: &PciDev) -> (u8, u8, u8) {
    (d.bus, d.dev, d.func)
}

fn rd16(d: &PciDev, off: u8) -> u16 {
    pci::cfg_read16(d.bus, d.dev, d.func, off)
}

fn wr16(d: &PciDev, off: u8, v: u16) {
    pci::cfg_write16(d.bus, d.dev, d.func, off, v)
}

fn wr32(d: &PciDev, off: u8, v: u32) {
    pci::cfg_write32(d.bus, d.dev, d.func, off, v)
}

/// Offset of a capability in the device's configuration space.
fn capability(d: &PciDev, id: u8) -> Option<u8> {
    if rd16(d, 0x06) & 0x10 == 0 {
        return None; // no capability list
    }
    let mut cap = rd16(d, 0x34) as u8 & 0xFC;
    for _ in 0..48 {
        if cap < 0x40 {
            return None;
        }
        let head = rd16(d, cap);
        if head as u8 == id {
            return Some(cap);
        }
        cap = (head >> 8) as u8 & 0xFC;
    }
    None
}

/// Have the device signal `vector` by its MSI capability.  False without one.
pub fn enable_msi(d: &PciDev, vector: u8) -> bool {
    if cfg!(target_arch = "aarch64") {
        return false; // no MSI receiver behind the GIC yet
    }
    let Some(cap) = capability(d, CAP_MSI) else { return false };
    let ctrl = rd16(d, cap + 2) & !0x71; // off, one message
    wr16(d, cap + 2, ctrl);
    let (addr, data) = crate::arch::irq::msi_message(vector);
    wr32(d, cap + 4, addr);
    let is64 = ctrl & 1 << 7 != 0;
    if is64 {
        wr32(d, cap + 8, 0);
    }
    let at = if is64 { cap + 12 } else { cap + 8 };
    wr16(d, at, data as u16);
    if ctrl & 1 << 8 != 0 {
        wr32(d, at + 4, 0); // no message masked
    }
    d.enable(pci::CMD_INTX_DISABLE);
    wr16(d, cap + 2, ctrl | 1);
    true
}

/// Address of the device's MSI-X table.
fn msix_table(d: &PciDev, cap: u8, entries: u16) -> Option<u64> {
    let place = pci::cfg_read32(d.bus, d.dev, d.func, cap + 4);
    let bar = d.bar((place & 7) as usize).filter(|b| !b.io && b.addr != 0)?;
    let (off, len) = ((place & !7) as u64, entries as u64 * 16);
    if off + len > bar.size {
        return None;
    }
    hal::map_bar(bar.addr + off, len)
}

/// `table` is the one found for the device's first message.  Returns it.
fn enable_msix(d: &PciDev, index: u16, vector: u8, table: Option<u64>) -> Result<u64, i32> {
    if cfg!(target_arch = "aarch64") {
        return Err(-19);
    }
    let cap = capability(d, CAP_MSIX).ok_or(-19)?;
    let entries = (rd16(d, cap + 2) & 0x7FF) + 1;
    if index >= entries {
        return Err(-22);
    }
    let first = table.is_none();
    let table = match table {
        Some(t) => t,
        None => {
            d.enable(pci::CMD_MEM | pci::CMD_INTX_DISABLE);
            msix_table(d, cap, entries).ok_or(-19)?
        }
    };
    if first {
        // Every message masked, then the table in charge.
        wr16(d, cap + 2, rd16(d, cap + 2) | MSIX_ENABLE | MSIX_MASK_ALL);
        for i in 0..entries as u64 {
            hal::wr32(table + i * 16 + 12, 1);
        }
        wr16(d, cap + 2, rd16(d, cap + 2) & !MSIX_MASK_ALL);
    }
    let (addr, data) = crate::arch::irq::msi_message(vector);
    let e = table + index as u64 * 16;
    hal::wr32(e, addr);
    hal::wr32(e + 4, 0);
    hal::wr32(e + 8, data);
    hal::wr32(e + 12, 0); // unmasked
    Ok(table)
}

/// Give message `index` of the device a vector and a handler.
pub fn request(d: &PciDev, kind: Kind, index: u16, handler: Handler, data: *mut c_void) -> Result<(), i32> {
    let mut g = OWNERS.lock();
    let mine = |o: &&Owner| o.at == at(d);
    if g.iter().filter(mine).any(|o| o.kind != kind || o.index == index) {
        return Err(-16); // EBUSY
    }
    if kind == Kind::Msi && index != 0 {
        return Err(-22);
    }
    let slot = SLOTS.iter().position(|s| s.handler.load(Ordering::Relaxed) == 0).ok_or(-28)?; // ENOSPC
    let s = &SLOTS[slot];
    s.count.store(0, Ordering::Relaxed);
    s.data.store(data as usize, Ordering::Relaxed);
    s.handler.store(handler as usize, Ordering::Release);
    let vector = FIRST + slot as u8;
    let r = match kind {
        Kind::Msi => if enable_msi(d, vector) { Ok(0) } else { Err(-19) },
        Kind::Msix => enable_msix(d, index, vector, g.iter().find(|o| o.at == at(d)).map(|o| o.table)),
    };
    let table = match r {
        Ok(t) => t,
        Err(e) => {
            s.handler.store(0, Ordering::Release);
            return Err(e);
        }
    };
    let name = crate::kmod::name_at(handler as usize as u64).unwrap_or_else(|| "kernel".into());
    g.push(Owner { slot, at: at(d), kind, index, table, name });
    Ok(())
}

fn stop(o: &Owner, last: bool) {
    let Some(d) = pci::devices().iter().find(|d| at(d) == o.at) else { return };
    let id = if o.kind == Kind::Msi { CAP_MSI } else { CAP_MSIX };
    if let Some(cap) = capability(d, id) {
        if o.table != 0 {
            hal::wr32(o.table + o.index as u64 * 16 + 12, 1);
        }
        if last {
            let on = if o.kind == Kind::Msi { 1 } else { MSIX_ENABLE };
            wr16(d, cap + 2, rd16(d, cap + 2) & !on);
        }
    }
    // One already on its way finds the slot empty.
    SLOTS[o.slot].handler.store(0, Ordering::Release);
}

/// Take back the messages `which` picks, given the device's address, the index
/// and the handler.  Once this returns the handler does not run any more: it
/// only runs on this CPU.  Returns how many there were.
fn release(which: impl Fn((u8, u8, u8), u16, u64) -> bool) -> usize {
    let mut g = OWNERS.lock();
    let mut n = 0;
    while let Some(i) = g
        .iter()
        .position(|o| which(o.at, o.index, SLOTS[o.slot].handler.load(Ordering::Relaxed) as u64))
    {
        let o = g.remove(i);
        stop(&o, !g.iter().any(|p| p.at == o.at));
        n += 1;
    }
    n
}

pub fn free(d: &PciDev, index: u16) {
    release(|a, i, _| a == at(d) && i == index);
}

pub fn free_device(bus: u8, dev: u8, func: u8) -> usize {
    release(|a, _, _| a == (bus, dev, func))
}

/// Those whose handler is in `code` (a module about to be unmapped).
pub fn free_code(code: core::ops::Range<u64>) -> usize {
    release(|_, _, h| code.contains(&h))
}

/// Interrupt entry: vector `FIRST + slot` arrived.
pub fn dispatch(slot: usize) {
    let s = &SLOTS[slot];
    let h = s.handler.load(Ordering::Acquire);
    if h == 0 {
        return;
    }
    s.count.fetch_add(1, Ordering::Relaxed);
    // SAFETY: a `Handler` stored by `request`, callable until `release`.
    let h: Handler = unsafe { core::mem::transmute(h) };
    h(s.data.load(Ordering::Relaxed) as *mut c_void);
}

/// The lines of /proc/interrupts: vector, count, kind, device, owner.
pub fn report() -> String {
    let mut out = String::new();
    if let Some(c) = crate::hw::ahci::controller().filter(|c| c.msi) {
        out.push_str(&format!("{:>3}: {:>10}  MSI      {:02x}:{:02x}.{}  ahci\n", 0x31, c.irqs, c.pci.0, c.pci.1, c.pci.2));
    }
    for o in OWNERS.lock().iter() {
        let kind = if o.kind == Kind::Msi { "MSI    ".into() } else { format!("MSI-X {}", o.index) };
        out.push_str(&format!(
            "{:>3}: {:>10}  {}  {:02x}:{:02x}.{}  {}\n",
            FIRST as usize + o.slot, SLOTS[o.slot].count.load(Ordering::Relaxed), kind, o.at.0, o.at.1, o.at.2, o.name
        ));
    }
    out
}
