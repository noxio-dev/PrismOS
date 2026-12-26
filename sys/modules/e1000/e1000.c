/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * e1000.kmod: Intel gigabit cards of the 8254x family and the 82574L (QEMU's
 * `e1000` and `e1000e`), after Intel's "PCI/PCI-X Family of Gigabit Ethernet
 * Controllers Software Developer's Manual".
 *
 * A frame received raises an MSI on the 82574L.  The older cards have no MSI
 * and are polled, with every interrupt masked.  One receive and one transmit ring of legacy descriptors, each entry with a
 * 2 KiB buffer of its own; no offload.
 */
#include <prismos/module.h>

KM_MODULE("e1000", "GPL-3.0-or-later", "Intel PRO/1000 network cards (8254x, 82574L)");

#define IDS(X)                                                                \
	X(8086, 1004) /* 82543GC */                                           \
	X(8086, 1008) /* 82544EI */                                           \
	X(8086, 100e) /* 82540EM */                                           \
	X(8086, 100f) /* 82545EM */                                           \
	X(8086, 1010) /* 82546EB */                                           \
	X(8086, 1026) /* 82545GM */                                           \
	X(8086, 107c) /* 82541PI */                                           \
	X(8086, 10d3) /* 82574L */
KM_PCI_TABLE(ids, IDS);

enum {
	R_CTRL = 0x0000,
	R_STATUS = 0x0008,
	R_ICR = 0x00C0,
	R_ITR = 0x00C4,
	R_IMS = 0x00D0,
	R_IMC = 0x00D8,
	R_RCTL = 0x0100,
	R_TCTL = 0x0400,
	R_TIPG = 0x0410,
	R_RDBAL = 0x2800,
	R_RDBAH = 0x2804,
	R_RDLEN = 0x2808,
	R_RDH = 0x2810,
	R_RDT = 0x2818,
	R_TDBAL = 0x3800,
	R_TDBAH = 0x3804,
	R_TDLEN = 0x3808,
	R_TDH = 0x3810,
	R_TDT = 0x3818,
	R_MTA = 0x5200,
	R_RAL0 = 0x5400,
	R_RAH0 = 0x5404,
};

#define CTRL_LRST (1u << 3)
#define CTRL_ASDE (1u << 5)
#define CTRL_SLU (1u << 6)
#define CTRL_ILOS (1u << 7)
#define CTRL_RST (1u << 26)
#define CTRL_PHY_RST (1u << 31)
#define STATUS_LU (1u << 1)
#define RCTL_EN (1u << 1)
#define RCTL_MPE (1u << 4) /* every multicast: IPv6 needs them */
#define RCTL_BAM (1u << 15)
#define RCTL_SECRC (1u << 26)
#define TCTL_EN (1u << 1)
#define TCTL_PSP (1u << 3)
#define RAH_AV (1u << 31)

/* Causes: the ring runs low, it overran, a frame was received. */
#define INT_RX ((1u << 4) | (1u << 6) | (1u << 7))
/* At most 20000 interrupts a second, in units of 256 ns. */
#define ITR_GAP 195

#define DONE 1 /* status, both rings */
#define RX_EOP 2
#define TX_EOP 1
#define TX_FCS 2
#define TX_REPORT 8

#define RX_COUNT 256
#define TX_COUNT 64
#define BUF_SIZE 2048

struct rx_desc {
	uint64_t addr;
	uint16_t len, checksum;
	uint8_t status, errors;
	uint16_t special;
};

struct tx_desc {
	uint64_t addr;
	uint16_t len;
	uint8_t cso, cmd, status, css;
	uint16_t special;
};

struct nic {
	struct km_netdev net;
	volatile uint8_t *regs;
	volatile struct rx_desc *rx;
	volatile struct tx_desc *tx;
	uint8_t *rx_buf, *tx_buf;
	uint64_t rx_bus, tx_bus, rx_buf_bus, tx_buf_bus;
	uint32_t rx_next, tx_next;
};

static uint32_t rd(struct nic *n, uint32_t reg)
{
	return km_read32(n->regs + reg);
}

static void wr(struct nic *n, uint32_t reg, uint32_t v)
{
	km_write32(n->regs + reg, v);
}

/* Stop the card: once this returns it does not touch memory any more. */
static int reset(struct nic *n)
{
	wr(n, R_IMC, ~0u);
	wr(n, R_RCTL, 0);
	wr(n, R_TCTL, TCTL_PSP);
	(void)rd(n, R_STATUS);
	km_msleep(10);
	wr(n, R_CTRL, rd(n, R_CTRL) | CTRL_RST);
	km_msleep(5);
	for (int i = 0; rd(n, R_CTRL) & CTRL_RST; i++) {
		if (i == 100)
			return -KM_EIO;
		km_msleep(1);
	}
	km_msleep(5); /* the EEPROM is read again, the address with it */
	wr(n, R_IMC, ~0u);
	(void)rd(n, R_ICR);
	return 0;
}

static int e1000_send(void *data, const void *frame, size_t len)
{
	struct nic *n = data;
	volatile struct tx_desc *d = &n->tx[n->tx_next];

	if (len > BUF_SIZE)
		return -KM_EINVAL;
	if (!(rd(n, R_STATUS) & STATUS_LU))
		return -KM_ENETDOWN;
	/* The ring is full when the oldest frame has not left yet. */
	for (uint64_t t0 = km_now_us(); !(d->status & DONE);)
		if (km_now_us() - t0 > 100000)
			return -KM_EIO;
	memcpy(n->tx_buf + n->tx_next * BUF_SIZE, frame, len);
	d->len = (uint16_t)len;
	d->cmd = TX_EOP | TX_FCS | TX_REPORT;
	d->status = 0;
	km_mb();
	n->tx_next = (n->tx_next + 1) % TX_COUNT;
	wr(n, R_TDT, n->tx_next);
	return 0;
}

static long e1000_recv(void *data, void *buf, size_t size)
{
	struct nic *n = data;
	volatile struct rx_desc *d = &n->rx[n->rx_next];
	long len;

	if (!(d->status & DONE))
		return 0;
	km_mb();
	len = d->len;
	if (!(d->status & RX_EOP) || d->errors || len == 0 || (size_t)len > size || len > BUF_SIZE)
		len = -KM_EIO;
	else
		memcpy(buf, n->rx_buf + n->rx_next * BUF_SIZE, (size_t)len);
	d->status = 0;
	km_mb();
	wr(n, R_RDT, n->rx_next); /* the card may fill it again */
	n->rx_next = (n->rx_next + 1) % RX_COUNT;
	return len;
}

static void e1000_interrupt(void *data)
{
	struct nic *n = data;

	if (rd(n, R_ICR) & INT_RX) /* reading it acknowledges them */
		km_net_rx(&n->net);
}

static void release(struct nic *n)
{
	km_dma_free((void *)n->rx, RX_COUNT * sizeof(struct rx_desc));
	km_dma_free((void *)n->tx, TX_COUNT * sizeof(struct tx_desc));
	km_dma_free(n->rx_buf, RX_COUNT * BUF_SIZE);
	km_dma_free(n->tx_buf, TX_COUNT * BUF_SIZE);
	km_free(n);
}

static int start(struct nic *n)
{
	uint32_t lo, hi;

	if (reset(n))
		return -KM_EIO;
	lo = rd(n, R_RAL0);
	hi = rd(n, R_RAH0);
	if (!(hi & RAH_AV) || (lo & 1)) {
		km_printf("e1000: the card has no valid address");
		return -KM_EIO;
	}
	for (int i = 0; i < 6; i++)
		n->net.mac[i] = (uint8_t)(i < 4 ? lo >> (8 * i) : hi >> (8 * (i - 4)));

	n->rx = km_dma_alloc(RX_COUNT * sizeof(struct rx_desc), &n->rx_bus);
	n->tx = km_dma_alloc(TX_COUNT * sizeof(struct tx_desc), &n->tx_bus);
	n->rx_buf = km_dma_alloc(RX_COUNT * BUF_SIZE, &n->rx_buf_bus);
	n->tx_buf = km_dma_alloc(TX_COUNT * BUF_SIZE, &n->tx_buf_bus);
	if (!n->rx || !n->tx || !n->rx_buf || !n->tx_buf)
		return -KM_ENOMEM;
	for (uint32_t i = 0; i < RX_COUNT; i++)
		n->rx[i].addr = n->rx_buf_bus + i * BUF_SIZE;
	for (uint32_t i = 0; i < TX_COUNT; i++) {
		n->tx[i].addr = n->tx_buf_bus + i * BUF_SIZE;
		n->tx[i].status = DONE;
	}
	km_mb();

	wr(n, R_CTRL, (rd(n, R_CTRL) | CTRL_SLU | CTRL_ASDE) & ~(CTRL_LRST | CTRL_ILOS | CTRL_PHY_RST));
	for (uint32_t i = 0; i < 128; i++)
		wr(n, R_MTA + 4 * i, 0);

	wr(n, R_RDBAL, (uint32_t)n->rx_bus);
	wr(n, R_RDBAH, (uint32_t)(n->rx_bus >> 32));
	wr(n, R_RDLEN, RX_COUNT * sizeof(struct rx_desc));
	wr(n, R_RDH, 0);
	wr(n, R_RCTL, RCTL_EN | RCTL_MPE | RCTL_BAM | RCTL_SECRC);
	wr(n, R_RDT, RX_COUNT - 1);

	wr(n, R_TDBAL, (uint32_t)n->tx_bus);
	wr(n, R_TDBAH, (uint32_t)(n->tx_bus >> 32));
	wr(n, R_TDLEN, TX_COUNT * sizeof(struct tx_desc));
	wr(n, R_TDH, 0);
	wr(n, R_TDT, 0);
	wr(n, R_TIPG, 0x00602008); /* the manual's gaps for copper */
	wr(n, R_TCTL, TCTL_EN | TCTL_PSP | 0x0F << 4 | 0x40 << 12);

	/* A frame sent before the link is up is lost, and the first one asks
	 * for an address: give the link a moment. */
	for (int i = 0; i < 100 && !(rd(n, R_STATUS) & STATUS_LU); i++)
		km_msleep(10);
	return 0;
}

static int e1000_probe(const struct km_pci_dev *dev, void **data)
{
	struct km_bar bar;
	struct nic *n;
	int rc;

	if (km_pci_bar(dev, 0, &bar) || (bar.flags & KM_BAR_IO) || bar.size < 0x6000)
		return -KM_ENODEV;
	n = km_alloc(sizeof(*n));
	if (!n)
		return -KM_ENOMEM;
	km_pci_enable(dev, KM_PCI_MEM | KM_PCI_MASTER);
	n->regs = km_mmio_map(bar.addr, bar.size);
	n->net.name = "e1000";
	n->net.data = n;
	n->net.send = e1000_send;
	n->net.recv = e1000_recv;
	rc = n->regs ? start(n) : -KM_ENOMEM;
	if (rc == 0) {
		const uint8_t *m = n->net.mac;
		int msi = km_irq_request(dev, KM_MSI, 0, e1000_interrupt, n) == 0;
		if (msi) {
			wr(n, R_ITR, ITR_GAP);
			wr(n, R_IMS, INT_RX);
		}
		km_printf("e1000: %02x:%02x.%u [%04x:%04x] mac %02x:%02x:%02x:%02x:%02x:%02x, link %s, %s",
			  dev->bus, dev->slot, dev->func, dev->vendor, dev->device,
			  m[0], m[1], m[2], m[3], m[4], m[5],
			  rd(n, R_STATUS) & STATUS_LU ? "up" : "down", msi ? "MSI" : "polled");
		rc = km_net_register(&n->net);
	}
	if (rc) {
		if (n->regs)
			reset(n);
		km_irq_free(dev, 0);
		release(n);
		return rc;
	}
	*data = n;
	return 0;
}

static void e1000_remove(const struct km_pci_dev *dev, void *data)
{
	struct nic *n = data;

	km_net_unregister(&n->net);
	reset(n);
	km_irq_free(dev, 0);
	release(n);
}

static const struct km_pci_driver driver = {
	.name = "e1000",
	.ids = ids,
	.probe = e1000_probe,
	.remove = e1000_remove,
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
