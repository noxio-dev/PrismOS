/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "efi.h"
#include "../loader/platform.h"
#include "../loader/fs.h"
#include "../loader/input.h"
#include "../loader/ps2.h"

void loader_main(void);

/* referenced by the Windows ABI code generator when floating point is used */
int _fltused;

EFI_HANDLE efi_image;
EFI_SYSTEM_TABLE *efi_st;
EFI_BOOT_SERVICES *efi_bs;

static int guid_eq(const EFI_GUID *a, const EFI_GUID *b) { return !memcmp(a, b, sizeof *a); }

/* ---- text console ----------------------------------------------------------- */

#define MAXCOLS 256
#define MAXROWS 128

static struct {
    int cols, rows;
    uint16_t cell[MAXROWS][MAXCOLS];       /* (attr << 8) | char */
    int cur_x, cur_y, cur_attr;            /* what the firmware cursor/attribute are */
    CHAR16 run[MAXCOLS + 1];
    int run_len, run_x, run_y, run_attr;
} con;

static void con_set_attr(int attr)
{
    if (con.cur_attr != attr) {
        efi_st->con_out->set_attribute(efi_st->con_out, attr);
        con.cur_attr = attr;
    }
}

static void con_flush(void)
{
    if (!con.run_len) return;
    con_set_attr(con.run_attr);
    if (con.cur_x != con.run_x || con.cur_y != con.run_y)
        efi_st->con_out->set_cursor_position(efi_st->con_out, con.run_x, con.run_y);
    con.run[con.run_len] = 0;
    efi_st->con_out->output_string(efi_st->con_out, con.run);
    con.cur_x = con.run_x + con.run_len;
    con.cur_y = con.run_y;
    con.run_len = 0;
}

static void con_emit(int x, int y, char c, int attr)
{
    /* never write the bottom-right cell: it would scroll the firmware screen */
    if (x == con.cols - 1 && y == con.rows - 1) return;
    if (con.run_len && (y != con.run_y || x != con.run_x + con.run_len || attr != con.run_attr))
        con_flush();
    if (!con.run_len) { con.run_x = x; con.run_y = y; con.run_attr = attr; }
    con.run[con.run_len++] = (CHAR16)(unsigned char)c;
    if (x == con.cols - 2 && y == con.rows - 1) con_flush();
    if (x == con.cols - 1) con_flush();      /* do not rely on firmware line wrap */
}

static void efi_put(int x, int y, char c, int fg, int bg)
{
    int attr = (fg & 15) | ((bg & 7) << 4);
    con.cell[y][x] = (uint16_t)((attr << 8) | (unsigned char)c);
    con_emit(x, y, c, attr);
}

static void redraw_all(void)
{
    for (int y = 0; y < con.rows; y++)
        for (int x = 0; x < con.cols; x++) {
            uint16_t v = con.cell[y][x];
            con_emit(x, y, (char)(v & 0xFF), v >> 8);
        }
    con_flush();
}

static void efi_clear(int fg, int bg)
{
    int attr = (fg & 15) | ((bg & 7) << 4);
    con_flush();
    con_set_attr(attr);
    efi_st->con_out->clear_screen(efi_st->con_out);
    con.cur_x = con.cur_y = 0;
    for (int y = 0; y < con.rows; y++)
        for (int x = 0; x < con.cols; x++) con.cell[y][x] = (uint16_t)((attr << 8) | ' ');
}

static void efi_scroll(int fg, int bg)
{
    int attr = (fg & 15) | ((bg & 7) << 4);
    for (int y = 0; y + 1 < con.rows; y++) memcpy(con.cell[y], con.cell[y + 1], sizeof con.cell[y]);
    for (int x = 0; x < con.cols; x++) con.cell[con.rows - 1][x] = (uint16_t)((attr << 8) | ' ');
    redraw_all();
}

static void efi_cursor(int x, int y, int visible)
{
    con_flush();
    if (x == con.cols - 1 && y == con.rows - 1) x--;
    efi_st->con_out->set_cursor_position(efi_st->con_out, x, y);
    con.cur_x = x; con.cur_y = y;
    efi_st->con_out->enable_cursor(efi_st->con_out, visible);
}

static struct term_backend efi_term = { 80, 25, efi_put, efi_clear, efi_scroll, efi_cursor, NULL, con_flush };

/* ---- keyboard ------------------------------------------------------------------ */

/* the plain protocol only.  The extended one (EFI_SIMPLE_TEXT_INPUT_EX,
 * which carries the modifier keys) does fault on OVMF's console splitter
 * after a few reads -- the modifiers stay unavailable here, and the BIOS
 * side reports them out of its data area instead. */
int plat_key_mods(void) { return 0; }

static int key_of(const EFI_INPUT_KEY *k)
{
    if (k->unicode_char) {
        if (k->unicode_char == 127) return 8;
        if (k->unicode_char == '\n') return 13;
        return k->unicode_char < 256 ? k->unicode_char : 0;
    }
    switch (k->scan_code) {
    case SCAN_UP: return KEY_UP;       case SCAN_DOWN: return KEY_DOWN;
    case SCAN_LEFT: return KEY_LEFT;   case SCAN_RIGHT: return KEY_RIGHT;
    case SCAN_HOME: return KEY_HOME;   case SCAN_END: return KEY_END;
    case SCAN_PGUP: return KEY_PGUP;   case SCAN_PGDN: return KEY_PGDN;
    case SCAN_DELETE: return KEY_DEL;  case SCAN_INSERT: return KEY_INS;
    case SCAN_ESC: return 27;
    case SCAN_F11: return KEY_F1 + 10; case SCAN_F12: return KEY_F1 + 11;
    }
    if (k->scan_code >= SCAN_F1 && k->scan_code < SCAN_F1 + 10) return KEY_F1 + (k->scan_code - SCAN_F1);
    return 0;
}

int plat_key_poll(void)
{
    EFI_INPUT_KEY k;
    if (efi_st->con_in->read_key_stroke(efi_st->con_in, &k) != EFI_SUCCESS) return 0;
    return key_of(&k);
}

/* ---- pointer ------------------------------------------------------------------- */

/* The firmware's pointer devices, ALL of them: relative ones (PS/2 or USB
 * mouse, EFI_SIMPLE_POINTER_PROTOCOL) and absolute ones (a tablet: QEMU's
 * usb-tablet, most VMs, touch screens -- EFI_ABSOLUTE_POINTER_PROTOCOL).
 * The console's own interface (the splitter) is only the mice that are part
 * of the console input: with a USB mouse the firmware never made one of
 * (OVMF), it reports nothing for ever while the mouse's own handle works.
 * So each device is polled, and their movements add up. */
#define MAXPTR 8
static EFI_SIMPLE_POINTER_PROTOCOL *rel[MAXPTR];
static int nrel;
static EFI_ABSOLUTE_POINTER_PROTOCOL *absp[MAXPTR];
static int nabs;
static int abs_have[MAXPTR];
static uint64_t abs_lx[MAXPTR], abs_ly[MAXPTR];
static int pointer_buttons;     /* what the loader was last told */
static int rel_btn, abs_btn, ps2_btn;   /* each kind's buttons, kept while it is idle */
static int ps2_on;              /* the i8042's aux port, driven directly (see find_pointers_connecting) */

extern uint32_t gop_current_width(void);

int plat_mouse_present(void) { return nrel || nabs || ps2_on; }

/* A tablet reports where, not how far: the loader's input layer wants
 * movement, so the difference with the last position is handed over, scaled
 * so the whole surface is the screen's width (1024 when there is no GOP). */
static void abs_poll_one(int i, int *dx, int *dy)
{
    EFI_ABSOLUTE_POINTER_STATE st;
    EFI_ABSOLUTE_POINTER_MODE *m = absp[i]->Mode;
    uint64_t rx, w;

    if (absp[i]->get_state(absp[i], &st) != EFI_SUCCESS) return;   /* NOT_READY */
    rx = m && m->AbsoluteMaxX > m->AbsoluteMinX ? m->AbsoluteMaxX - m->AbsoluteMinX : 0;
    if (!rx) return;
    w = gop_current_width();
    if (!w) w = 1024;
    abs_btn = ((st.ActiveButtons & 1) ? INPUT_BTN_L : 0) | ((st.ActiveButtons & 2) ? INPUT_BTN_R : 0);
    if (abs_have[i]) {
        /* the same scale on both axes keeps the pointer's movement square */
        *dx += (int)(((int64_t)st.CurrentX - (int64_t)abs_lx[i]) * (int64_t)w / (int64_t)rx);
        *dy += (int)(((int64_t)st.CurrentY - (int64_t)abs_ly[i]) * (int64_t)w / (int64_t)rx);
    }
    abs_have[i] = 1;
    abs_lx[i] = st.CurrentX;
    abs_ly[i] = st.CurrentY;
}

int plat_mouse_poll(int *dx, int *dy, int *wheel, int *buttons)
{
    int mx = 0, my = 0, mz = 0, b;

    for (int i = 0; i < nrel; i++) {
        EFI_SIMPLE_POINTER_STATE st;
        while (rel[i]->get_state(rel[i], &st) == EFI_SUCCESS) {      /* NOT_READY: nothing new */
            mx += (int)st.RelativeMovementX;
            my -= (int)st.RelativeMovementY;       /* UEFI counts up as positive */
            mz += (int)st.RelativeMovementZ;
            rel_btn = (st.LeftButton ? INPUT_BTN_L : 0) | (st.RightButton ? INPUT_BTN_R : 0);
        }
    }
    for (int i = 0; i < nabs; i++) abs_poll_one(i, &mx, &my);
    if (ps2_on) {
        int pdx, pdy, pw, pb;
        while (ps2_mouse_poll(&pdx, &pdy, &pw, &pb)) {
            mx += pdx; my += pdy; mz += pw;
            ps2_btn = pb;
        }
    }

    /* a device reports its buttons when it has something to say: they hold
     * until it says otherwise */
    b = rel_btn | abs_btn | ps2_btn;
    if (!mx && !my && !mz && b == pointer_buttons) return 0;
    pointer_buttons = b;
    *dx = mx; *dy = my; *wheel = mz; *buttons = b;
    return 1;
}

/* What the firmware gave: one line for the console, to tell a missing
 * pointer from one that reports nothing. */
const char *plat_mouse_kind(void)
{
    if (ps2_on) return "PS/2, driven directly (the firmware has no mouse driver)";
    if (nrel && nabs) return "relative and absolute";
    if (nrel > 1) return "relative (several simple pointers)";
    if (nrel) return "relative (simple pointer)";
    if (nabs) return "absolute (tablet)";
    return "none";
}

/* Every handle with this pointer protocol: the console's first, then the
 * devices'.  Always through a real handle, never a bare LocateProtocol: that
 * can hand back the interface of a driver that never started, and calling it
 * faults. */
static int devices_found;      /* pointer handles that are not the console's own */

static int collect_ptrs(const EFI_GUID *g, void **out, int max)
{
    EFI_HANDLE *hs = NULL;
    UINTN cnt = 0;
    int n = 0;
    void *p = NULL;

    if (efi_bs->handle_protocol(efi_st->console_in_handle, (EFI_GUID *)g, &p) == EFI_SUCCESS && p)
        out[n++] = p;
    if (efi_bs->locate_handle_buffer(ByProtocol, (EFI_GUID *)g, NULL, &cnt, &hs) == EFI_SUCCESS && hs) {
        for (UINTN i = 0; i < cnt && n < max; i++) {
            p = NULL;
            if (hs[i] == efi_st->console_in_handle) continue;
            if (efi_bs->handle_protocol(hs[i], (EFI_GUID *)g, &p) != EFI_SUCCESS || !p) continue;
            int dup = 0;
            for (int k = 0; k < n; k++) dup |= out[k] == p;
            if (!dup) { out[n++] = p; devices_found++; }
        }
        efi_bs->free_pool(hs);
    }
    return n;
}

static void find_pointers(void)
{
    static const EFI_GUID rel_guid = GUID_SIMPLE_POINTER;
    static const EFI_GUID abs_guid = GUID_ABSOLUTE_POINTER;

    devices_found = 0;
    nrel = collect_ptrs(&rel_guid, (void **)rel, MAXPTR);
    nabs = collect_ptrs(&abs_guid, (void **)absp, MAXPTR);
}

/* The firmware starts the drivers of the devices it needs to boot, not the
 * USB mouse's.  The console's own handle has BOTH a relative and an absolute
 * pointer (the splitter's), so counting pointers says nothing: what matters
 * is whether a real device has one.  When none has, connect every
 * controller -- what the firmware's own shell does on `connect -r` -- and
 * look again. */
static void find_pointers_connecting(void)
{
    EFI_HANDLE *h = NULL;
    UINTN n = 0;

    find_pointers();
    if (devices_found > 0) return;
    if (efi_bs->locate_handle_buffer(ByAllHandles, NULL, NULL, &n, &h) != EFI_SUCCESS || !h) return;
    for (UINTN i = 0; i < n; i++) efi_bs->connect_controller(h[i], NULL, NULL, 1);
    efi_bs->free_pool(h);
    find_pointers();
}

/* Pointers: the firmware's, or -- when no device has one -- the PS/2 mouse
 * itself, the way the BIOS loader does it.  OVMF (QEMU's firmware) has no
 * mouse driver at all, PS/2 or USB: its console interface is the splitter,
 * with nothing behind it, so the loader would never see the mouse.  Real
 * firmwares with a USB mouse driver have a device pointer and never get
 * here; laptops with a PS/2 touchpad and no such driver do.  The aux port is
 * the loader's only: ps2.c never reads keyboard bytes. */
static void find_pointers_or_ps2(void)
{
    find_pointers_connecting();
    if (devices_found == 0 && ps2_mouse_init() == 0) ps2_on = 1;
}

/* ---- time ------------------------------------------------------------------------ */

static uint64_t tsc0, tsc_per_ms = 1;

static inline uint64_t rdtsc(void)
{
    uint32_t lo, hi;
    __asm__ volatile("rdtsc" : "=a"(lo), "=d"(hi));
    return ((uint64_t)hi << 32) | lo;
}

static void time_init(void)
{
    uint64_t a = rdtsc();
    efi_bs->stall(20000);
    uint64_t b = rdtsc();
    tsc_per_ms = (b - a) / 20;
    if (!tsc_per_ms) tsc_per_ms = 1;
    tsc0 = b;
}

uint64_t plat_ms(void) { return (rdtsc() - tsc0) / tsc_per_ms; }

void plat_sleep(unsigned ms)
{
    while (ms) {
        unsigned n = ms > 1000 ? 1000 : ms;
        efi_bs->stall(n * 1000);
        ms -= n;
    }
}

void plat_idle(void) { efi_bs->stall(2000); }

void plat_reboot(void)
{
    efi_st->runtime_services->reset_system(0, 0, 0, NULL);
    for (;;) __asm__ volatile("hlt");
}

void plat_shutdown(void)
{
    efi_st->runtime_services->reset_system(2, 0, 0, NULL);

    for (;;) {
        __asm__ volatile("cli; hlt");
    }
}

const char *plat_name(void) { return "uefi"; }

/* ---- memory ------------------------------------------------------------------------ */

static uint32_t convert_type(uint32_t t)
{
    switch (t) {
    case EfiLoaderCode: case EfiLoaderData: return PRISM_MEM_LOADER;
    case EfiBootServicesCode: case EfiBootServicesData:
    case EfiConventionalMemory: return PRISM_MEM_USABLE;
    case EfiUnusableMemory: return PRISM_MEM_BAD;
    case EfiACPIReclaimMemory: return PRISM_MEM_ACPI_RECL;
    case EfiACPIMemoryNVS: return PRISM_MEM_ACPI_NVS;
    default: return PRISM_MEM_RESERVED;
    }
}

/* convert the descriptors into entries, merging neighbours; returns the count */
static int convert_map(EFI_MEMORY_DESCRIPTOR *d, UINTN bytes, UINTN dsize, struct prism_mmap_entry *out, int max)
{
    int n = 0;
    for (UINTN off = 0; off + dsize <= bytes; off += dsize) {
        EFI_MEMORY_DESCRIPTOR *e = (EFI_MEMORY_DESCRIPTOR *)((char *)d + off);
        uint32_t t = convert_type(e->type);
        uint64_t len = e->number_of_pages * 4096;
        if (!len) continue;
        if (n && out[n - 1].type == t && out[n - 1].base + out[n - 1].length == e->physical_start) {
            out[n - 1].length += len;
            continue;
        }
        if (n >= max) break;
        out[n].base = e->physical_start; out[n].length = len; out[n].type = t; out[n].reserved = 0;
        n++;
    }
    return n;
}

int plat_memmap(struct prism_mmap_entry *buf, int max)
{
    UINTN size = 0, key, dsize;
    uint32_t dver;
    EFI_MEMORY_DESCRIPTOR *d = NULL;
    efi_bs->get_memory_map(&size, NULL, &key, &dsize, &dver);
    size += 16 * dsize;
    if (efi_bs->allocate_pool(EfiLoaderData, size, (void **)&d) != EFI_SUCCESS) return 0;
    int n = 0;
    if (efi_bs->get_memory_map(&size, d, &key, &dsize, &dver) == EFI_SUCCESS)
        n = convert_map(d, size, dsize, buf, max);
    efi_bs->free_pool(d);
    return n;
}

int plat_alloc(int kind, uint64_t size, uint64_t align, uint64_t *phys)
{
    /* everything the kernel needs before it sets up its own tables must sit
     * below 4 GiB, where the loader's page tables identity map it */
    uint64_t pages = (size + align + 4095) / 4096, addr = 0xFFFFFFFFULL;
    (void)kind;
    if (efi_bs->allocate_pages(AllocateMaxAddress, EfiLoaderData, pages, &addr) != EFI_SUCCESS) return -1;
    *phys = (addr + align - 1) & ~(align - 1);
    return 0;
}

int plat_exit(struct prism_mmap_entry *buf, int max)
{
    UINTN size = 0, key, dsize;
    uint32_t dver;
    EFI_MEMORY_DESCRIPTOR *d = NULL;

    if (ps2_on) ps2_mouse_quiet();               /* the kernel brings its own mouse */
    efi_bs->get_memory_map(&size, NULL, &key, &dsize, &dver);
    size += 32 * dsize;
    if (efi_bs->allocate_pool(EfiLoaderData, size, (void **)&d) != EFI_SUCCESS) return -1;
    for (int tries = 0; tries < 8; tries++) {
        UINTN sz = size;
        if (efi_bs->get_memory_map(&sz, d, &key, &dsize, &dver) != EFI_SUCCESS) return -1;
        int n = convert_map(d, sz, dsize, buf, max);
        /* no allocation, no printing between the map and this call */
        if (efi_bs->exit_boot_services(efi_image, key) == EFI_SUCCESS) return n;
    }
    return -1;
}

/* ---- firmware tables ---------------------------------------------------------------------- */

void plat_fill_bootinfo(struct prism_bootinfo *bi)
{
    static const EFI_GUID acpi20 = GUID_ACPI20, acpi10 = GUID_ACPI10;
    static const EFI_GUID smbios = GUID_SMBIOS, smbios3 = GUID_SMBIOS3;

    bi->firmware = PRISM_FW_UEFI;
    bi->efi_system_table = (uint64_t)(uintptr_t)efi_st;

    for (UINTN i = 0; i < efi_st->number_of_table_entries; i++) {
        EFI_CONFIGURATION_TABLE *t = &efi_st->configuration_table[i];
        if (guid_eq(&t->guid, &acpi20)) bi->rsdp_phys = (uint64_t)(uintptr_t)t->table;
        else if (guid_eq(&t->guid, &acpi10) && !bi->rsdp_phys) bi->rsdp_phys = (uint64_t)(uintptr_t)t->table;
        else if (guid_eq(&t->guid, &smbios3)) bi->smbios_phys = (uint64_t)(uintptr_t)t->table;
        else if (guid_eq(&t->guid, &smbios) && !bi->smbios_phys) bi->smbios_phys = (uint64_t)(uintptr_t)t->table;
    }

    /* the framebuffer is not filled here any more: kms_setup() (boot/loader/kms.c,
     * efi/gop.c) picks the GOP mode and describes it right after this call */
}

/* ---- entry --------------------------------------------------------------------------------- */

EFI_STATUS efi_main(EFI_HANDLE image, EFI_SYSTEM_TABLE *st)
{
    EFI_PHYSICAL_ADDRESS heap = 0;
    const UINTN heap_pages = 16 * 256;           /* 16 MiB */

    efi_image = image;
    efi_st = st;
    efi_bs = st->boot_services;
    efi_bs->set_watchdog_timer(0, 0, 0, NULL);

    /* console: keep the current mode unless it is smaller than 80x25 */
    UINTN cols = 80, rows = 25;
    st->con_out->query_mode(st->con_out, st->con_out->mode->mode, &cols, &rows);
    if (cols < 80 || rows < 25) {
        st->con_out->set_mode(st->con_out, 0);
        st->con_out->query_mode(st->con_out, 0, &cols, &rows);
    }
    efi_term.cols = cols > MAXCOLS ? MAXCOLS : (int)cols;
    efi_term.rows = rows > MAXROWS ? MAXROWS : (int)rows;
    con.cur_attr = -1;
    console_init(&efi_term);

    /* the pointers: the console's and every device's, see find_pointers() */
    find_pointers_or_ps2();

    if (efi_bs->allocate_pages(AllocateAnyPages, EfiLoaderData, heap_pages, &heap) != EFI_SUCCESS)
        console_panic("cannot allocate the loader heap");
    heap_init((void *)(uintptr_t)heap, heap_pages * 4096);

    time_init();
    if (fs_init() < 0)
        console_panic("cannot open the boot volume");

    loader_main();
    plat_reboot();
}
