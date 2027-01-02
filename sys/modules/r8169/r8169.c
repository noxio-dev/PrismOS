/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * r8169.kmod: Realtek RTL8111 / RTL8168 gigabit cards (PCI Express) and the
 * older RTL8139C+ (QEMU's `rtl8139`), which has the same descriptors.
 *
 * Written from the register layout Realtek's data sheets describe.  No code of
 * Linux's driver is here: its licence (GPL-2.0-only) does not allow it.
 *
 * One receive and one transmit ring, a 2 KiB buffer per entry, no offload.  The
 * 8168 raises an MSI; it is masked until everything received has been read, so a
 * fast sender costs one interrupt per batch.  The 8139C+ has none: polled.
 *
 * The chips from the 8168G on ("G+" below) differ: a gate stops reception, the
 * PHY is reached through another register, and the firmware may leave the card in
 * its wake-on-LAN state.  A small processor inside sorts what is received for that
 * state, so it is started again.  Which registers that takes was read in Realtek's
 * driver for FreeBSD and checked against Linux's; the code is ours.
 */
#include <prismos/module.h>

KM_MODULE("r8169", "GPL-3.0-or-later", "Realtek network cards (RTL8111/8168, RTL8139C+)");

#define IDS(X)                                                                \
	X(10ec, 8168) /* 8111 / 8168, every revision */                       \
	X(10ec, 8161) /* 8111, another number */                              \
	X(10ec, 8139) /* 8139C+; the plain 8139 is refused */
KM_PCI_TABLE(ids, IDS);

enum {
	R_IDR = 0x00,	  /* the card's address, 6 bytes */
	R_MAR = 0x08,	  /* multicast filter, 8 bytes */
	R_DTCCR = 0x10,	  /* where to write the counters, 64 bits */
	R_TNPDS = 0x20,	  /* transmit ring, 64 bits */
	R_CR = 0x37,	  /* 8 */
	R_TPPOLL = 0x38,  /* 8: look at the transmit ring */
	R_IMR = 0x3C,	  /* 16 */
	R_ISR = 0x3E,	  /* 16, a 1 written clears the bit */
	R_TCR = 0x40,
	R_RCR = 0x44,
	R_CFG9346 = 0x50, /* 8 */
	R_CFG2 = 0x53,	  /* 8 */
	R_CFG3 = 0x54,	  /* 8 */
	R_CFG5 = 0x56,	  /* 8 */
	R_MSR = 0x58,	  /* 8, 8139C+ */
	R_PHYAR = 0x60,	  /* the PHY, before the 8168G */
	R_BMCR39 = 0x62,  /* 16, 8139C+ */
	R_PHYSTAT = 0x6C, /* 8 */
	R_PMCH = 0x6F,	  /* 8: PHY power */
	R_ERIDR = 0x70,	  /* 8168E and later: more registers, the value */
	R_ERIAR = 0x74,	  /* and the address */
	R_EPHYAR = 0x80,  /* the card's end of the PCI Express link */
	R_MACOCP = 0xB0,  /* G+: registers inside the MAC */
	R_PHYOCP = 0xB8,  /* G+: the PHY */
	R_DLLPR = 0xD0,	  /* 8, G+: power saving */
	R_MCU = 0xD3,	  /* 8, G+ */
	R_TPPOLL39 = 0xD9,
	R_RMS = 0xDA,	  /* 16: longest frame received */
	R_CPCR = 0xE0,	  /* 16 */
	R_INTRMIT = 0xE2, /* 16: interrupt timers */
	R_RDSAR = 0xE4,	  /* receive ring, 64 bits */
	R_MTPS = 0xEC,	  /* 8: longest frame sent, in 128 bytes */
	R_MISC = 0xF0,	  /* G+ */
	R_MISC1 = 0xF2,	  /* 8, G+ */
};

#define DTCCR_DUMP 0x08
#define CR_TE 0x04
#define CR_RE 0x08
#define CR_RST 0x10
#define TPPOLL_NPQ 0x40
#define INT_ROK 0x0001
#define INT_RER 0x0002
#define INT_RDU 0x0010 /* no free receive descriptor */
#define INT_FOVW 0x0040
#define INT_RX (INT_ROK | INT_RER | INT_RDU | INT_FOVW)
#define TCR_XID 0x7C800000u
#define TCR_IFG (3u << 24) /* the standard gap */
#define TCR_BURST (7u << 8)
#define TCR_AUTO_FIFO (1u << 7)
#define XID_EVL 0x2C800000u /* 8168E-VL */
#define XID_G 0x4C000000u   /* 8168G */
#define XID_H 0x54000000u   /* 8168H */
#define ERI_ALL (0xFu << 12) /* the four bytes */
#define ERI_FILTER 0xDC
#define FILTER_RUN 0x01 /* the processor that sorts what is received */
#define RCR_AAP 0x01 /* every frame */
#define RCR_APM 0x02 /* frames to us, multicast, broadcast */
#define RCR_AM 0x04
#define RCR_AB 0x08
#define RCR_ACCEPT 0x3F
#define RCR_BURST (7u << 8)
#define RCR_NO_THRESHOLD (7u << 13)
#define RCR_G (3u << 14 | 1u << 11) /* interrupt batching, no early receive */
#define CFG_UNLOCK 0xC0
#define CFG2_CLKREQ 0x80 /* the card may stop the link's clock */
#define CFG5_ASPM 0x01	 /* or put the link to sleep */
#define CFG3_L23 0x02	 /* or cut it */
#define DLLPR_PFM 0x40	 /* the card's own memory sleeps between frames */
#define DLLPR_TX_PS 0x80
#define MISC1_PFM_D3 0x40
#define PHYSTAT_LINK 0x02
#define MSR_NO_LINK 0x04
#define CPCR_TXENB 0x0001 /* these three: 8139C+ */
#define CPCR_RXENB 0x0002
#define CPCR_MRW 0x0008
#define CPCR_NORMAL 0x2000 /* 8168: the only bit it needs; 2 to 4 are for debugging */
#define MCU_OOB 0x80 /* the wake-on-LAN state */
#define MCU_TX_EMPTY 0x20
#define MCU_RX_EMPTY 0x10
#define MCU_LIST_READY 0x02
#define MISC_RXDV_GATE (1u << 19)

/* PHY registers and bits, the standard ones. */
enum { MII_BMCR = 0, MII_ADVERTISE = 4, MII_CTRL1000 = 9 };
#define BMCR_POWER_DOWN 0x0800
#define BMCR_ANEG 0x1000
#define BMCR_ANEG_RESTART 0x0200
#define ADV_ALL 0x0DE1 /* 10 and 100, both duplexes, pause frames */
#define ADV_1000FD 0x0200

#define D_OWN (1u << 31) /* the card's */
#define D_EOR (1u << 30) /* last of the ring */
#define D_FS (1u << 29)
#define D_LS (1u << 28)
#define D_ERR (1u << 21) /* received with an error */
#define D_ERR39 (1u << 20)
#define D_LEN 0x3FFFu
#define D_LEN39 0x1FFFu

#define RX_COUNT 256
#define TX_COUNT 64
#define BUF_SIZE 2048
#define MAX_FRAME 1518
#define MIN_FRAME 60

struct desc {
	uint32_t opts1, opts2;
	uint64_t addr;
};

/* The card's counters, as it writes them. */
struct tally {
	uint64_t tx_ok, rx_ok, tx_err;
	uint32_t rx_err;
	uint16_t rx_missed, rx_align;
	uint32_t tx_one_collision, tx_collisions;
	uint64_t rx_unicast, rx_broadcast;
	uint32_t rx_multicast;
	uint16_t tx_abort, tx_underrun;
};

struct nic {
	struct km_netdev net;
	volatile uint8_t *regs;
	volatile struct desc *rx, *tx;
	uint8_t *rx_buf, *tx_buf;
	uint64_t rx_bus, tx_bus, rx_buf_bus, tx_buf_bus;
	uint32_t rx_next, tx_next;
	uint32_t xid;	       /* which chip */
	uint8_t c39, gplus;    /* 8139C+; 8168G or later */
	uint8_t msi;
	volatile uint8_t masked; /* interrupts wait for recv to find nothing */
	uint8_t link;
	uint32_t got_us, got_group, got_other, got_bad, bad_st; /* what recv saw */
	/* Frames whose start was not there when the card said so: come since, or
	 * never; those that start with zeros; and the last of the latter two. */
	uint32_t late, late_us, never, zero, odd_slot, odd_st, odd_at;
	uint8_t odd[16], odd_there[16];
	uint16_t devctl;	/* PCI Express device control, as found */
	uint8_t to_us;	/* a frame for our own address came in */
	uint8_t open;	/* the card's address filter is off */
	uint64_t since; /* when the link last changed */
	uint64_t looked; /* when the link was looked at */
	volatile struct tally *tally;
	uint64_t tally_bus;
};

static uint8_t rd8(struct nic *n, uint32_t r) { return km_read8(n->regs + r); }
static uint16_t rd16(struct nic *n, uint32_t r) { return km_read16(n->regs + r); }
static uint32_t rd32(struct nic *n, uint32_t r) { return km_read32(n->regs + r); }
static void wr8(struct nic *n, uint32_t r, uint8_t v) { km_write8(n->regs + r, v); }
static void wr16(struct nic *n, uint32_t r, uint16_t v) { km_write16(n->regs + r, v); }
static void wr32(struct nic *n, uint32_t r, uint32_t v) { km_write32(n->regs + r, v); }

/* Out of the processor's cache, so that what is read or sent is what memory has
 * (PCI Express cards only: they may be allowed to go behind the cache). */
static void uncache(struct nic *n, const void *p, size_t len)
{
	if (n->c39)
		return;
	km_mb();
	for (uintptr_t a = (uintptr_t)p & ~63ul; a < (uintptr_t)p + len; a += 64)
		__asm__ volatile("clflush (%0)" : : "r"(a) : "memory");
	km_mb();
}

/* What a buffer starts with until the card writes to it.  No frame does. */
static const uint8_t unwritten[16] = { 0xA4, 0x5B, 0xA4, 0x5B, 0xA4, 0x5B, 0xA4, 0x5B,
				       0xA4, 0x5B, 0xA4, 0x5B, 0xA4, 0x5B, 0xA4, 0x5B };

static void mark(struct nic *n, uint32_t slot)
{
	uint8_t *f = n->rx_buf + slot * BUF_SIZE;

	memcpy(f, unwritten, 16);
	uncache(n, f, 16);
}

/* Is the frame there?  Wait a little for its start, and note what is odd. */
static void look(struct nic *n, const uint8_t *f, uint32_t st, size_t len)
{
	static const uint8_t zeros[16];
	uint64_t t0 = km_now_us(), t = t0;
	size_t at = 16;

	uncache(n, f, len);
	while (!memcmp(f, unwritten, 16) && t - t0 < 200) {
		km_udelay(5);
		uncache(n, f, 16);
		t = km_now_us();
	}
	if (!memcmp(f, unwritten, 16))
		n->never++;
	else if (!memcmp(f, zeros, 16))
		n->zero++;
	else {
		if (t != t0) {
			n->late++;
			n->late_us = (uint32_t)(t - t0);
		}
		return;
	}
	while (at < len && !f[at])
		at++;
	n->odd_slot = n->rx_next;
	n->odd_st = st;
	n->odd_at = (uint32_t)at;
	memcpy(n->odd, f, 16);
	memset(n->odd_there, 0, 16);
	if (at < len)
		memcpy(n->odd_there, f + at, 16);
}

/* ---- registers behind a register ------------------------------------------ */

/* Wait for bit 31 of `reg` to be `set`. */
static int wait31(struct nic *n, uint32_t reg, int set)
{
	for (int i = 0; i < 200; i++) {
		if ((rd32(n, reg) >> 31) == (uint32_t)set)
			return 0;
		km_udelay(10);
	}
	return -KM_EIO;
}

static uint32_t mac_ocp_read(struct nic *n, uint32_t addr)
{
	wr32(n, R_MACOCP, addr << 15);
	return rd32(n, R_MACOCP) & 0xFFFF;
}

static void mac_ocp_write(struct nic *n, uint32_t addr, uint32_t v)
{
	wr32(n, R_MACOCP, 1u << 31 | addr << 15 | (v & 0xFFFF));
}

static void mac_ocp_set(struct nic *n, uint32_t addr, uint32_t clear, uint32_t set)
{
	mac_ocp_write(n, addr, (mac_ocp_read(n, addr) & ~clear) | set);
}

static uint32_t eri_read(struct nic *n, uint32_t addr)
{
	wr32(n, R_ERIAR, ERI_ALL | addr);
	wait31(n, R_ERIAR, 1);
	return rd32(n, R_ERIDR);
}

static void eri_write(struct nic *n, uint32_t addr, uint32_t v)
{
	wr32(n, R_ERIDR, v);
	wr32(n, R_ERIAR, 1u << 31 | ERI_ALL | addr);
	wait31(n, R_ERIAR, 0);
}

static void eri_set(struct nic *n, uint32_t addr, uint32_t clear, uint32_t set)
{
	eri_write(n, addr, (eri_read(n, addr) & ~clear) | set);
}

static void ephy_set(struct nic *n, uint32_t reg, uint32_t clear, uint32_t set)
{
	wr32(n, R_EPHYAR, reg << 16);
	if (wait31(n, R_EPHYAR, 1))
		return;
	wr32(n, R_EPHYAR, 1u << 31 | reg << 16 | (rd32(n, R_EPHYAR) & 0xFFFF & ~clear) | set);
	wait31(n, R_EPHYAR, 0);
	km_udelay(10);
}

static int phy_read(struct nic *n, uint32_t reg)
{
	uint32_t port = n->gplus ? R_PHYOCP : R_PHYAR;

	wr32(n, port, n->gplus ? (0xA400 + 2 * reg) << 15 : reg << 16);
	if (wait31(n, port, 1))
		return -KM_EIO;
	km_udelay(20);
	return (int)(rd32(n, port) & 0xFFFF);
}

static void phy_write(struct nic *n, uint32_t reg, uint32_t v)
{
	uint32_t port = n->gplus ? R_PHYOCP : R_PHYAR;

	wr32(n, port, 1u << 31 | (n->gplus ? (0xA400 + 2 * reg) << 15 : reg << 16) | v);
	wait31(n, port, 0);
	km_udelay(20);
}

/* ---- start and stop -------------------------------------------------------- */

static int link_up(struct nic *n)
{
	return n->c39 ? !(rd8(n, R_MSR) & MSR_NO_LINK) : rd8(n, R_PHYSTAT) & PHYSTAT_LINK;
}

static void wait_mcu(struct nic *n, uint8_t bits)
{
	for (int i = 0; i < 50 && (rd8(n, R_MCU) & bits) != bits; i++)
		km_msleep(1);
}

/* Stop the card: once this returns it does not touch memory any more. */
static int reset(struct nic *n)
{
	wr16(n, R_IMR, 0);
	wr32(n, R_RCR, rd32(n, R_RCR) & ~RCR_ACCEPT);
	if (n->gplus) {
		wr32(n, R_MISC, rd32(n, R_MISC) | MISC_RXDV_GATE);
		km_msleep(2);
		wait_mcu(n, MCU_TX_EMPTY | MCU_RX_EMPTY);
	}
	wr8(n, R_CR, CR_RST);
	for (int i = 0; rd8(n, R_CR) & CR_RST; i++) {
		if (i == 100)
			return -KM_EIO;
		km_msleep(1);
	}
	wr16(n, R_ISR, 0xFFFF);
	return 0;
}

/* G+: start the processor that sorts what is received again. */
static void restart_filter(struct nic *n)
{
	eri_set(n, ERI_FILTER, FILTER_RUN, 0);
	eri_set(n, ERI_FILTER, 0, FILTER_RUN);
}

/* G+: leave the state in which the card looks for wake-up frames by itself. */
static void leave_oob(struct nic *n)
{
	restart_filter(n);
	wr8(n, R_MCU, rd8(n, R_MCU) & (uint8_t)~MCU_OOB);
	mac_ocp_set(n, 0xE8DE, 1u << 14, 0);
	wait_mcu(n, MCU_LIST_READY);
	mac_ocp_set(n, 0xE8DE, 0, 1u << 15);
	wait_mcu(n, MCU_LIST_READY);
}

/* G+: what a firmware or another system changed in the processor that sorts the
 * frames, and how the card shares its own memory.  The gate is still closed. */
static void set_up_inside(struct nic *n)
{
	wr8(n, R_CFG9346, CFG_UNLOCK);
	wr8(n, R_CFG5, rd8(n, R_CFG5) & (uint8_t)~CFG5_ASPM);
	wr8(n, R_CFG2, rd8(n, R_CFG2) & (uint8_t)~CFG2_CLKREQ);
	wr8(n, R_CFG3, rd8(n, R_CFG3) & (uint8_t)~CFG3_L23);
	wr8(n, R_CFG9346, 0);
	if (n->xid >= XID_H) {
		ephy_set(n, 0x1E, 0x0800, 0x0001);
		ephy_set(n, 0x1D, 0, 0x0800);
		ephy_set(n, 0x05, 0xFFFF, 0x2089);
		ephy_set(n, 0x06, 0xFFFF, 0x5881);
		ephy_set(n, 0x04, 0xFFFF, 0x854A);
		ephy_set(n, 0x01, 0xFFFF, 0x068B);
	}

	if (n->xid >= XID_H)
		mac_ocp_write(n, 0xFC38, 0);
	for (uint32_t at = 0xFC28; at <= 0xFC36; at += 2) /* no patch in use */
		mac_ocp_write(n, at, 0);
	km_msleep(3);
	mac_ocp_write(n, 0xFC26, 0);

	eri_set(n, 0xD4, 0, 0x1F80);
	eri_write(n, 0xC8, 0x00080002); /* the receive memory, */
	eri_set(n, 0xCC, 0xFFFF, 0x38); /* when to ask the other side to pause, */
	eri_set(n, 0xD0, 0xFFFF, 0x48); /* and to go on */
	eri_write(n, 0xE8, 0x00100006); /* the transmit memory */
	eri_set(n, 0x2FC, 0x07, 0x01);
	restart_filter(n); /* without the patches, with this memory */
	if (n->xid >= XID_H)
		eri_set(n, ERI_FILTER, 0, 0x1C);
	eri_set(n, 0x5F0, 0xFFFF, 0x4F87);
	wr8(n, R_DLLPR, rd8(n, R_DLLPR) & (uint8_t)~(DLLPR_PFM | DLLPR_TX_PS));
	wr8(n, R_MISC1, rd8(n, R_MISC1) & (uint8_t)~MISC1_PFM_D3);
	eri_set(n, 0xC0, 0xFFFF, 0);
	eri_set(n, 0xB8, 0xFFFF, 0);
	eri_set(n, 0x1B0, 1u << 12 | 3, 0); /* no sleep between frames (EEE) */
	if (n->xid < XID_H)
		return;
	mac_ocp_set(n, 0xE056, 0x00F0, 0);
	wr32(n, R_PHYOCP, 0xC426u << 15); /* a clock of the PHY, counted */
	if (!wait31(n, R_PHYOCP, 1) && (rd32(n, R_PHYOCP) & 0x3FFF))
		mac_ocp_set(n, 0xD412, 0x0FFF, 16000000 / (rd32(n, R_PHYOCP) & 0x3FFF) & 0x0FFF);
	mac_ocp_set(n, 0xE052, 0x6000, 0x8008);
	mac_ocp_set(n, 0xE0D6, 0x01FF, 0x017F);
	mac_ocp_set(n, 0xD420, 0x0FFF, 0x047F);
	mac_ocp_set(n, 0xE63E, 0x000F, 1);
	mac_ocp_set(n, 0xE63E, 1, 0);
	mac_ocp_write(n, 0xC094, 0);
	mac_ocp_write(n, 0xC09E, 0);
}

/* Offer every speed.  A link the firmware already made that way is kept: a new
 * one takes seconds. */
static void phy_start(struct nic *n)
{
	int bmcr, adv, gig;

	if (n->c39) {
		bmcr = rd16(n, R_BMCR39);
		if (!link_up(n))
			wr16(n, R_BMCR39, (uint16_t)((bmcr | BMCR_ANEG | BMCR_ANEG_RESTART) & ~BMCR_POWER_DOWN));
		return;
	}
	if (n->xid >= XID_EVL)
		wr8(n, R_PMCH, rd8(n, R_PMCH) | (n->gplus ? 0xC0 : 0x80));
	bmcr = phy_read(n, MII_BMCR);
	adv = phy_read(n, MII_ADVERTISE);
	gig = phy_read(n, MII_CTRL1000);
	if (bmcr < 0 || adv < 0 || gig < 0) {
		km_printf("r8169: the PHY does not answer");
		return;
	}
	if (link_up(n) && !(bmcr & BMCR_POWER_DOWN) && (adv & ADV_ALL) == ADV_ALL && (gig & ADV_1000FD))
		return;
	phy_write(n, MII_ADVERTISE, (uint32_t)adv | ADV_ALL);
	phy_write(n, MII_CTRL1000, (uint32_t)gig | ADV_1000FD);
	phy_write(n, MII_BMCR, BMCR_ANEG | BMCR_ANEG_RESTART);
}

/* The link's power saving (ASPM) makes some boards lose frames.  And every write
 * of the card must go through the caches (no "no snoop"), in order (no "relaxed
 * ordering"): both are on after a reset. */
static void pcie_setup(struct nic *n, const struct km_pci_dev *dev)
{
	uint8_t at;

	if (!(km_pci_read32(dev, 0x04) >> 16 & 0x10))
		return;
	at = km_pci_read32(dev, 0x34) & 0xFC;
	for (int i = 0; at && i < 48; i++) {
		uint32_t cap = km_pci_read32(dev, at);
		if ((cap & 0xFF) == 0x10) {
			/* the upper half, the status, only takes ones */
			uint32_t ctl = km_pci_read32(dev, at + 0x08) & 0xFFFF;
			n->devctl = (uint16_t)ctl;
			km_pci_write32(dev, at + 0x08, ctl & ~(1u << 11 | 1u << 4));
			ctl = km_pci_read32(dev, at + 0x10) & 0xFFFF;
			km_pci_write32(dev, at + 0x10, ctl & ~3u);
			return;
		}
		at = cap >> 8 & 0xFC;
	}
}

static int start(struct nic *n)
{
	uint8_t any = 0;
	uint32_t tcr = TCR_IFG | TCR_BURST, rcr = RCR_APM | RCR_AM | RCR_AB | RCR_BURST;

	if (reset(n))
		return -KM_EIO;
	if (n->gplus) {
		leave_oob(n);
		set_up_inside(n);
	}
	for (int i = 0; i < 6; i++)
		any |= n->net.mac[i] = rd8(n, R_IDR + i);
	if (!any || (n->net.mac[0] & 1)) {
		km_printf("r8169: the card has no valid address");
		return -KM_EIO;
	}

	n->rx = km_dma_alloc(RX_COUNT * sizeof(struct desc), &n->rx_bus);
	n->tx = km_dma_alloc(TX_COUNT * sizeof(struct desc), &n->tx_bus);
	n->rx_buf = km_dma_alloc(RX_COUNT * BUF_SIZE, &n->rx_buf_bus);
	n->tx_buf = km_dma_alloc(TX_COUNT * BUF_SIZE, &n->tx_buf_bus);
	n->tally = km_dma_alloc(sizeof(struct tally), &n->tally_bus);
	if (!n->rx || !n->tx || !n->rx_buf || !n->tx_buf || !n->tally)
		return -KM_ENOMEM;
	for (uint32_t i = 0; i < RX_COUNT; i++) {
		n->rx[i].addr = n->rx_buf_bus + i * BUF_SIZE;
		n->rx[i].opts1 = D_OWN | (i == RX_COUNT - 1 ? D_EOR : 0) | BUF_SIZE;
	}
	uncache(n, n->rx_buf, RX_COUNT * BUF_SIZE);
	for (uint32_t i = 0; i < RX_COUNT; i++)
		mark(n, i);
	for (uint32_t i = 0; i < TX_COUNT; i++)
		n->tx[i].addr = n->tx_buf_bus + i * BUF_SIZE;
	km_mb();

	wr8(n, R_CFG9346, CFG_UNLOCK);
	/* The reset may have emptied the address filter behind these registers;
	 * writing them, the upper half first, fills it. */
	wr32(n, R_IDR + 4, n->net.mac[4] | (uint32_t)n->net.mac[5] << 8);
	wr32(n, R_IDR, n->net.mac[0] | (uint32_t)n->net.mac[1] << 8 | (uint32_t)n->net.mac[2] << 16 |
			       (uint32_t)n->net.mac[3] << 24);
	/* First of all: it says how the rest is understood. */
	wr16(n, R_CPCR, n->c39 ? CPCR_MRW | CPCR_TXENB | CPCR_RXENB : CPCR_NORMAL);
	if (!n->c39) {
		wr16(n, R_INTRMIT, 0);
		wr16(n, R_RMS, MAX_FRAME + 4 + 1);
		wr8(n, R_MTPS, 0x3B);
	}
	wr32(n, R_TNPDS + 4, (uint32_t)(n->tx_bus >> 32));
	wr32(n, R_TNPDS, (uint32_t)n->tx_bus);
	wr32(n, R_RDSAR + 4, (uint32_t)(n->rx_bus >> 32));
	wr32(n, R_RDSAR, (uint32_t)n->rx_bus);
	if (n->gplus)
		wr32(n, R_MISC, rd32(n, R_MISC) & ~MISC_RXDV_GATE);
	wr8(n, R_CR, CR_TE | CR_RE); /* TCR and RCR only take values after this */
	if (!n->c39 && n->xid >= XID_EVL)
		tcr |= TCR_AUTO_FIFO;
	rcr |= n->gplus ? RCR_G : RCR_NO_THRESHOLD;
	wr32(n, R_TCR, tcr);
	wr32(n, R_MAR, 0xFFFFFFFF); /* every multicast: IPv6 needs them */
	wr32(n, R_MAR + 4, 0xFFFFFFFF);
	wr32(n, R_RCR, rcr);
	wr8(n, R_CFG9346, 0);
	phy_start(n);
	return 0;
}

/* ---- frames ---------------------------------------------------------------- */

static void kick_tx(struct nic *n)
{
	wr8(n, n->c39 ? R_TPPOLL39 : R_TPPOLL, TPPOLL_NPQ);
}

static int r8169_send(void *data, const void *frame, size_t len)
{
	struct nic *n = data;
	volatile struct desc *d = &n->tx[n->tx_next];
	uint8_t *buf = n->tx_buf + n->tx_next * BUF_SIZE;

	if (len > MAX_FRAME)
		return -KM_EINVAL;
	if (!link_up(n))
		return -KM_ENETDOWN;
	/* The ring is full when the oldest frame has not left yet. */
	for (uint64_t t0 = km_now_us(), last = t0; d->opts1 & D_OWN;) {
		uint64_t now = km_now_us();
		if (now - t0 > 100000)
			return -KM_EIO;
		if (now - last > 1000) {
			kick_tx(n);
			last = now;
		}
	}
	memcpy(buf, frame, len);
	if (len < MIN_FRAME) {
		memset(buf + len, 0, MIN_FRAME - len);
		len = MIN_FRAME;
	}
	uncache(n, buf, len);
	d->opts2 = 0;
	km_mb();
	d->opts1 = D_OWN | D_FS | D_LS | (n->tx_next == TX_COUNT - 1 ? D_EOR : 0) | (uint32_t)len;
	km_mb();
	n->tx_next = (n->tx_next + 1) % TX_COUNT;
	kick_tx(n);
	return 0;
}

static const char *speed(struct nic *n)
{
	uint8_t s;

	if (!link_up(n))
		return "down";
	s = n->c39 ? 0 : rd8(n, R_PHYSTAT);
	return s & 0x10 ? "1000 Mb/s" : s & 0x08 ? "100 Mb/s" : s & 0x04 ? "10 Mb/s" : "up";
}

static void print16(const char *what, const uint8_t *b)
{
	km_printf("r8169: %s %02x%02x%02x%02x%02x%02x %02x%02x%02x%02x%02x%02x %02x%02x %02x%02x", what, b[0], b[1], b[2],
		  b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]);
}

/* Nobody answers: what does the card say?  Its own counters tell a frame that
 * went out on the wire from one it only took from memory. */
static void r8169_report(void *data)
{
	struct nic *n = data;
	volatile struct tally *t = n->tally;
	uint32_t waiting = 0, touched = 0;

	for (uint32_t i = 0; i < TX_COUNT; i++)
		waiting += n->tx[i].opts1 >> 31;
	km_printf("r8169: link %s, cr %02x isr %04x imr %04x tcr %08x rcr %08x mcu %02x misc %08x",
		  speed(n), rd8(n, R_CR), rd16(n, R_ISR), rd16(n, R_IMR), rd32(n, R_TCR), rd32(n, R_RCR),
		  n->gplus ? rd8(n, R_MCU) : 0, n->gplus ? rd32(n, R_MISC) : 0);
	/* short lines: they are read on a photograph of the screen */
	km_printf("r8169: seen: %u for us, %u to groups, %u for others, %u bad (%08x)",
		  n->got_us, n->got_group, n->got_other, n->got_bad, n->bad_st);
	for (uint32_t i = 0; i < RX_COUNT; i++) {
		uncache(n, n->rx_buf + i * BUF_SIZE, 16);
		touched += (n->rx[i].opts1 >> 31) && memcmp(n->rx_buf + i * BUF_SIZE, unwritten, 16);
	}
	km_printf("r8169: starts: %u late (%u us), %u never came, %u zero; %u free buffers written",
		  n->late, n->late_us, n->never, n->zero, touched);
	km_printf("r8169: odd: slot %u st %08x, other bytes at %u", n->odd_slot, n->odd_st, n->odd_at);
	print16("start", n->odd);
	print16("there", n->odd_there);
	km_printf("r8169: devctl %04x cpcr %04x filter %08x ring %08x buffers %08x",
		  n->devctl, rd16(n, R_CPCR), n->gplus ? eri_read(n, ERI_FILTER) : 0,
		  (uint32_t)n->rx_bus, (uint32_t)n->rx_buf_bus);
	wr32(n, R_DTCCR + 4, (uint32_t)(n->tally_bus >> 32));
	wr32(n, R_DTCCR, (uint32_t)n->tally_bus | DTCCR_DUMP);
	for (int i = 0; rd32(n, R_DTCCR) & DTCCR_DUMP; i++) {
		if (i == 100) {
			km_printf("r8169: the card does not give its counters");
			return;
		}
		km_udelay(10);
	}
	km_msleep(2);
	uncache(n, (const void *)n->tally, sizeof(struct tally));
	km_printf("r8169: counters: %u %u %u", (uint32_t)t->tx_ok, (uint32_t)t->rx_ok, (uint32_t)t->rx_unicast);
	km_printf("r8169: the card sent %u (%u failed, %u waiting), received %u for us, %u broadcast, %u multicast, %u bad, %u missed",
		  (uint32_t)t->tx_ok, (uint32_t)t->tx_err + t->tx_abort + t->tx_underrun, waiting,
		  (uint32_t)t->rx_unicast, (uint32_t)t->rx_broadcast, t->rx_multicast, t->rx_err, t->rx_missed);
}

/* Log the link's changes.  A card that has nothing for our address after a while
 * may have a filter that does not work: take everything, the network stack looks
 * at the address as well. */
static void watch(struct nic *n)
{
	uint64_t now = km_now_us();
	int up;

	if (now - n->looked < 250000)
		return;
	n->looked = now;
	up = link_up(n) != 0;
	if (up != n->link) {
		n->link = (uint8_t)up;
		n->since = now;
		km_printf("r8169: link %s", speed(n));
	}
	if (up && !n->to_us && !n->open && now - n->since > 8000000) {
		n->open = 1;
		km_printf("r8169: no frame for our address in 8 s, address filter off");
		r8169_report(n);
		wr32(n, R_RCR, rd32(n, R_RCR) | RCR_AAP);
	}
}

/* Nothing (more) was received. */
static void idle(struct nic *n)
{
	watch(n);
	/* The card misses a kick that comes while it finishes the frame before. */
	if (n->tx[(n->tx_next + TX_COUNT - 1) % TX_COUNT].opts1 & D_OWN)
		kick_tx(n);
	if (n->masked) {
		n->masked = 0;
		wr16(n, R_IMR, INT_RX); /* one that came meanwhile interrupts now */
	}
}

static long r8169_recv(void *data, void *buf, size_t size)
{
	struct nic *n = data;
	volatile struct desc *d = &n->rx[n->rx_next];
	uint32_t st = d->opts1;
	long len;

	if (st & D_OWN) {
		idle(n);
		return 0;
	}
	km_mb();
	len = (long)(st & (n->c39 ? D_LEN39 : D_LEN)) - 4; /* its checksum */
	if ((st & (D_FS | D_LS)) != (D_FS | D_LS) || (st & (n->c39 ? D_ERR39 : D_ERR)) ||
	    len <= 0 || (size_t)len > size || len > BUF_SIZE - 4) {
		len = -KM_EIO;
		n->got_bad++;
		n->bad_st = st;
	} else {
		const uint8_t *f = n->rx_buf + n->rx_next * BUF_SIZE;
		look(n, f, st, (size_t)len);
		memcpy(buf, f, (size_t)len);
		if (!memcmp(f, n->net.mac, 6)) {
			n->got_us++;
			if (!n->to_us && n->open)
				km_printf("r8169: frames for our address now");
			n->to_us = 1;
		} else if (f[0] & 1)
			n->got_group++;
		else
			n->got_other++;
	}
	mark(n, n->rx_next);
	d->opts2 = 0;
	km_mb();
	d->opts1 = D_OWN | (n->rx_next == RX_COUNT - 1 ? D_EOR : 0) | BUF_SIZE;
	n->rx_next = (n->rx_next + 1) % RX_COUNT;
	return len;
}

static void r8169_interrupt(void *data)
{
	struct nic *n = data;
	uint16_t st = rd16(n, R_ISR);

	if (!st || st == 0xFFFF) /* 0xFFFF: the card is gone */
		return;
	wr16(n, R_IMR, 0);
	n->masked = 1;
	wr16(n, R_ISR, st);
	km_net_rx(&n->net);
}

/* ---- PCI ------------------------------------------------------------------- */

static void release(struct nic *n)
{
	km_dma_free((void *)n->rx, RX_COUNT * sizeof(struct desc));
	km_dma_free((void *)n->tx, TX_COUNT * sizeof(struct desc));
	km_dma_free((void *)n->tally, sizeof(struct tally));
	km_dma_free(n->rx_buf, RX_COUNT * BUF_SIZE);
	km_dma_free(n->tx_buf, TX_COUNT * BUF_SIZE);
	km_free(n);
}

static int r8169_probe(const struct km_pci_dev *dev, void **data)
{
	struct km_bar bar;
	struct nic *n;
	int rc, found = 0;

	if (dev->device == 0x8139 && dev->revision < 0x20)
		return -KM_ENODEV; /* no descriptors: another card altogether */
	/* The registers are behind the first memory BAR, whose place varies. */
	for (uint32_t i = 0; i < 6 && !found; i++)
		found = !km_pci_bar(dev, i, &bar) && !(bar.flags & KM_BAR_IO) && bar.size >= 0x100;
	if (!found)
		return -KM_ENODEV;
	n = km_alloc(sizeof(*n));
	if (!n)
		return -KM_ENOMEM;
	km_pci_enable(dev, KM_PCI_MEM | KM_PCI_MASTER);
	n->regs = km_mmio_map(bar.addr, bar.size);
	n->net.name = "r8169";
	n->net.data = n;
	n->net.send = r8169_send;
	n->net.recv = r8169_recv;
	n->net.report = r8169_report;
	if (!n->regs) {
		km_free(n);
		return -KM_ENOMEM;
	}
	n->c39 = dev->device == 0x8139;
	n->xid = n->c39 ? 0 : rd32(n, R_TCR) & TCR_XID;
	n->gplus = n->xid >= XID_G;
	if (!n->c39)
		pcie_setup(n, dev);
	rc = start(n);
	if (rc == 0) {
		const uint8_t *m = n->net.mac;
		n->link = link_up(n) != 0;
		n->looked = n->since = km_now_us();
		n->msi = km_irq_request(dev, KM_MSI, 0, r8169_interrupt, n) == 0;
		km_printf("r8169: %02x:%02x.%u [%04x:%04x] chip %03x mac %02x:%02x:%02x:%02x:%02x:%02x, link %s, %s",
			  dev->bus, dev->slot, dev->func, dev->vendor, dev->device, rd32(n, R_TCR) >> 20 & 0xFCF,
			  m[0], m[1], m[2], m[3], m[4], m[5], speed(n), n->msi ? "MSI" : "polled");
		rc = km_net_register(&n->net);
		if (rc == 0 && n->msi)
			wr16(n, R_IMR, INT_RX);
	}
	if (rc) {
		reset(n);
		km_irq_free(dev, 0);
		release(n);
		return rc;
	}
	*data = n;
	return 0;
}

static void r8169_remove(const struct km_pci_dev *dev, void *data)
{
	struct nic *n = data;

	km_net_unregister(&n->net);
	if (reset(n))
		km_printf("r8169: the card does not stop");
	km_irq_free(dev, 0);
	release(n);
}

static const struct km_pci_driver driver = {
	.name = "r8169",
	.ids = ids,
	.probe = r8169_probe,
	.remove = r8169_remove,
};

int km_init(void)
{
	km_pci_register(&driver);
	return 0;
}

void km_exit(void)
{
	km_pci_unregister(&driver);
}
