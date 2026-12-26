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
// A frame received raises an interrupt when the card has MSI-X; otherwise the
// network layer looks at the receive queue from time to time.  A transmit waits for the device to consume the buffer
// (microseconds on QEMU) before returning.
//
// It only knows the module interface (`kmod`): built as a module by lib.rs,
// or compiled into the kernel (sys/kern/src/kmod/mod.rs, `builtin`).

use super::kmod::*;
use core::ffi::{c_int, c_long, c_void};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

pub const IDS: [PciId; 3] = [
    PciId { vendor: 0x1AF4, device: 0x1000 }, // transitional
    PciId { vendor: 0x1AF4, device: 0x1041 }, // modern: only with a legacy BAR
    PciId { vendor: 0, device: 0 },
];

// Legacy register offsets in the I/O BAR.
const R_HOST_FEATURES: u16 = 0x00;
const R_GUEST_FEATURES: u16 = 0x04;
const R_QUEUE_PFN: u16 = 0x08;
const R_QUEUE_SIZE: u16 = 0x0C;
const R_QUEUE_SEL: u16 = 0x0E;
const R_QUEUE_NOTIFY: u16 = 0x10;
const R_STATUS: u16 = 0x12;
const R_ISR: u16 = 0x13;
const R_CONFIG: u16 = 0x14; // MAC at +0, while MSI-X is off
// With MSI-X on, these two come there instead: a message number each.
const R_CONFIG_VECTOR: u16 = 0x14;
const R_QUEUE_VECTOR: u16 = 0x16;
const NO_VECTOR: u16 = 0xFFFF;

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
const PAGE: usize = 4096;
const T_TX_US: u64 = 1_000_000;

// ---------------------------------------------------------------- port access

#[cfg(target_arch = "x86_64")]
mod port {
    use core::arch::asm;

    macro_rules! ports {
        ($($rd:ident $wr:ident $t:ty, $r:tt;)*) => {$(
            #[inline]
            pub unsafe fn $rd(p: u16) -> $t {
                let v: $t;
                asm!(concat!("in ", $r, ", dx"), in("dx") p, out($r) v, options(nomem, nostack, preserves_flags));
                v
            }
            #[inline]
            pub unsafe fn $wr(p: u16, v: $t) {
                asm!(concat!("out dx, ", $r), in("dx") p, in($r) v, options(nostack, preserves_flags));
            }
        )*};
    }
    ports! { inb outb u8, "al"; inw outw u16, "ax"; inl outl u32, "eax"; }
}
#[cfg(target_arch = "aarch64")]
use crate::arch::io as port;
use port::{inb, inl, inw, outb, outl, outw};

// ------------------------------------------------------------------ virtqueue

/// One queue: a block of DMA memory, addressed by offsets in it.
struct Vq {
    size: u16,
    mem: *mut u8,
    bus: u64,
    avail: usize,
    used: usize,
    /// Next used-ring entry to consume.
    last_used: u16,
    /// Next avail-ring slot to publish.
    avail_idx: u16,
}

const fn page_up(n: usize) -> usize {
    (n + PAGE - 1) & !(PAGE - 1)
}

/// Bytes the legacy layout needs for a queue of `n` entries: the descriptor
/// table and the available ring, then the used ring on the next page.
fn vq_bytes(n: usize) -> usize {
    page_up(16 * n + 2 * (3 + n)) + page_up(2 * 3 + 8 * n)
}

impl Vq {
    /// Allocate the queue `index` the device reports.  Does not tell the
    /// device its address yet.
    unsafe fn alloc(io: u16, index: u16) -> Option<Vq> {
        outw(io + R_QUEUE_SEL, index);
        let size = inw(io + R_QUEUE_SIZE);
        if size == 0 || !size.is_power_of_two() {
            return None;
        }
        let n = size as usize;
        let mut bus = 0;
        let mem = km_dma_alloc(vq_bytes(n), &mut bus) as *mut u8;
        if mem.is_null() {
            return None;
        }
        Some(Vq { size, mem, bus, avail: 16 * n, used: page_up(16 * n + 2 * (3 + n)), last_used: 0, avail_idx: 0 })
    }

    unsafe fn put<T>(&self, off: usize, v: T) {
        write_volatile(self.mem.add(off) as *mut T, v)
    }

    unsafe fn get<T>(&self, off: usize) -> T {
        read_volatile(self.mem.add(off) as *const T)
    }

    /// Fill descriptor `i`.
    unsafe fn set_desc(&self, i: u16, addr: u64, len: u32, flags: u16) {
        let d = 16 * i as usize;
        self.put(d, addr);
        self.put(d + 8, len);
        self.put(d + 12, flags);
        self.put(d + 14, 0u16);
    }

    /// Publish descriptor chain head `head` in the available ring.
    unsafe fn push_avail(&mut self, head: u16) {
        self.put(self.avail + 4 + 2 * (self.avail_idx % self.size) as usize, head);
        fence(Ordering::SeqCst);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        self.put(self.avail + 2, self.avail_idx);
        fence(Ordering::SeqCst);
    }

    /// The next completed (descriptor id, bytes written), if any.
    unsafe fn pop_used(&mut self) -> Option<(u16, u32)> {
        fence(Ordering::SeqCst);
        if self.get::<u16>(self.used + 2) == self.last_used {
            return None;
        }
        let e = self.used + 4 + 8 * (self.last_used % self.size) as usize;
        self.last_used = self.last_used.wrapping_add(1);
        Some((self.get::<u32>(e) as u16, self.get(e + 4)))
    }

    unsafe fn free(&self) {
        km_dma_free(self.mem as *mut c_void, vq_bytes(self.size as usize));
    }
}

// --------------------------------------------------------------------- device

struct Nic {
    net: NetDev,
    io: u16,
    irq: bool,
    rx: Vq,
    tx: Vq,
    rx_mem: *mut u8,
    rx_bus: u64,
    tx_mem: *mut u8,
    tx_bus: u64,
}

static DRIVER: PciDriver = PciDriver { name: c"virtio_net".as_ptr(), ids: IDS.as_ptr(), probe, remove };

/// Take the cards present.  Returns how many.
pub fn init() -> c_int {
    // SAFETY: a static table, good for as long as the module.
    unsafe { km_pci_register(&DRIVER) }
}

#[allow(dead_code)] // a built-in driver never leaves
pub fn exit() {
    // SAFETY: as above.
    unsafe { km_pci_unregister(&DRIVER) }
}

extern "C" fn probe(dev: *const PciDev, data: *mut *mut c_void) -> c_int {
    // SAFETY: the kernel hands out a device nobody else has.
    unsafe {
        let d = &*dev;
        let mut bar = Bar::default();
        if km_pci_bar(dev, 0, &mut bar) != 0 || bar.flags & BAR_IO == 0 || bar.addr > 0xFFE0 {
            log(format_args!(
                "virtio_net: {:02x}:{:02x}.{} not usable (needs the legacy I/O interface: disable-modern=on)",
                d.bus, d.slot, d.func
            ));
            return -ENODEV;
        }
        let io = bar.addr as u16;
        km_pci_enable(dev, PCI_IO | PCI_MASTER);
        let nic = match start(dev, io) {
            Ok(n) => n,
            Err(e) => {
                outb(io + R_STATUS, ST_FAILED);
                return e;
            }
        };
        let m = &(*nic).net.mac;
        log(format_args!(
            "virtio_net: {:02x}:{:02x}.{} mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, rx/tx queues {}/{}, {}",
            d.bus, d.slot, d.func, m[0], m[1], m[2], m[3], m[4], m[5], (*nic).rx.size, (*nic).tx.size,
            if (*nic).irq { "MSI-X" } else { "polled" }
        ));
        let rc = km_net_register(&(*nic).net);
        if rc != 0 {
            stop(dev, nic);
            return rc;
        }
        *data = nic as *mut c_void;
        0
    }
}

unsafe fn start(dev: *const PciDev, io: u16) -> Result<*mut Nic, c_int> {
    outb(io + R_STATUS, 0); // reset
    outb(io + R_STATUS, ST_ACK);
    outb(io + R_STATUS, ST_ACK | ST_DRIVER);
    if inl(io + R_HOST_FEATURES) & F_MAC == 0 {
        return Err(-ENODEV);
    }
    outl(io + R_GUEST_FEATURES, F_MAC);
    let mut mac = [0u8; 6];
    for (i, m) in mac.iter_mut().enumerate() {
        *m = inb(io + R_CONFIG + i as u16);
    }

    let nic = km_alloc(size_of::<Nic>()) as *mut Nic;
    if nic.is_null() {
        return Err(-ENOMEM);
    }
    let Some(mut rx) = Vq::alloc(io, 0) else {
        km_free(nic as *mut c_void);
        return Err(-ENOMEM);
    };
    let Some(tx) = Vq::alloc(io, 1) else {
        rx.free();
        km_free(nic as *mut c_void);
        return Err(-ENOMEM);
    };
    // Buffers: RX_BUFS half-page receive buffers and one page to transmit from.
    let (mut rx_bus, mut tx_bus) = (0, 0);
    let rx_mem = km_dma_alloc(RX_BUFS * RX_BUF, &mut rx_bus) as *mut u8;
    let tx_mem = km_dma_alloc(PAGE, &mut tx_bus) as *mut u8;
    if rx_mem.is_null() || tx_mem.is_null() {
        km_dma_free(rx_mem as *mut c_void, RX_BUFS * RX_BUF);
        km_dma_free(tx_mem as *mut c_void, PAGE);
        rx.free();
        tx.free();
        km_free(nic as *mut c_void);
        return Err(-ENOMEM);
    }

    // Post every receive buffer.
    for i in 0..RX_BUFS.min(rx.size as usize) as u16 {
        rx.set_desc(i, rx_bus + (RX_BUF * i as usize) as u64, RX_BUF as u32, VRING_DESC_F_WRITE);
        rx.push_avail(i);
    }

    // Message 0 for the receive queue, none for the rest.
    let mut irq = km_irq_request(dev, MSIX, 0, interrupt, nic as *mut c_void) == 0;
    if irq {
        outw(io + R_CONFIG_VECTOR, NO_VECTOR);
        outw(io + R_QUEUE_SEL, 1);
        outw(io + R_QUEUE_VECTOR, NO_VECTOR);
        outw(io + R_QUEUE_SEL, 0);
        outw(io + R_QUEUE_VECTOR, 0);
        if inw(io + R_QUEUE_VECTOR) != 0 {
            km_irq_free(dev, 0); // the device has no room for it
            irq = false;
        }
    }

    // Hand the queues to the device (queue select, then page frame number).
    outw(io + R_QUEUE_SEL, 0);
    outl(io + R_QUEUE_PFN, (rx.bus >> 12) as u32);
    outw(io + R_QUEUE_SEL, 1);
    outl(io + R_QUEUE_PFN, (tx.bus >> 12) as u32);
    outb(io + R_STATUS, ST_ACK | ST_DRIVER | ST_DRIVER_OK);
    outw(io + R_QUEUE_NOTIFY, 0); // the receive queue has buffers

    let net = NetDev { name: c"virtio-net".as_ptr(), data: nic as *mut c_void, mac, send, recv };
    nic.write(Nic { net, io, irq, rx, tx, rx_mem, rx_bus, tx_mem, tx_bus });
    Ok(nic)
}

/// Reset the card, which makes it forget its queues, then free them.
unsafe fn stop(dev: *const PciDev, nic: *mut Nic) {
    let n = &*nic;
    outb(n.io + R_STATUS, 0);
    while inb(n.io + R_STATUS) != 0 {
        core::hint::spin_loop();
    }
    if n.irq {
        km_irq_free(dev, 0);
    }
    n.rx.free();
    n.tx.free();
    km_dma_free(n.rx_mem as *mut c_void, RX_BUFS * RX_BUF);
    km_dma_free(n.tx_mem as *mut c_void, PAGE);
    km_free(nic as *mut c_void);
}

/// Frames arrived.  Only the address of the card is used: it may still be
/// starting.
extern "C" fn interrupt(data: *mut c_void) {
    // SAFETY: the pointer `start` gave, valid until the interrupt is freed.
    unsafe { km_net_rx(&raw const (*(data as *mut Nic)).net) }
}

extern "C" fn remove(dev: *const PciDev, data: *mut c_void) {
    let nic = data as *mut Nic;
    // SAFETY: the pointer `probe` gave; nobody calls the card once it is
    // unregistered.
    unsafe {
        km_net_unregister(&(*nic).net);
        stop(dev, nic);
    }
}

/// Transmit one Ethernet frame and wait until the device has taken it.
extern "C" fn send(data: *mut c_void, frame: *const u8, len: usize) -> c_int {
    // SAFETY: our card, used by one caller at a time; the page is ours.
    unsafe {
        let n = &mut *(data as *mut Nic);
        if len + NET_HDR > PAGE {
            return -EINVAL;
        }
        core::ptr::write_bytes(n.tx_mem, 0, NET_HDR);
        core::ptr::copy_nonoverlapping(frame, n.tx_mem.add(NET_HDR), len);
        n.tx.set_desc(0, n.tx_bus, (NET_HDR + len) as u32, 0);
        n.tx.push_avail(0);
        outw(n.io + R_QUEUE_NOTIFY, 1);
        let t0 = km_now_us();
        while n.tx.pop_used().is_none() {
            if km_now_us().wrapping_sub(t0) > T_TX_US {
                return -EIO;
            }
            core::hint::spin_loop();
        }
        0
    }
}

extern "C" fn recv(data: *mut c_void, buf: *mut u8, cap: usize) -> c_long {
    // SAFETY: as `send`; the device only writes the buffers of descriptors it
    // holds, and one is reposted only after it was copied.
    unsafe {
        let n = &mut *(data as *mut Nic);
        if !n.irq {
            let _ = inb(n.io + R_ISR); // acknowledges the interrupt pin, masked
        }
        let Some((id, len)) = n.rx.pop_used() else { return 0 };
        if id as usize >= RX_BUFS {
            return -EIO as c_long;
        }
        let (at, len) = (RX_BUF * id as usize, len as usize);
        let got = if len > NET_HDR && len <= RX_BUF && len - NET_HDR <= cap {
            core::ptr::copy_nonoverlapping(n.rx_mem.add(at + NET_HDR), buf, len - NET_HDR);
            (len - NET_HDR) as c_long
        } else {
            -EIO as c_long
        };
        n.rx.set_desc(id, n.rx_bus + at as u64, RX_BUF as u32, VRING_DESC_F_WRITE);
        n.rx.push_avail(id);
        outw(n.io + R_QUEUE_NOTIFY, 0);
        got
    }
}
