/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <prism.inc>
#include "../loader/platform.h"
#include "../loader/fs.h"
#include "../loader/input.h"
#include "../loader/kms.h"
#include "../loader/ps2.h"
#include "bios.h"

void loader_main(void);

uint32_t bios_drive;
static void (*thunk)(void);

void bios_call(struct bios_regs *r)
{
    memcpy((void *)BIOS_REGS, r, sizeof *r);
    thunk();
    memcpy(r, (void *)BIOS_REGS, sizeof *r);
}

/* ---- VGA text console --------------------------------------------------- */

static volatile uint16_t *const vga = (volatile uint16_t *)0xB8000;

static uint16_t cellval(char c, int fg, int bg) { return (uint8_t)c | ((bg << 4 | fg) << 8); }

static void vga_put(int x, int y, char c, int fg, int bg) { vga[y * 80 + x] = cellval(c, fg, bg & 7); }

static void vga_clear(int fg, int bg)
{
    for (int i = 0; i < 80 * 25; i++) vga[i] = cellval(' ', fg, bg & 7);
}

static void vga_scroll(int fg, int bg)
{
    for (int i = 0; i < 80 * 24; i++) vga[i] = vga[i + 80];
    for (int i = 80 * 24; i < 80 * 25; i++) vga[i] = cellval(' ', fg, bg & 7);
}

static void vga_cursor(int x, int y, int visible)
{
    uint16_t pos = y * 80 + x;
    outb(0x3D4, 0x0F); outb(0x3D5, pos & 0xFF);
    outb(0x3D4, 0x0E); outb(0x3D5, pos >> 8);
    outb(0x3D4, 0x0A);
    uint8_t v = inb(0x3D5);
    outb(0x3D5, visible ? (v & ~0x20) : (v | 0x20));
}

static struct term_backend vga_term = {
    80, 25, vga_put, vga_clear, vga_scroll, vga_cursor, serial_raw
};

/* ---- keyboard modifiers, pointer ------------------------------------------ */

/* The BIOS data area keeps the shift flags, USB legacy emulation included:
 * R/L shift (0x01/0x02), ctrl (0x04), alt (0x08).  Best effort -- read
 * along the polls, it costs nothing. */
int plat_key_mods(void)
{
    uint8_t f = *(volatile uint8_t *)0x417;
    return ((f & 0x03) ? INPUT_MOD_SHIFT : 0)
         | ((f & 0x04) ? INPUT_MOD_CTRL : 0)
         | ((f & 0x08) ? INPUT_MOD_ALT : 0);
}

int plat_mouse_present(void) { return ps2_mouse_present(); }
const char *plat_mouse_kind(void) { return ps2_mouse_present() ? "relative (PS/2)" : "none"; }

int plat_mouse_poll(int *dx, int *dy, int *wheel, int *buttons)
{
    return ps2_mouse_poll(dx, dy, wheel, buttons);
}

/* ---- time, keyboard, reboot ---------------------------------------------- */

uint64_t plat_ms(void)
{
    return (uint64_t)*(volatile uint32_t *)0x46C * 54925 / 1000;
}

void plat_sleep(unsigned ms)
{
    while (ms) {
        unsigned n = ms > 1000 ? 1000 : ms;
        struct bios_regs r = { 0 };
        r.intno = 0x15; r.eax = 0x8600;
        r.ecx = (n * 1000) >> 16; r.edx = (n * 1000) & 0xFFFF;
        bios_call(&r);
        ms -= n;
    }
}

void plat_idle(void)
{
    struct bios_regs r = { 0 };
    r.intno = 0x15; r.eax = 0x8600; r.ecx = 0; r.edx = 2000;
    bios_call(&r);
}

/* INT 16h AH=01h: the key waiting in the BIOS buffer, without taking it.
 * Returns its AX (ascii | scan << 8), or -1 when the buffer is empty. */
static int bios_key_peek(void)
{
    struct bios_regs r = { 0 };
    r.intno = 0x16; r.eax = 0x0100;
    bios_call(&r);
    if (r.eflags & FLAG_ZF) return -1;
    return (int)(r.eax & 0xFFFF);
}

/* Some BIOSes (seen on an ASRock board with a USB keyboard) queue a
 * navigation key twice for one press -- the menu then moved two entries
 * where other machines moved one.  The interrupt that delivers the second
 * copy is only let through while a BIOS call runs (boot1's thunk does an
 * `sti` around the INT only), so wait a few ms in a call that lets it in,
 * then swallow identical copies that are already queued.  A person cannot
 * press a key twice in 8 ms, and a held key repeats every 33 ms or more, so
 * real presses and auto-repeat are untouched; at worst a pile-up of repeats
 * behind a slow redraw collapses into one step. */
static void bios_key_coalesce(int ax)
{
    plat_sleep(8);
    for (int n = 0; n < 8; n++) {
        if (bios_key_peek() != ax) break;
        struct bios_regs r = { 0 };
        r.intno = 0x16; r.eax = 0x0000;
        bios_call(&r);                      /* take and drop the copy */
    }
}

int plat_key_poll(void)
{
    int k = serial_key();
    if (k) return k;
    if (bios_key_peek() < 0) return 0;
    struct bios_regs r = { 0 };
    r.intno = 0x16; r.eax = 0x0000;
    bios_call(&r);
    int ascii = r.eax & 0xFF, scan = (r.eax >> 8) & 0xFF;
    if (ascii && ascii != 0xE0) return ascii;
    switch (scan) {
    case 0x48: case 0x50: case 0x4B: case 0x4D:    /* arrows */
    case 0x47: case 0x4F: case 0x49: case 0x51:    /* home end pgup pgdn */
        bios_key_coalesce((int)(r.eax & 0xFFFF));
        break;
    }
    switch (scan) {
    case 0x48: return KEY_UP;   case 0x50: return KEY_DOWN;
    case 0x4B: return KEY_LEFT; case 0x4D: return KEY_RIGHT;
    case 0x47: return KEY_HOME; case 0x4F: return KEY_END;
    case 0x49: return KEY_PGUP; case 0x51: return KEY_PGDN;
    case 0x53: return KEY_DEL;  case 0x52: return KEY_INS;
    case 0x85: return KEY_F1 + 10; case 0x86: return KEY_F1 + 11;
    }
    if (scan >= 0x3B && scan <= 0x44) return KEY_F1 + (scan - 0x3B);
    return 0;
}

void plat_reboot(void)
{
    for (int i = 0; i < 0x10000 && (inb(0x64) & 2); i++) ;
    outb(0x64, 0xFE);
    for (int i = 0; i < 100000; i++) __asm__ volatile("pause");
    static const uint8_t nullidt[10] = { 0 };       /* triple fault */
    __asm__ volatile("lidt %0; int3" : : "m"(nullidt));
    for (;;) __asm__ volatile("hlt");
}

void plat_shutdown(void)
{
    __asm__ volatile("cli");

    outw(0x604, 0x2000);

    outw(0xB004, 0x2000);

    for (;;) {
        __asm__ volatile("hlt");
    }
}

/* ---- memory -------------------------------------------------------------- */

int e820_read(struct prism_mmap_entry *m, int max)
{
    uint32_t cont = 0;
    int n = 0;
    do {
        struct bios_regs r = { 0 };
        uint8_t *buf = (uint8_t *)(BIOS_SCRATCH + 0x40);
        memset(buf, 0, 24);
        buf[20] = 1;                                   /* ACPI 3.0 "enabled" default */
        r.intno = 0x15; r.eax = 0xE820; r.ebx = cont; r.ecx = 24; r.edx = 0x534D4150;
        r.es = 0; r.edi = BIOS_SCRATCH + 0x40;
        bios_call(&r);
        if ((r.eflags & FLAG_CF) || r.eax != 0x534D4150) break;
        cont = r.ebx;
        if (r.ecx >= 24 && !(buf[20] & 1)) continue;
        if (n >= max) break;
        uint32_t t = *(uint32_t *)(buf + 16);
        m[n].base = *(uint64_t *)buf;
        m[n].length = *(uint64_t *)(buf + 8);
        m[n].type = t == 1 ? PRISM_MEM_USABLE : t == 3 ? PRISM_MEM_ACPI_RECL :
                    t == 4 ? PRISM_MEM_ACPI_NVS : t == 5 ? PRISM_MEM_BAD : PRISM_MEM_RESERVED;
        m[n].reserved = 0;
        if (m[n].length) n++;
    } while (cont);
    return n;
}

int plat_memmap(struct prism_mmap_entry *buf, int max) { return e820_read(buf, max); }

static uint64_t kern_next = KERNEL_LOAD_BASE, bd_next = BOOTDATA_BASE;

#define MODULE_MIN_ADDR 0x04000000ULL       /* 64 MiB: above the loader and boot data */

/* Modules (the ISO's live rootfs image) can be hundreds of MiB, far more
 * than the 14 MiB between the kernel and the loader: place them top-down in
 * the highest E820-usable RAM below 4 GiB (the loader's identity map). */
static uint64_t mod_top = 1ULL << 32;

static int plat_alloc_module(uint64_t size, uint64_t align, uint64_t *phys)
{
    struct prism_mmap_entry m[64];
    int n = e820_read(m, 64);
    uint64_t below = mod_top;

    for (;;) {
        uint64_t best_end = 0, best_lo = 0;
        for (int i = 0; i < n; i++) {
            if (m[i].type != PRISM_MEM_USABLE || !m[i].length) continue;
            uint64_t lo = m[i].base < MODULE_MIN_ADDR ? MODULE_MIN_ADDR : m[i].base;
            uint64_t hi = m[i].base + m[i].length;
            if (hi > (1ULL << 32)) hi = 1ULL << 32;
            if (hi > below) hi = below;
            if (lo < hi && hi > best_end) { best_end = hi; best_lo = lo; }
        }
        if (!best_end) return -1;
        if (best_end >= size) {
            uint64_t start = (best_end - size) & ~(align - 1);
            if (start >= best_lo) {
                mod_top = start;
                *phys = start;
                return 0;
            }
        }
        if (best_lo <= MODULE_MIN_ADDR) return -1;
        below = best_lo - 1;
    }
}

int plat_alloc(int kind, uint64_t size, uint64_t align, uint64_t *phys)
{
    if (kind == PLAT_ALLOC_MODULE) return plat_alloc_module(size, align, phys);
    uint64_t *next = kind == PLAT_ALLOC_KERNEL ? &kern_next : &bd_next;
    uint64_t limit = kind == PLAT_ALLOC_KERNEL ? KERNEL_LOAD_LIMIT : BOOTDATA_BASE + BOOTDATA_SIZE;
    uint64_t a = (*next + align - 1) & ~(align - 1);
    if (a + size > limit) return -1;
    *next = a + size;
    *phys = a;
    return 0;
}

static void vbe_enter(void);

int plat_exit(struct prism_mmap_entry *buf, int max)
{
    int n = e820_read(buf, max);
    if (n <= 0) return -1;
    n = mmap_carve(buf, n, max, 0, 0x100000, PRISM_MEM_RESERVED);
    n = mmap_carve(buf, n, max, LOADER_ADDR, LOADER_STACK_TOP - LOADER_ADDR, PRISM_MEM_LOADER);
    ps2_mouse_quiet();                                 /* the mouse stops reporting at the handoff */
    vbe_enter();                                       /* last BIOS call: no way back from here */
    return n;
}

static int checksum_ok(const uint8_t *p, int len)
{
    uint8_t s = 0;
    for (int i = 0; i < len; i++) s += p[i];
    return s == 0;
}

static uint64_t scan_sig(uint64_t from, uint64_t to, const char *sig, int siglen, int (*ok)(const uint8_t *))
{
    for (uint64_t a = from; a + 16 <= to; a += 16)
        if (!memcmp((void *)a, sig, siglen) && ok((const uint8_t *)a)) return a;
    return 0;
}

static int rsdp_ok(const uint8_t *p)
{
    if (!checksum_ok(p, 20)) return 0;
    return p[15] < 2 || checksum_ok(p, *(const uint32_t *)(p + 20));
}
static int sm_ok(const uint8_t *p) { return checksum_ok(p, p[5]); }
static int sm3_ok(const uint8_t *p) { return checksum_ok(p, p[6]); }

/* ---- VESA / VBE: the BIOS side of the boot-time KMS -----------------------------
 *
 * The loader menu stays on the VGA text screen.  Which mode the kernel gets
 * is decided by boot/loader/kms.c (loader.conf: kms_resolution, kms_max,
 * kms_edid; the old vbe_mode still works); this file only knows how to ask
 * VBE for things:
 *
 *   connector  the monitor behind the VGA output, EDID by VBE/DDC (4F15h)
 *   modes      4F00h / 4F01h: 32 bpp direct-colour linear-framebuffer modes
 *   current    4F03h
 *   commit     4F02h, but only at the point of no return (plat_exit): the
 *              menu has to keep working in text mode until then.  If the BIOS
 *              refuses a mode the next candidate is tried, then VGA text.
 *
 * Candidates are restricted to the first one's framebuffer address, because
 * the loader's page tables (built before plat_exit) map that one only.
 */

#define VBE_INFO        (BIOS_SCRATCH + 0x100)      /* 512-byte controller block */
#define VBE_MODEINFO    (BIOS_SCRATCH + 0x400)      /* 256-byte mode block */
#define VBE_EDIDBUF     (BIOS_SCRATCH + 0x600)      /* 128-byte EDID block (ends at 0x7780) */
#define VBE_MAX_LIST    512                         /* modes read from the BIOS list */

static struct {
    struct prism_bootinfo *bi;                      /* set while a switch is pending */
    uint16_t id[KMS_MAX_TRIES];                     /* VBE mode numbers, best first */
    int      idx[KMS_MAX_TRIES];                    /* their index in the kms mode table */
    struct prism_framebuffer fb[KMS_MAX_TRIES];
    int      n, t;
} vbe_pending;

static uint32_t vbe_phys[KMS_MAX_MODES];            /* PhysBasePtr, by kms mode index */

static int vbe_callx(uint32_t ax, uint32_t bx, uint32_t cx, uint32_t dx, uint32_t di, struct bios_regs *out)
{
    struct bios_regs r = { 0 };
    r.intno = 0x10; r.eax = ax; r.ebx = bx; r.ecx = cx; r.edx = dx; r.es = 0; r.edi = di;
    bios_call(&r);
    if (out) *out = r;
    return (r.eax & 0xFFFF) == 0x004F;              /* AL = supported, AH = success */
}

static int vbe_call(uint32_t ax, uint32_t bx, uint32_t cx, uint32_t di)
{
    return vbe_callx(ax, bx, cx, 0, di, NULL);
}

/* Describe the mode block at VBE_MODEINFO.  Returns 0 when it is not a mode we can hand over. */
static int vbe_describe(struct prism_display_mode *m, uint32_t *phys, uint16_t vbe_version)
{
    const uint8_t *mi = (const uint8_t *)VBE_MODEINFO;
    uint16_t attr = *(const uint16_t *)mi;
    uint16_t pitch = *(const uint16_t *)(mi + 16);

    if ((attr & 0x91) != 0x91) return 0;             /* supported + graphics + linear fb */
    if (mi[25] != 32 || mi[27] != 6) return 0;       /* 32 bpp direct colour only */
    if (vbe_version >= 0x0300 && *(const uint16_t *)(mi + 50))
        pitch = *(const uint16_t *)(mi + 50);        /* LinBytesPerScanLine */
    memset(m, 0, sizeof *m);
    m->width = *(const uint16_t *)(mi + 18);
    m->height = *(const uint16_t *)(mi + 20);
    m->bpp = 32;
    m->pitch = pitch;
    m->red_bits = mi[31];   m->red_shift = mi[32];
    m->green_bits = mi[33]; m->green_shift = mi[34];
    m->blue_bits = mi[35];  m->blue_shift = mi[36];
    *phys = *(const uint32_t *)(mi + 40);            /* PhysBasePtr */
    return *phys != 0 && m->pitch >= m->width * 4;
}

static void fb_of(struct prism_framebuffer *fb, const struct prism_display_mode *m, uint32_t phys)
{
    memset(fb, 0, sizeof *fb);
    fb->addr = phys;
    fb->width = m->width;
    fb->height = m->height;
    fb->pitch = m->pitch;
    fb->bpp = 32;
    fb->red_shift = m->red_shift;     fb->red_bits = m->red_bits;
    fb->green_shift = m->green_shift; fb->green_bits = m->green_bits;
    fb->blue_shift = m->blue_shift;   fb->blue_bits = m->blue_bits;
}

/* VBE/DDC: the monitor's EDID, up to KMS_EDID_MAX bytes.  0 when the BIOS has none. */
static size_t vbe_read_edid(uint8_t *dst)
{
    static const uint8_t hdr[8] = { 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0 };
    uint8_t *buf = (uint8_t *)VBE_EDIDBUF;
    size_t got = 0;

    if (!vbe_callx(0x4F15, 0, 0, 0, 0, NULL)) return 0;          /* BL=0: DDC supported? */
    for (unsigned blk = 0; blk < KMS_EDID_MAX / 128; blk++) {
        memset(buf, 0, 128);
        if (!vbe_callx(0x4F15, 1, 0, blk, VBE_EDIDBUF, NULL)) break;   /* BL=1: read block DX */
        if (blk == 0 && memcmp(buf, hdr, 8)) return 0;
        memcpy(dst + got, buf, 128);
        got += 128;
        if (blk == 0 && dst[126] == 0) break;                    /* no extension block */
        if (blk >= dst[126]) break;
    }
    return got;
}

int plat_kms_auto_keeps_current(void) { return 0; }

int plat_kms_probe(struct kms_probe *pr)
{
    uint8_t *info = (uint8_t *)VBE_INFO;
    memset(info, 0, 512);
    memcpy(info, "VBE2", 4);                         /* ask for the VBE 2.0+ block */
    if (!vbe_call(0x4F00, 0, 0, VBE_INFO) || memcmp(info, "VESA", 4)) return -1;
    uint16_t version = *(uint16_t *)(info + 4);
    if (version < 0x0200) return -1;                 /* no linear framebuffer before 2.0 */

    uint32_t mp = *(uint32_t *)(info + 14);          /* far pointer to the mode list */
    uint32_t list_at = (mp >> 16) * 16 + (mp & 0xFFFF);
    if (!list_at || list_at >= 0x100000) return -1;
    const uint16_t *list = (const uint16_t *)(uintptr_t)list_at;

    pr->driver = PRISM_DISP_DRIVER_VBE;
    pr->n = 0;
    pr->current = -1;
    uint8_t *mi = (uint8_t *)VBE_MODEINFO;
    for (int i = 0; i < VBE_MAX_LIST && list[i] != 0xFFFF && pr->n < KMS_MAX_MODES; i++) {
        uint16_t mode = list[i];
        memset(mi, 0, 256);
        if (!vbe_call(0x4F01, 0, mode, VBE_MODEINFO)) continue;
        struct prism_display_mode *m = &pr->modes[pr->n];
        if (!vbe_describe(m, &vbe_phys[pr->n], version)) continue;
        m->id = mode;
        pr->n++;
    }
    if (pr->n <= 0) return -1;

    struct bios_regs r;
    if (vbe_callx(0x4F03, 0, 0, 0, 0, &r)) {         /* current mode, BX bits 0-13 */
        uint32_t cur = r.ebx & 0x3FFF;
        for (int i = 0; i < pr->n; i++)
            if (pr->modes[i].id == cur) { pr->current = i; break; }
    }
    pr->edid_len = vbe_read_edid(pr->edid);
    return 0;
}

int plat_kms_apply(struct prism_bootinfo *bi, const struct kms_probe *pr, const int *order, int n,
                   unsigned quirks, struct prism_framebuffer *fb)
{
    (void)quirks;                                    /* a VBE mode set always clears the screen */
    memset(&vbe_pending, 0, sizeof vbe_pending);
    for (int t = 0; t < n && vbe_pending.n < KMS_MAX_TRIES; t++) {
        int idx = order[t];
        if (vbe_pending.n && vbe_phys[idx] != vbe_pending.fb[0].addr) continue;   /* see above */
        int k = vbe_pending.n++;
        vbe_pending.id[k] = (uint16_t)pr->modes[idx].id;
        vbe_pending.idx[k] = idx;
        fb_of(&vbe_pending.fb[k], &pr->modes[idx], vbe_phys[idx]);
    }
    if (!vbe_pending.n) return -1;
    vbe_pending.bi = bi;
    *fb = vbe_pending.fb[0];
    return vbe_pending.idx[0];
}

void plat_kms_nofb(struct prism_bootinfo *bi)
{
    memset(&bi->fb, 0, sizeof bi->fb);
    bi->flags = (bi->flags & ~PRISM_FLAG_FB) | PRISM_FLAG_VGATEXT;
}

void plat_kms_restore(void) { memset(&vbe_pending, 0, sizeof vbe_pending); }

/* The graphical loader screen: the same VBE calls as vbe_enter(), made now.
 * Nothing is left pending, and the framebuffer stays the loader's own: the
 * kernel's mode is chosen and set again at boot time. */
int plat_gfx_enter(const struct kms_probe *pr, const int *order, int n, struct prism_framebuffer *fb)
{
    for (int t = 0; t < n; t++) {
        int idx = order[t];
        /* bit 14: linear fb, bit 15 clear: wipe it */
        if (!vbe_call(0x4F02, (uint32_t)pr->modes[idx].id | 0x4000, 0, 0)) continue;
        fb_of(fb, &pr->modes[idx], vbe_phys[idx]);
        struct bios_regs r;
        /* the pitch can change once the mode is really set: ask again */
        if (vbe_callx(0x4F06, 1, 0, 0, 0, &r) && (r.ebx & 0xFFFF) >= fb->width * 4)
            fb->pitch = r.ebx & 0xFFFF;
        return idx;
    }
    return -1;
}

/* Back to 80x25 text, with the console's state reset: the screen was drawn on
 * behind its back. */
void plat_gfx_leave(void)
{
    struct bios_regs r = { 0 };
    r.intno = 0x10; r.eax = 0x0003;
    bios_call(&r);
    console_init(&vga_term);
}

/* Called at the point of no return: switch the display to the first mode the BIOS accepts. */
static void vbe_enter(void)
{
    struct prism_bootinfo *bi = vbe_pending.bi;
    if (!bi) return;
    vbe_pending.bi = NULL;
    for (; vbe_pending.t < vbe_pending.n; vbe_pending.t++) {
        int t = vbe_pending.t;
        /* bit 14: linear fb, bit 15 clear: wipe it */
        if (!vbe_call(0x4F02, vbe_pending.id[t] | 0x4000, 0, 0)) continue;
        struct prism_framebuffer fb = vbe_pending.fb[t];
        struct bios_regs r;
        /* The pitch can change once the mode is really set: ask again. */
        if (vbe_callx(0x4F06, 1, 0, 0, 0, &r) && (r.ebx & 0xFFFF) >= fb.width * 4)
            fb.pitch = r.ebx & 0xFFFF;
        kms_note_mode(bi, vbe_pending.idx[t], &fb);   /* t > 0: reported as a fallback */
        return;
    }
    /* The BIOS refused everything: back to text mode and tell the kernel. */
    struct bios_regs r = { 0 };
    r.intno = 0x10; r.eax = 0x0003;
    bios_call(&r);
    kms_note_none(bi);
}

void plat_fill_bootinfo(struct prism_bootinfo *bi)
{
    bi->firmware = PRISM_FW_BIOS;
    uint64_t ebda = (uint64_t)*(volatile uint16_t *)0x40E << 4;
    uint64_t rsdp = 0;
    if (ebda >= 0x80000 && ebda < 0xA0000) rsdp = scan_sig(ebda, ebda + 1024, "RSD PTR ", 8, rsdp_ok);
    if (!rsdp) rsdp = scan_sig(0xE0000, 0x100000, "RSD PTR ", 8, rsdp_ok);
    bi->rsdp_phys = rsdp;
    uint64_t sm = scan_sig(0xF0000, 0x100000, "_SM3_", 5, sm3_ok);
    if (!sm) sm = scan_sig(0xF0000, 0x100000, "_SM_", 4, sm_ok);
    bi->smbios_phys = sm;
}

/* ---- exceptions ----------------------------------------------------------- */

struct exc_frame {
    uint64_t r15, r14, r13, r12, r11, r10, r9, r8, rdi, rsi, rbp, rbx, rdx, rcx, rax;
    uint64_t vec, err, rip, cs, rflags, rsp, ss;
};

void exception_handler(struct exc_frame *f)
{
    uint64_t cr2;
    __asm__ volatile("movq %%cr2, %0" : "=r"(cr2));
    console_puts("\x1b[0m\x1b[41;37m");
    printf("\nEXCEPTION %d err=%llx rip=%llx cs=%llx rflags=%llx rsp=%llx cr2=%llx\n",
           (int)f->vec, (unsigned long long)f->err, (unsigned long long)f->rip,
           (unsigned long long)f->cs, (unsigned long long)f->rflags,
           (unsigned long long)f->rsp, (unsigned long long)cr2);
    printf("rax=%llx rbx=%llx rcx=%llx rdx=%llx rsi=%llx rdi=%llx\n",
           (unsigned long long)f->rax, (unsigned long long)f->rbx, (unsigned long long)f->rcx,
           (unsigned long long)f->rdx, (unsigned long long)f->rsi, (unsigned long long)f->rdi);
    for (;;) __asm__ volatile("cli; hlt");
}

extern const uint64_t exc_stub_table[32];
static struct { uint64_t lo, hi; } idt[32] __attribute__((aligned(16)));

static void idt_init(void)
{
    for (int i = 0; i < 32; i++) {
        uint64_t a = exc_stub_table[i];
        idt[i].lo = (a & 0xFFFF) | ((uint64_t)SEL_CODE64 << 16) | (0x8EULL << 40) | ((a & 0xFFFF0000ULL) << 32);
        idt[i].hi = a >> 32;
    }
    struct { uint16_t limit; uint64_t base; } __attribute__((packed)) d = { sizeof idt - 1, (uint64_t)idt };
    __asm__ volatile("lidt %0" : : "m"(d));
}

/* ---- entry ----------------------------------------------------------------- */

static int usable(const struct prism_mmap_entry *m, int n, uint64_t b, uint64_t l)
{
    for (int i = 0; i < n; i++)
        if (m[i].type == PRISM_MEM_USABLE && m[i].base <= b && m[i].base + m[i].length >= b + l) return 1;
    return 0;
}

const char *plat_name(void) { return "bios"; }

void bios_main(struct boot1_info *info)
{
    bios_drive = info->drive;
    thunk = (void (*)(void))info->thunk;
    serial_init();
    idt_init();

    /* the mouse, when there is one: polled off the i8042 aux port, with
     * the keyboard left entirely the BIOS's (INT 16h) */
    ps2_mouse_init();

    struct bios_regs r = { 0 };
    r.intno = 0x10; r.eax = 0x0003;                   /* 80x25 text mode */
    bios_call(&r);
    console_init(&vga_term);

    heap_init((void *)LOADER_HEAP_BASE, LOADER_HEAP_SIZE);

    struct prism_mmap_entry m[64];
    int n = e820_read(m, 64);
    if (!usable(m, n, 0x100000, LOADER_STACK_TOP - 0x100000))
        console_panic("not enough memory: PrismOS needs at least 40 MiB of RAM");

    if (fs_init() < 0)
        console_panic("cannot mount the boot volume (FAT32 or ext4)");

    loader_main();
    for (;;) __asm__ volatile("hlt");
}