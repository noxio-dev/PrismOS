/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * The interface between the PrismOS kernel and its modules (docs/MODULES.md).
 *
 * A module is one relocatable object, `name.kmod`:
 *
 *     #include <prismos/module.h>
 *
 *     KM_MODULE("hello", "GPL-3.0-or-later", "says hello");
 *
 *     int km_init(void) { km_printf("hello"); return 0; }
 *     void km_exit(void) { }
 *
 *     cc $(KM_CFLAGS) -c hello.c -o hello.kmod
 *
 * `km_init` returns 0, or a negative errno and the module is dropped.  Without
 * `km_exit` it cannot be unloaded.  What the module registered or allocated it
 * must give back itself.  Module code runs in the kernel: no libc, no floating
 * point, and a wild pointer stops the machine.
 *
 * Errors are Linux's numbers, negated.
 */
#ifndef PRISMOS_MODULE_H
#define PRISMOS_MODULE_H

#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

/* Changes when a module has to be rebuilt; the kernel refuses any other. */
#define KM_ABI "1"

#define KM_ENODEV 19
#define KM_ENOMEM 12
#define KM_EIO 5
#define KM_EINVAL 22
#define KM_ENETDOWN 100

/* ---- what the module says about itself (`modinfo`) ----------------------- */

#define KM_CAT_(a, b) a##b
#define KM_CAT(a, b) KM_CAT_(a, b)
#define KM_INFO(key, value)                                                   \
	static const char KM_CAT(km_info_, __COUNTER__)[]                     \
		__attribute__((used, section(".modinfo"), aligned(1))) = key "=" value
#define KM_MODULE(name, license, description)                                 \
	KM_INFO("abi", KM_ABI);                                               \
	KM_INFO("name", name);                                                \
	KM_INFO("license", license);                                          \
	KM_INFO("description", description)

int km_init(void);
void km_exit(void);

/* ---- log ------------------------------------------------------------------ */

/* One line for the kernel log, on the console too when the boot is verbose. */
void km_log(const char *text, size_t len);

/* ---- memory --------------------------------------------------------------- */

void *km_alloc(size_t size); /* zeroed; NULL when there is none */
void km_free(void *p);

/* Zeroed contiguous pages a device can reach.  Give the device `*bus`, never
 * the pointer. */
void *km_dma_alloc(size_t size, uint64_t *bus);
void km_dma_free(void *p, size_t size);

/* Uncached access to device registers.  Never unmapped. */
void *km_mmio_map(uint64_t addr, uint64_t len);

/* ---- time ----------------------------------------------------------------- */

uint64_t km_now_us(void);
void km_udelay(uint32_t us); /* busy */
void km_msleep(uint32_t ms); /* the CPU rests; not in send / recv */

/* ---- PCI ------------------------------------------------------------------ */

struct km_pci_id {
	uint16_t vendor, device;
};

struct km_pci_dev {
	uint16_t vendor, device;
	uint8_t class_code, subclass, progif, revision;
	uint8_t bus, slot, func;
	uint8_t irq_line;
};

struct km_bar {
	uint64_t addr, size;
	uint32_t flags;
};
#define KM_BAR_IO 1u /* I/O ports, not memory */

struct km_pci_driver {
	const char *name;
	const struct km_pci_id *ids; /* ends with { 0, 0 } */
	/* 0 when the device is taken, after setting *data. */
	int (*probe)(const struct km_pci_dev *dev, void **data);
	void (*remove)(const struct km_pci_dev *dev, void *data);
};

/* Probes every device of the table that is free.  Returns how many were taken;
 * the structure must stay until km_pci_unregister, which removes them. */
int km_pci_register(const struct km_pci_driver *drv);
void km_pci_unregister(const struct km_pci_driver *drv);

uint32_t km_pci_read32(const struct km_pci_dev *dev, uint8_t offset);
void km_pci_write32(const struct km_pci_dev *dev, uint8_t offset, uint32_t value);
int km_pci_bar(const struct km_pci_dev *dev, uint32_t index, struct km_bar *out);

#define KM_PCI_IO 1u
#define KM_PCI_MEM 2u
#define KM_PCI_MASTER 4u
void km_pci_enable(const struct km_pci_dev *dev, uint16_t bits);

/* ---- interrupts ----------------------------------------------------------- */

/* Have the device's message `index` call `handler(data)`.  KM_MSI has one
 * message, index 0; KM_MSIX one per entry of the device's table.  A device uses
 * one kind or the other.
 *
 * Returns 0, or a negative errno: -KM_ENODEV when the device cannot do it (old
 * cards; any device on arm64 for now).  A driver should then go on by polling.
 *
 * The handler interrupts anything, the rest of its own driver included: it may
 * read and write device registers and call km_net_rx, nothing else. */
#define KM_MSI 1u
#define KM_MSIX 2u
int km_irq_request(const struct km_pci_dev *dev, uint32_t kind, uint32_t index,
		   void (*handler)(void *data), void *data);

/* The handler does not run any more once this returns.  Quiet the device first. */
void km_irq_free(const struct km_pci_dev *dev, uint32_t index);

/* The table of a driver, written once.  It also tells `modprobe` which devices
 * the module is for:
 *
 *     #define IDS(X) X(8086, 100e) X(8086, 100f)
 *     KM_PCI_TABLE(ids, IDS);
 */
#define KM_PCI_ENTRY_(v, d) { 0x##v, 0x##d },
#define KM_PCI_INFO_(v, d) "pci=" #v ":" #d "\0"
#define KM_PCI_TABLE(table, list)                                             \
	static const struct km_pci_id table[] = { list(KM_PCI_ENTRY_) { 0, 0 } }; \
	static const char KM_CAT(km_info_, __COUNTER__)[]                     \
		__attribute__((used, section(".modinfo"), aligned(1))) = list(KM_PCI_INFO_)

/* ---- network cards -------------------------------------------------------- */

struct km_netdev {
	const char *name;
	void *data;
	uint8_t mac[6];
	/* One Ethernet frame, without its checksum.  0 or a negative errno. */
	int (*send)(void *data, const void *frame, size_t len);
	/* The next frame received: its length, 0 when there is none, negative
	 * for one to skip.  Called until it returns 0 after km_net_rx, and from
	 * time to time without it, so a card with no interrupt works too. */
	long (*recv)(void *data, void *buf, size_t size);
	/* May be NULL.  Nobody answers on this network: log what the card knows
	 * (its counters, its state), for whoever has to find out why. */
	void (*report)(void *data);
};

/* Calls to send and recv never overlap.  They may start before the function
 * returns, and have stopped when km_net_unregister does. */
int km_net_register(const struct km_netdev *nd);
void km_net_unregister(const struct km_netdev *nd);

/* Frames are waiting.  This is what the interrupt handler calls. */
void km_net_rx(const struct km_netdev *nd);

/* ---- helpers -------------------------------------------------------------- */

void *memcpy(void *to, const void *from, size_t n);
void *memmove(void *to, const void *from, size_t n);
void *memset(void *p, int c, size_t n);
int memcmp(const void *a, const void *b, size_t n);

/* %s %c %d %u %x %p %%, `l` or `z` before a number, `0` and a width. */
__attribute__((format(printf, 1, 2), unused)) static void km_printf(const char *fmt, ...)
{
	char out[256];
	size_t n = 0;
	va_list ap;

#define KM_PUT(c) do { if (n < sizeof(out)) out[n++] = (c); } while (0)
	va_start(ap, fmt);
	for (; *fmt; fmt++) {
		if (*fmt != '%') {
			KM_PUT(*fmt);
			continue;
		}
		char pad = ' ', digits[20];
		int width = 0, wide = 0, len = 0;
		if (*++fmt == '0')
			pad = '0';
		for (; *fmt >= '0' && *fmt <= '9'; fmt++)
			width = width * 10 + (*fmt - '0');
		for (; *fmt == 'l' || *fmt == 'z'; fmt++)
			wide = 1;
		if (*fmt == 's') {
			for (const char *s = va_arg(ap, const char *); *s; s++)
				KM_PUT(*s);
			continue;
		}
		if (*fmt == 'c' || *fmt == '%') {
			KM_PUT(*fmt == 'c' ? (char)va_arg(ap, int) : '%');
			continue;
		}
		if (!*fmt)
			break;
		unsigned base = *fmt == 'x' || *fmt == 'p' ? 16 : 10;
		uint64_t v;
		if (*fmt == 'd') {
			int64_t d = wide ? va_arg(ap, long) : va_arg(ap, int);
			if (d < 0)
				KM_PUT('-');
			v = d < 0 ? -(uint64_t)d : (uint64_t)d;
		} else {
			v = wide || *fmt == 'p' ? va_arg(ap, unsigned long) : va_arg(ap, unsigned);
		}
		do
			digits[len++] = "0123456789abcdef"[v % base];
		while ((v /= base) != 0);
		for (; width > len; width--)
			KM_PUT(pad);
		while (len > 0)
			KM_PUT(digits[--len]);
	}
	va_end(ap);
#undef KM_PUT
	km_log(out, n);
}

static inline uint8_t km_read8(const volatile void *reg)
{
	return *(const volatile uint8_t *)reg;
}

static inline void km_write8(volatile void *reg, uint8_t v)
{
	*(volatile uint8_t *)reg = v;
}

static inline uint16_t km_read16(const volatile void *reg)
{
	return *(const volatile uint16_t *)reg;
}

static inline void km_write16(volatile void *reg, uint16_t v)
{
	*(volatile uint16_t *)reg = v;
}

static inline uint32_t km_read32(const volatile void *reg)
{
	return *(const volatile uint32_t *)reg;
}

static inline void km_write32(volatile void *reg, uint32_t v)
{
	*(volatile uint32_t *)reg = v;
}

/* Order memory a device reads or writes against its registers. */
static inline void km_mb(void)
{
	__sync_synchronize();
}

#endif
