// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// virtio-net driver: the legacy / transitional PCI interface (vendor 0x1AF4,
// device 0x1000 or 0x1041 with a legacy I/O BAR), polling mode.
//
// QEMU exposes this device with `-device virtio-net-pci,disable-modern=on`
// (the Makefile's run targets do).  The register block sits in an I/O port
// BAR; there are two virtqueues, 0 = receive and 1 = transmit.  Only the MAC
// feature is negotiated, so no checksum offload, no TSO, no mergeable buffers:
// every frame is preceded by the plain 10-byte `virtio_net_hdr`, all zero.
//
// No interrupt is used.  The receive queue is drained by `poll()`, which the
// network layer calls from its wait loops, and a transmit waits for the
// device to consume the buffer (microseconds on QEMU) before returning.
//
// Memory: queues and buffers come from `hal::dma_alloc` (physically
// contiguous, below 4 GiB, identity mapped), so a buffer's pointer is also the
// address the device is given.

#![allow(dead_code)]

use crate::arch::io::{inb, inl, inw, outb, outl, outw};
use crate::hw::hal::{self, PAGE};
use crate::hw::pci;
use crate::kprintln;
use crate::lib::spin::SpinLock;
use alloc::vec::Vec;

const VENDOR: u16 = 0x1AF4;
const DEV_LEGACY: u16 = 0x1000;
const DEV_MODERN: u16 = 0x1041;

// Legacy register offsets in the I/O BAR.
const R_HOST_FEATURES: u16 = 0x00;
const R_GUEST_FEATURES: u16 = 0x04;
const R_QUEUE_PFN: u16 = 0x08;
const R_QUEUE_SIZE: u16 = 0x0C;
const R_QUEUE_SEL: u16 = 0x0E;
const R_QUEUE_NOTIFY: u16 = 0x10;
const R_STATUS: u16 = 0x12;
const R_ISR: u16 = 0x13;
const R_CONFIG: u16 = 0x14; // MAC at +0 (no MSI-X)

const ST_ACK: u8 = 1;
const ST_DRIVER: u8 = 2;
const ST_DRIVER_OK: u8 = 4;
const ST_FAILED: u8 = 0x80;

const F_MAC: u32 = 1 << 5;

const VRING_DESC_F_WRITE: u16 = 2;

/// `struct virtio_net_hdr` without `num_buffers` (no MRG_RXBUF negotiated).
const NET_HDR: usize = 10;
/// One receive buffer: header plus a full Ethernet frame, rounded to half a page.
const RX_BUF: usize = 2048;
const RX_BUFS: usize = 256; // a full TCP window arrives in one burst
const T_TX_MS: u64 = 1_000;

// ------------------------------------------------------------------ virtqueue

struct Vq {
    size: u16,
    desc: u64,
    avail: u64,
    used: u64,
    /// Next used-ring entry to consume.
    last_used: u16,
    /// Next avail-ring slot to publish.
    avail_idx: u16,
    pfn_pages: usize,
    base: u64,
}

fn align_up(n: usize, a: usize) -> usize {
    (n + a - 1) & !(a - 1)
}

/// Bytes the legacy layout needs for a queue of `n` entries: the descriptor
/// table and the available ring, then the used ring on the next page.
fn vq_bytes(n: usize) -> usize {
    align_up(16 * n + 2 * (3 + n), PAGE) + align_up(2 * 3 + 8 * n, PAGE)
}

unsafe fn rd16(a: u64) -> u16 {
    (a as *const u16).read_volatile()
}

unsafe fn wr16(a: u64, v: u16) {
    (a as *mut u16).write_volatile(v)
}

impl Vq {
    /// Allocate and zero the queue `index` the device reports.  Does not tell
    /// the device its address yet.
    fn alloc(io: u16, index: u16) -> Option<Vq> {
        // SAFETY: legacy register block of a device we own.
        let size = unsafe {
            outw(io + R_QUEUE_SEL, index);
            inw(io + R_QUEUE_SIZE)
        };
        if size == 0 || !size.is_power_of_two() {
            return None;
        }
        let bytes = vq_bytes(size as usize);
        let pages = bytes / PAGE;
        let base = hal::dma_alloc(pages)?;
        let n = size as usize;
        Some(Vq {
            size,
            desc: base,
            avail: base + (16 * n) as u64,
            used: base + align_up(16 * n + 2 * (3 + n), PAGE) as u64,
            last_used: 0,
            avail_idx: 0,
            pfn_pages: pages,
            base,
        })
    }

    /// Fill descriptor `i`.
    unsafe fn set_desc(&self, i: u16, addr: u64, len: u32, flags: u16) {
        let d = self.desc + 16 * i as u64;
        hal::mem_wr64(d, addr);
        hal::mem_wr32(d + 8, len);
        wr16(d + 12, flags);
        wr16(d + 14, 0);
    }

    /// Publish descriptor chain head `head` in the available ring.
    unsafe fn push_avail(&mut self, head: u16) {
        let slot = self.avail + 4 + 2 * (self.avail_idx % self.size) as u64;
        wr16(slot, head);
        hal::mb();
        self.avail_idx = self.avail_idx.wrapping_add(1);
        wr16(self.avail + 2, self.avail_idx);
        hal::mb();
    }

    /// The next completed (descriptor id, bytes written), if any.
    unsafe fn pop_used(&mut self) -> Option<(u16, u32)> {
        hal::mb();
        if rd16(self.used + 2) == self.last_used {
            return None;
        }
        let e = self.used + 4 + 8 * (self.last_used % self.size) as u64;
        let id = hal::mem_rd32(e) as u16;
        let len = hal::mem_rd32(e + 4);
        self.last_used = self.last_used.wrapping_add(1);
        Some((id, len))
    }
}

// --------------------------------------------------------------------- device

struct Nic {
    io: u16,
    mac: [u8; 6],
    rx: Vq,
    tx: Vq,
    rx_bufs: u64,
    tx_buf: u64,
    pci: (u8, u8, u8),
    sent: u64,
    received: u64,
    dropped: u64,
}

static NIC: SpinLock<Option<Nic>> = SpinLock::new(None);

fn find(d: &pci::PciDev) -> bool {
    d.vendor == VENDOR && (d.device == DEV_LEGACY || d.device == DEV_MODERN) && d.class == 0x02
}

/// Probe the first virtio-net device.  True when a NIC is up.  Call once at
/// boot after `pci::init`.
pub fn init() -> bool {
    for d in pci::devices() {
        if !find(d) {
            continue;
        }
        match probe(d) {
            Some(n) => {
                kprintln!(
                    "virtio-net: {:02x}:{:02x}.{} mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, rx/tx queues {}/{}",
                    d.bus,
                    d.dev,
                    d.func,
                    n.mac[0],
                    n.mac[1],
                    n.mac[2],
                    n.mac[3],
                    n.mac[4],
                    n.mac[5],
                    n.rx.size,
                    n.tx.size
                );
                *NIC.lock() = Some(n);
                return true;
            }
            None => kprintln!(
                "virtio-net: {:02x}:{:02x}.{} not usable (needs the legacy I/O interface: disable-modern=on)",
                d.bus,
                d.dev,
                d.func
            ),
        }
    }
    false
}

fn probe(d: &pci::PciDev) -> Option<Nic> {
    let bar = d.bar(0)?;
    if !bar.io || bar.addr > 0xFFE0 {
        return None; // a modern-only device has no legacy I/O BAR
    }
    let io = bar.addr as u16;
    d.enable(pci::CMD_IO | pci::CMD_BUS_MASTER | pci::CMD_INTX_DISABLE);

    // SAFETY (whole function): `io` is the legacy register block of a device
    // this driver owns exclusively.
    unsafe {
        outb(io + R_STATUS, 0); // reset
        outb(io + R_STATUS, ST_ACK);
        outb(io + R_STATUS, ST_ACK | ST_DRIVER);

        let host = inl(io + R_HOST_FEATURES);
        if host & F_MAC == 0 {
            outb(io + R_STATUS, ST_FAILED);
            return None;
        }
        outl(io + R_GUEST_FEATURES, F_MAC);

        let mut mac = [0u8; 6];
        for (i, m) in mac.iter_mut().enumerate() {
            *m = inb(io + R_CONFIG + i as u16);
        }

        let rx = Vq::alloc(io, 0);
        let tx = Vq::alloc(io, 1);
        let (Some(mut rx), Some(tx)) = (rx, tx) else {
            outb(io + R_STATUS, ST_FAILED);
            return None;
        };
        // Buffers: RX_BUFS half-page receive buffers and one page to transmit from.
        let rx_pages = RX_BUFS * RX_BUF / PAGE;
        let (Some(rx_bufs), Some(tx_buf)) = (hal::dma_alloc(rx_pages), hal::dma_alloc(1)) else {
            outb(io + R_STATUS, ST_FAILED);
            return None;
        };

        // Post every receive buffer.
        let posted = RX_BUFS.min(rx.size as usize) as u16;
        for i in 0..posted {
            rx.set_desc(i, rx_bufs + (RX_BUF * i as usize) as u64, RX_BUF as u32, VRING_DESC_F_WRITE);
            rx.push_avail(i);
        }

        // Hand the queues to the device (queue select, then page frame number).
        outw(io + R_QUEUE_SEL, 0);
        outl(io + R_QUEUE_PFN, (rx.base >> 12) as u32);
        outw(io + R_QUEUE_SEL, 1);
        outl(io + R_QUEUE_PFN, (tx.base >> 12) as u32);

        outb(io + R_STATUS, ST_ACK | ST_DRIVER | ST_DRIVER_OK);
        outw(io + R_QUEUE_NOTIFY, 0); // the receive queue has buffers

        Some(Nic {
            io,
            mac,
            rx,
            tx,
            rx_bufs,
            tx_buf,
            pci: (d.bus, d.dev, d.func),
            sent: 0,
            received: 0,
            dropped: 0,
        })
    }
}

// ------------------------------------------------------------------- public API

/// Is there a NIC?
pub fn present() -> bool {
    NIC.lock().is_some()
}

/// The NIC's MAC address.
pub fn mac() -> Option<[u8; 6]> {
    NIC.lock().as_ref().map(|n| n.mac)
}

/// (frames sent, frames received, frames dropped) since boot.
pub fn stats() -> Option<(u64, u64, u64)> {
    NIC.lock().as_ref().map(|n| (n.sent, n.received, n.dropped))
}

#[derive(Debug, PartialEq, Eq)]
pub enum TxError {
    NoDevice,
    TooBig,
    Timeout,
}

/// Transmit one Ethernet frame (without FCS) and wait until the device has
/// taken it.
pub fn send(frame: &[u8]) -> Result<(), TxError> {
    let mut g = NIC.lock();
    let n = g.as_mut().ok_or(TxError::NoDevice)?;
    if frame.len() + NET_HDR > PAGE {
        return Err(TxError::TooBig);
    }
    // SAFETY: tx_buf is our own page; the descriptor and rings belong to `tx`.
    unsafe {
        core::ptr::write_bytes(n.tx_buf as *mut u8, 0, NET_HDR);
        core::ptr::copy_nonoverlapping(frame.as_ptr(), (n.tx_buf + NET_HDR as u64) as *mut u8, frame.len());
        n.tx.set_desc(0, n.tx_buf, (NET_HDR + frame.len()) as u32, 0);
        n.tx.push_avail(0);
        outw(n.io + R_QUEUE_NOTIFY, 1);
    }
    let tx = &mut n.tx;
    // SAFETY: as above.
    let done = hal::wait_event(T_TX_MS, || unsafe { tx.pop_used().is_some() });
    if !done {
        n.dropped += 1;
        return Err(TxError::Timeout);
    }
    n.sent += 1;
    Ok(())
}

/// Take the next received frame, if one is waiting.  Never blocks.
pub fn recv() -> Option<Vec<u8>> {
    let mut g = NIC.lock();
    let n = g.as_mut()?;
    // SAFETY: rx rings and buffers are ours; the device only writes the
    // buffers of descriptors it holds, and we repost one only after copying.
    unsafe {
        // Reading the ISR acknowledges the (masked) interrupt; harmless.
        let _ = inb(n.io + R_ISR);
        let (id, len) = n.rx.pop_used()?;
        let len = len as usize;
        let buf = n.rx_bufs + (RX_BUF * id as usize) as u64;
        let frame = if len > NET_HDR && len <= RX_BUF {
            let mut v = alloc::vec![0u8; len - NET_HDR];
            core::ptr::copy_nonoverlapping((buf + NET_HDR as u64) as *const u8, v.as_mut_ptr(), len - NET_HDR);
            n.received += 1;
            Some(v)
        } else {
            n.dropped += 1;
            None
        };
        n.rx.set_desc(id, buf, RX_BUF as u32, VRING_DESC_F_WRITE);
        n.rx.push_avail(id);
        outw(n.io + R_QUEUE_NOTIFY, 0);
        frame
    }
}
