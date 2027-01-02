/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * The Realtek driver against a software RTL8168H (`make r8169test`).  QEMU only
 * has the 8139C+, so what is particular to the 8168 is checked here: the receive
 * gate, the wake-on-LAN state, the PHY, ASPM, the MSI, a transmit kick that gets
 * lost.  The model is ours too: it shows that the driver does what we think the
 * card wants, not that the card wants it.
 */
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <prismos/module.h>

static uint32_t reg_read(uint32_t reg, int size);
static void reg_write(uint32_t reg, int size, uint32_t v);
static uint8_t bar[0x1000];
#define AT(p) ((uint32_t)((const volatile uint8_t *)(p) - bar))
#define km_read8(p) ((uint8_t)reg_read(AT(p), 1))
#define km_read16(p) ((uint16_t)reg_read(AT(p), 2))
#define km_read32(p) reg_read(AT(p), 4)
#define km_write8(p, v) reg_write(AT(p), 1, v)
#define km_write16(p, v) reg_write(AT(p), 2, v)
#define km_write32(p, v) reg_write(AT(p), 4, v)
#include "../sys/modules/r8169/r8169.c"

/* ---- the kernel ------------------------------------------------------------ */

static uint64_t now;
static int allocs, rx_kicks, registered;
static void (*handler)(void *);
static void *handler_data, *drv_data;
static const struct km_pci_driver *drv;
static uint32_t lnkctl = 0x1011u << 16 | 0x0043, devctl = 0x5810; /* no snoop, relaxed order */
static int no_msi;

static char last_log[256];
void km_log(const char *t, size_t n)
{
	snprintf(last_log, sizeof(last_log), "%.*s", (int)n, t);
	printf("  %s\n", last_log);
}
void *km_alloc(size_t n) { allocs++; return calloc(1, n); }
void km_free(void *p) { if (p) allocs--; free(p); }
void *km_dma_alloc(size_t n, uint64_t *bus)
{
	void *p = aligned_alloc(4096, (n + 4095) & ~4095ul);
	memset(p, 0, n);
	*bus = (uint64_t)p;
	allocs++;
	return p;
}
void km_dma_free(void *p, size_t n) { (void)n; if (p) allocs--; free(p); }
void *km_mmio_map(uint64_t a, uint64_t n) { assert(a == 0x52004000 && n == 0x1000); return bar; }
uint64_t km_now_us(void) { return now += 5; }
void km_udelay(uint32_t us) { now += us; }
void km_msleep(uint32_t ms) { now += ms * 1000; }
uint32_t km_pci_read32(const struct km_pci_dev *d, uint8_t off)
{
	(void)d;
	switch (off) {
	case 0x04: return 0x00100007;
	case 0x34: return 0x40;
	case 0x40: return 0x00005001;	       /* power management, then */
	case 0x50: return 0x00027010;	       /* PCI Express */
	case 0x58: return devctl;
	case 0x60: return lnkctl;
	}
	return 0;
}
void km_pci_write32(const struct km_pci_dev *d, uint8_t off, uint32_t v)
{
	(void)d;
	if (off == 0x58) { assert(!(v >> 16)); devctl = v; return; }
	assert(off == 0x60);
	lnkctl = (lnkctl & 0xFFFF0000) | (v & 0xFFFF);
}
/* As on the real card: I/O ports, then registers in BAR 2, MSI-X in BAR 4. */
int km_pci_bar(const struct km_pci_dev *d, uint32_t i, struct km_bar *b)
{
	(void)d;
	if (i == 0) *b = (struct km_bar){ 0x3000, 0x100, KM_BAR_IO };
	else if (i == 2) *b = (struct km_bar){ 0x52004000, 0x1000, 0 };
	else if (i == 4) *b = (struct km_bar){ 0x52000000, 0x4000, 0 };
	else return -KM_ENODEV;
	return 0;
}
void km_pci_enable(const struct km_pci_dev *d, uint16_t b) { (void)d; assert(b & KM_PCI_MASTER); }
int km_irq_request(const struct km_pci_dev *d, uint32_t kind, uint32_t i, void (*h)(void *), void *data)
{
	(void)d;
	assert(kind == KM_MSI && i == 0);
	if (no_msi) return -KM_ENODEV;
	handler = h; handler_data = data;
	return 0;
}
void km_irq_free(const struct km_pci_dev *d, uint32_t i) { (void)d; (void)i; handler = NULL; }
int km_net_register(const struct km_netdev *nd) { (void)nd; registered = 1; return 0; }
void km_net_unregister(const struct km_netdev *nd) { (void)nd; registered = 0; }
void km_net_rx(const struct km_netdev *nd) { (void)nd; rx_kicks++; }
int km_pci_register(const struct km_pci_driver *d) { drv = d; return 1; }
void km_pci_unregister(const struct km_pci_driver *d) { (void)d; }

/* ---- the card -------------------------------------------------------------- */

static struct {
	uint8_t cr, cfg, mcu, pmch, tppoll_lost;
	uint16_t imr, isr, cpcr, rms;
	uint32_t tcr, rcr, misc, macocp, phyocp;
	uint64_t txring, rxring, tally;
	uint16_t phy[32];
	uint8_t filter[8], broken;
	uint32_t eri[0x600 / 4], eridr, eriar, patch[16], ocp[0x8000];
	int sorter; /* 0: stuck in the wake-on-LAN state; 1: stopped; 2: started again */
	uint8_t cfg2, cfg3, cfg5, dllpr, misc1;
	uint16_t ephy[32];
	uint32_t ephyar;
	int lose; /* frames are not written */
	int link, line; /* line: what the MSI was raised for is still there */
	uint32_t txi, rxi;
	int interrupts, tx_frames, aneg;
	uint8_t last_tx[2048];
	uint32_t last_len;
} c;

static void power_on(void)
{
	memset(&c, 0, sizeof(c));
	c.tcr = 0x54100000;		/* 8168H */
	c.mcu = 0x80 | 0x32;		/* the firmware left it in wake-on-LAN mode */
	c.ocp[0xE8DE / 2] = 0x4000;
	c.cfg2 = 0xBD; c.cfg3 = 0x62; c.cfg5 = 0x03; c.dllpr = c.misc1 = 0xC0;	/* power saving on */
	c.eri[0xDC / 4] = 0x01;		/* running, still on wake-up frames */
	for (int i = 0; i < 16; i++) c.patch[i] = 0x8000;	/* another system's */
	c.misc = 0x00080000;		/* gate closed */
	c.phy[0] = 0x1800;		/* powered down */
	c.phy[4] = 0x0061;		/* 10 Mb/s only, as for wake-on-LAN */
}

static void update_msi(void)
{
	int line = (c.isr & c.imr) != 0;
	int edge = line && !c.line;
	c.line = line;
	if (edge && handler) {
		c.interrupts++;
		handler(handler_data);
	}
}

static void transmit(void)
{
	struct desc *r = (struct desc *)c.txring;
	assert(c.cr & CR_TE);
	while (r[c.txi].opts1 & D_OWN) {
		uint32_t o = r[c.txi].opts1;
		assert((o & (D_FS | D_LS)) == (D_FS | D_LS));
		c.last_len = o & D_LEN;
		assert(c.last_len >= 60 && c.last_len <= 1518);
		memcpy(c.last_tx, (void *)r[c.txi].addr, c.last_len);
		r[c.txi].opts1 = o & ~D_OWN;
		c.tx_frames++;
		c.txi = o & D_EOR ? 0 : c.txi + 1;
		assert(c.txi < TX_COUNT);
	}
}

static const uint8_t mac[6] = { 0x02, 0x11, 0x22, 0x33, 0x44, 0x55 };

/* A frame from the wire; 0 when the card drops it. */
static int receive(const uint8_t *f, uint32_t len, uint32_t err)
{
	struct desc *r = (struct desc *)c.rxring;
	if (!(c.cr & CR_RE) || (c.misc & 0x00080000) || (c.mcu & 0x80) || !(c.rcr & RCR_AB))
		return 0;
	/* what sorts them was never started again, or is patched: ours are lost */
	if (!memcmp(f, mac, 6)) {
		if (c.sorter != 2)
			return 0;
		for (int i = 3; i <= 12; i++) /* FC26 to FC38 */
			if (c.patch[i])
				return 0;
	}
	/* the filter: empty after a reset, whatever the registers read */
	if (!memcmp(f, mac, 6) && !(c.rcr & RCR_AAP) && (c.broken || memcmp(c.filter, mac, 6)))
		return 0;
	if (!(r[c.rxi].opts1 & D_OWN)) {
		c.isr |= INT_RDU;
		update_msi();
		return 0;
	}
	uint32_t o = r[c.rxi].opts1;
	assert(len + 4 <= c.rms && len + 4 <= (o & D_LEN));
	if (!(devctl & 0x810) && !c.lose) /* else what was there before */
		memcpy((void *)r[c.rxi].addr, f, len);
	memset((uint8_t *)r[c.rxi].addr + len, 0xCC, 4);
	r[c.rxi].opts1 = (o & D_EOR) | D_FS | D_LS | err | (len + 4);
	c.rxi = o & D_EOR ? 0 : c.rxi + 1;
	assert(c.rxi < RX_COUNT);
	c.isr |= err ? INT_RER : INT_ROK;
	update_msi();
	return 1;
}

static uint32_t reg_read(uint32_t r, int size)
{
	(void)size;
	if (r < 6) return mac[r];
	switch (r) {
	case R_CR: return c.cr;
	case R_ISR: return c.isr;
	case R_DTCCR: return 0;
	case R_IMR: return c.imr;
	case R_TCR: return c.tcr;
	case R_RCR: return c.rcr;
	case R_CPCR: return c.cpcr;
	case R_PHYSTAT: return c.link ? 0x13 : 0;
	case R_PMCH: return c.pmch;
	case R_MCU: return c.mcu;
	case R_MISC: return c.misc;
	case R_MACOCP: return c.macocp;
	case R_CFG2: return c.cfg2;
	case R_CFG5: return c.cfg5;
	case R_CFG3: return c.cfg3;
	case R_DLLPR: return c.dllpr;
	case R_MISC1: return c.misc1;
	case R_EPHYAR: return c.ephyar;
	case R_ERIDR: return c.eridr;
	case R_ERIAR: return c.eriar;
	case R_PHYOCP: return c.phyocp;
	}
	fprintf(stderr, "read of register %02x\n", r);
	abort();
}

static void reg_write(uint32_t r, int size, uint32_t v)
{
	int on = c.cr & (CR_TE | CR_RE);
	switch (r) {
	case R_CR:
		assert(size == 1);
		if (v & CR_RST) {
			assert(c.misc & 0x00080000); /* gate closed first */
			memset(c.filter, 0, 8);
			c.imr = c.isr = 0; c.cr = 0; c.txring = c.rxring = 0; c.txi = c.rxi = 0; c.line = 0;
		} else {
			assert(c.txring && c.rxring && !(c.mcu & 0x80));
			c.cr = v;
		}
		return;
	case R_IDR: assert(!on && c.cfg == 0xC0 && c.filter[4]); memcpy(c.filter, &v, 4); return;
	case R_IDR + 4: assert(!on && c.cfg == 0xC0); memcpy(c.filter + 4, &v, 4); return;
	case R_DTCCR + 4: c.tally = (uint64_t)v << 32; return;
	case R_DTCCR: {
		assert(v & 8);
		uint8_t *t = (uint8_t *)(c.tally | (v & ~63u));
		*(uint64_t *)t = 7; *(uint64_t *)(t + 16) = 3;
		*(uint64_t *)(t + 40) = 5; *(uint64_t *)(t + 48) = 6;
		return;
	}
	case R_IMR: assert(size == 2); c.imr = v; update_msi(); return;
	case R_ISR: assert(size == 2); c.isr &= ~v; update_msi(); return;
	case R_TCR: assert(on); c.tcr = (c.tcr & 0x7CF00000) | v; return;
	case R_RCR: assert(on || !(v & RCR_ACCEPT)); c.rcr = v; return;
	case R_MAR: case R_MAR + 4: return;
	case R_CFG9346: c.cfg = v; return;
	case R_CPCR: assert(!on && c.cfg == 0xC0); c.cpcr = v; return;
	case R_INTRMIT: case R_MTPS: return;
	case R_RMS: c.rms = v; return;
	case R_TNPDS: assert(!on && !(v & 0xFF)); c.txring = (c.txring & ~0xFFFFFFFFull) | v; return;
	case R_TNPDS + 4: c.txring = (uint64_t)v << 32; return;
	case R_RDSAR: assert(!on && !(v & 0xFF)); c.rxring = (c.rxring & ~0xFFFFFFFFull) | v; return;
	case R_RDSAR + 4: c.rxring = (uint64_t)v << 32; return;
	case R_PMCH: c.pmch = v; return;
	case R_MCU: c.mcu = v; return;
	case R_MISC: c.misc = v; return;
	case R_TPPOLL:
		assert(size == 1 && v == TPPOLL_NPQ);
		if (c.tppoll_lost) c.tppoll_lost--;
		else transmit();
		return;
	case R_CFG2: assert(size == 1 && c.cfg == 0xC0); c.cfg2 = v; return;
	case R_CFG5: assert(size == 1 && c.cfg == 0xC0); c.cfg5 = v; return;
	case R_CFG3: assert(size == 1 && c.cfg == 0xC0); c.cfg3 = v; return;
	case R_DLLPR: assert(size == 1 && !on); c.dllpr = v; return;
	case R_MISC1: assert(size == 1 && !on); c.misc1 = v; return;
	case R_EPHYAR:
		if (v >> 31) c.ephy[v >> 16 & 31] = v & 0xFFFF;
		c.ephyar = v >> 31 ? v & 0x7FFFFFFF : 1u << 31 | v | c.ephy[v >> 16 & 31];
		return;
	case R_ERIDR: c.eridr = v; return;
	case R_ERIAR: {
		uint32_t a = v & 0xFFF;
		assert((v & 0x7FFFF000) == 0xF000 && a < 0x600 && !(a & 3) && !(on && v >> 31));
		if (v >> 31) {
			if (a == 0xDC && !(c.eridr & 1)) c.sorter = 1;
			else if (a == 0xDC && c.sorter == 1) c.sorter = 2;
			c.eri[a / 4] = c.eridr;
		} else
			c.eridr = c.eri[a / 4];
		c.eriar = (v & 0x7FFFFFFF) | (v >> 31 ? 0 : 1u << 31);
		return;
	}
	case R_MACOCP:
	{
		uint32_t a = (v & 0x7FFF0000) >> 15;
		if (a >= 0xFC20) {
			assert(v >> 31 && !on);
			c.patch[(a - 0xFC20) / 2] = v & 0xFFFF;
			return;
		}
		assert(a == 0xE8DE || a == 0xE056 || a == 0xE052 || a == 0xE0D6 || a == 0xE63E ||
		       a == 0xC094 || a == 0xC09E || a == 0xD412 || a == 0xD420);
		if (v >> 31) c.ocp[a / 2] = v & 0xFFFF;
		c.macocp = c.ocp[a / 2];
		return;
	}
	case R_PHYOCP: {
		uint32_t a = (v & 0x7FFF0000) >> 15, i = (a - 0xA400) / 2;
		if (v == 0xC426u << 15) { c.phyocp = 1u << 31 | 0x1388; return; }
		assert(a >= 0xA400 && i < 32);
		if (v >> 31) {
			c.phy[i] = v & 0xFFFF;
			if (i == 0 && (v & 0x0200)) { c.aneg++; assert(c.pmch >> 6 == 3); }
			c.phyocp = v & 0x7FFFFFFF;
		} else
			c.phyocp = 1u << 31 | c.phy[i];
		return;
	}
	}
	fprintf(stderr, "write of register %02x\n", r);
	abort();
}

/* ---- checks ---------------------------------------------------------------- */

static const struct km_pci_dev dev = { .vendor = 0x10ec, .device = 0x8168, .class_code = 2, .revision = 0x15, .bus = 1 };
static struct nic *nic;

static void load(void)
{
	assert(drv->probe(&dev, &drv_data) == 0 && registered);
	nic = drv_data;
}

static void unload(void)
{
	drv->remove(&dev, drv_data);
	assert(!registered && !allocs && !(c.cr & (CR_TE | CR_RE)) && !c.imr);
	uint8_t f[60] = { 0 };
	assert(!receive(f, 60, 0)); /* no write to freed memory */
}

static uint8_t *frame(uint32_t len, uint32_t seed)
{
	static uint8_t f[2048];
	for (uint32_t i = 0; i < len; i++) f[i] = (uint8_t)(seed * 31 + i * 7);
	return f;
}

static void check_recv(uint32_t len, uint32_t seed)
{
	uint8_t got[1600];
	assert(nic->net.recv(nic, got, sizeof(got)) == (long)len);
	assert(!memcmp(got, frame(len, seed), len));
}

int main(void)
{
	uint8_t buf[1600];

	km_init();
	power_on();
	load();
	assert(nic->net.mac[5] == 0x55 && !(lnkctl & 3) && (lnkctl & 0x40));
	assert(c.aneg == 1 && !(c.phy[0] & 0x0800) && (c.phy[9] & 0x200) && (c.phy[4] & 0x1E0) == 0x1E0);
	assert((c.ocp[0xE8DE / 2] & 0xC000) == 0x8000);
	assert(c.eri[0xC8 / 4] == 0x00080002 && c.eri[0xE8 / 4] == 0x00100006 && c.eri[0xDC / 4] == 0x1D);
	assert(c.cpcr == 0x2000 && devctl == 0x5000);
	assert(!(c.cfg3 & 2) && !(c.dllpr & 0xC0) && !(c.misc1 & 0x40) && c.ephy[5] == 0x2089 && c.ephy[1] == 0x068B);
	assert(c.ocp[0xD412 / 2] == (3200 & 0xFFF) && c.eri[0x5F0 / 4] == 0x4F87);
	assert(!(c.cfg2 & 0x80) && !(c.cfg5 & 1) && c.sorter == 2);

	assert(nic->net.send(nic, frame(60, 1), 60) == -KM_ENETDOWN);
	c.link = 1;
	now += 300000;
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 0 && !strcmp(last_log, "r8169: link 1000 Mb/s"));
	nic->net.report(nic);
	assert(strstr(last_log, "sent 7 (3 failed, 0 waiting), received 5 for us, 6 broadcast"));
	assert(nic->net.send(nic, frame(1519, 1), 1519) == -KM_EINVAL);

	for (uint32_t i = 0; i < 1000; i++) {
		uint32_t len = 14 + i * 37 % 1505, sent = len < 60 ? 60 : len;
		assert(nic->net.send(nic, frame(len, i), len) == 0);
		assert(c.tx_frames == (int)i + 1 && c.last_len == sent && !memcmp(c.last_tx, frame(len, i), len));
		for (uint32_t k = len; k < sent; k++) assert(c.last_tx[k] == 0); /* nothing leaks */
	}
	puts("PASS 1000 frames sent, padding clean");

	c.tppoll_lost = 1;
	assert(nic->net.send(nic, frame(100, 7), 100) == 0 && c.tx_frames == 1000);
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 0 && c.tx_frames == 1001);
	c.tppoll_lost = 255;
	for (int i = 0; i < TX_COUNT; i++) assert(nic->net.send(nic, frame(100, 7), 100) == 0);
	assert(nic->net.send(nic, frame(100, 7), 100) == -KM_EIO); /* stuck: an answer, not a hang */
	c.tppoll_lost = 0;
	assert(nic->net.send(nic, frame(100, 7), 100) == 0 && c.tx_frames == 1001 + TX_COUNT + 1);
	puts("PASS lost kicks are repeated");

	uint8_t us[60] = { 0x02, 0x11, 0x22, 0x33, 0x44, 0x55 };
	assert(receive(us, 60, 0) && nic->net.recv(nic, buf, sizeof(buf)) == 60);
	now += 9000000;
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 0 && !(c.rcr & RCR_AAP)); /* it works: left alone */
	unload();
	power_on();
	c.link = c.broken = 1;
	load();
	assert(!receive(us, 60, 0));
	now += 9000000;
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 0 && (c.rcr & RCR_AAP));
	assert(receive(us, 60, 0) && nic->net.recv(nic, buf, sizeof(buf)) == 60);
	assert(strstr(last_log, "for our address now"));
	nic->net.report(nic);
	assert(nic->got_us == 1);
	unload();
	power_on();
	c.link = 1;
	load();
	puts("PASS address filter filled, and opened when it does not work");

	for (uint32_t i = 0; i < 1000; i++) {
		assert(receive(frame(60 + i % 1455, i), 60 + i % 1455, 0));
		check_recv(60 + i % 1455, i);
		if (i % 3 == 0) assert(nic->net.recv(nic, buf, sizeof(buf)) == 0);
	}
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 0);
	assert(!nic->late && !nic->never && !nic->zero);
	puts("PASS 1000 frames received");
	c.lose = 1;
	assert(receive(us, 60, 0) && nic->net.recv(nic, buf, sizeof(buf)) == 60);
	c.lose = 0;
	assert(nic->never == 1 && receive(us, 60, 0));
	nic->net.report(nic);
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 60 && !memcmp(buf, us, 60) && nic->never == 1);
	while (nic->masked) assert(nic->net.recv(nic, buf, sizeof(buf)) == 0);
	puts("PASS a frame that memory does not get is noted");

	int before = c.interrupts, kicks = rx_kicks;
	for (uint32_t i = 0; i < 200; i++) assert(receive(frame(500, i), 500, 0));
	assert(c.interrupts == before + 1 && rx_kicks == kicks + 1);
	for (uint32_t i = 0; i < 200; i++) check_recv(500, i);
	assert(receive(frame(90, 3), 90, 0)); /* between the last recv and the unmasking */
	check_recv(90, 3);
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 0);
	while (nic->masked) assert(nic->net.recv(nic, buf, sizeof(buf)) == 0);
	before = c.interrupts;
	assert(receive(frame(90, 4), 90, 0) && c.interrupts == before + 1);
	check_recv(90, 4);
	assert(nic->net.recv(nic, buf, sizeof(buf)) == 0);
	puts("PASS one interrupt per batch, none lost");

	int got = 0;
	for (uint32_t i = 0; i < RX_COUNT + 50; i++) got += receive(frame(300, i), 300, 0);
	assert(got == RX_COUNT);
	for (uint32_t i = 0; i < RX_COUNT; i++) check_recv(300, i);
	while (nic->masked) assert(nic->net.recv(nic, buf, sizeof(buf)) == 0);
	assert(receive(frame(300, 9), 300, 0));
	check_recv(300, 9);
	assert(receive(frame(80, 1), 80, D_ERR) && receive(frame(80, 2), 80, 0));
	assert(nic->net.recv(nic, buf, sizeof(buf)) < 0);
	check_recv(80, 2);
	assert(receive(frame(1000, 1), 1000, 0) && nic->net.recv(nic, buf, 100) < 0); /* small buffer */
	puts("PASS overrun, bad frames");

	unload();
	for (int i = 0; i < 20; i++) { load(); unload(); }
	assert(c.aneg >= 1);
	int aneg = c.aneg;
	load();
	assert(c.aneg == aneg); /* a good link is not negotiated again */
	unload();
	no_msi = 1;
	load();
	assert(!c.imr && receive(frame(70, 5), 70, 0));
	check_recv(70, 5);
	unload();
	puts("PASS loaded and unloaded, without an MSI too");

	struct km_pci_dev old = dev;
	old.device = 0x8139; old.revision = 0x10;
	assert(drv->probe(&old, &drv_data) == -KM_ENODEV && !allocs);
	puts("PASS plain 8139 refused");
	return 0;
}
