/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
#ifndef LOADER_PLATFORM_H
#define LOADER_PLATFORM_H

#include <stddef.h>
#include <stdint.h>
#include <prism/boot.h>

/* ---- console ------------------------------------------------------ */

struct term_backend {
    int cols, rows;
    void (*put)(int x, int y, char c, int fg, int bg);   /* VGA palette 0-15 */
    void (*clear)(int fg, int bg);
    void (*scroll)(int fg, int bg);                      /* scroll up 1 line */
    void (*cursor)(int x, int y, int visible);
    void (*raw)(char c);          /* optional: mirror the raw stream */
    void (*flush)(void);          /* optional: called after each console_write */
};

void console_init(struct term_backend *b);
void console_write(const char *s, size_t n);
void console_puts(const char *s);
void console_panic(const char *msg) __attribute__((noreturn));
void console_size(int *rows, int *cols);

/* key codes: ASCII for printable, 8 backspace, 9 tab, 13 enter, 27 esc */
#define KEY_UP     0x101
#define KEY_DOWN   0x102
#define KEY_LEFT   0x103
#define KEY_RIGHT  0x104
#define KEY_HOME   0x105
#define KEY_END    0x106
#define KEY_PGUP   0x107
#define KEY_PGDN   0x108
#define KEY_DEL    0x109
#define KEY_INS    0x10A
#define KEY_F1     0x110            /* F1..F12 = 0x110..0x11B */

/* serial console (serial.c): 115200 8N1 on COM1, mirrors the screen */
void serial_init(void);
void serial_raw(char c);
int  serial_key(void);              /* key code or 0 */

/* returns a key code, or -1 on timeout (timeout_ms < 0 waits forever) */
int  console_getkey(int timeout_ms);
const char *key_name(int key, char *buf);

/* keyboard modifiers as of the last poll: INPUT_MOD_* from input.h
 * (shift / ctrl / alt).  Best effort: the BIOS reports them live out of
 * its data area, UEFI as of the last key it delivered. */
int  plat_key_mods(void);

/* the pointer (mouse), one packet per call:
 *   1 when a full packet was consumed, 0 when nothing is pending.
 * dx / dy are pointer units (mickeys) with Y positive DOWN, wheel is
 * +1/-1 steps (positive up), buttons is the PS/2 order: bit0 left,
 * bit1 right, bit2 middle.  0 forever when there is no pointer. */
int  plat_mouse_present(void);
const char *plat_mouse_kind(void);           /* "relative", "absolute" or "none", for diagnostics */
int  plat_mouse_poll(int *dx, int *dy, int *wheel, int *buttons);

/* ---- unified input (input.c) -------------------------------------------- */

/* see input.h: keys and pointer as one event stream, the pointer held
 * as a position in console cells */
struct input_event;
void input_init(void);
int  input_getevent(struct input_event *ev, int timeout_ms);
int  input_getkey(int timeout_ms);
void input_pump(void);
int  input_pointer_present(void);
void input_pointer_pos(int *x, int *y);
int  input_pointer_buttons(void);
void input_pointer_space(int w, int h);      /* pixels (w, h > 0) or console cells (0, 0) */
int  input_key_mods(void);

/* ---- graphical loader screen (gfx_screen.c) ------------------------------ */

/*
 * Switch the display to a graphics mode (the boot KMS picks it, see kms.h),
 * show the boot picker on it (picker.h) and return what was chosen, with the
 * console back in text:
 *
 *   >= 0   index of the item picked (Enter, a click, or the autoboot timer)
 *   -1     Esc: the caller falls back to the text menu
 *   -2     skipped: no display, kms_resolution=off, or a mode that would not set
 *
 * timeout_s > 0 starts an autoboot countdown on item `def`; any key or
 * pointer event stops it.  A pointer is not needed: the keyboard drives it.
 */
struct picker_item;
int  gfx_screen_run(const struct picker_item *items, int n, int def, int timeout_s,
                    const char *title);

/* ---- platform backend (bios/ or efi/) ----------------------------- */

const char *plat_name(void);                 /* "bios" or "uefi" */
uint64_t plat_ms(void);                      /* monotonic milliseconds */
void plat_sleep(unsigned ms);
void plat_idle(void);                        /* wait briefly for events */
int  plat_key_poll(void);                    /* key code or 0 */
void plat_reboot(void) __attribute__((noreturn));
void plat_shutdown(void) __attribute__((noreturn));

#define PLAT_ALLOC_KERNEL   1        /* kernel image and modules */
#define PLAT_ALLOC_BOOTDATA 2        /* boot info, tables, stack (< 4 GiB) */
#define PLAT_ALLOC_MODULE   3        /* loaded modules (may be large: ISO rootfs) */
int plat_alloc(int kind, uint64_t size, uint64_t align, uint64_t *phys);

/* typed copy of the firmware memory map, raw (not yet carved) */
int plat_memmap(struct prism_mmap_entry *buf, int max);

/* fill firmware dependent fields (framebuffer, rsdp, smbios, ...) */
void plat_fill_bootinfo(struct prism_bootinfo *bi);

/*
 * Point of no return: capture the final memory map into buf and release
 * firmware services (ExitBootServices on UEFI).  Memory used by the loader
 * itself must be typed PRISM_MEM_LOADER, firmware low memory RESERVED.
 */
int plat_exit(struct prism_mmap_entry *buf, int max);

int mmap_carve(struct prism_mmap_entry *m, int n, int max, uint64_t base, uint64_t len, uint32_t type);

/* ---- boot (boot.c) ------------------------------------------------- */

struct loaded_kernel {
    int      valid;
    char     path[128];
    uint64_t phys;
    uint64_t virt;                   /* virtual base */
    uint64_t size;
    uint64_t entry;                  /* virtual entry point */
};

int  kernel_load(const char *path, const char **err);
int  module_load(const char *path, const char *type, const char *name, const char **err);
void module_clear(void);
const struct loaded_kernel *kernel_info(void);
int  boot_kernel(const char *cmdline, const char **err);   /* only returns on error */

/* ---- environment (env.c) ------------------------------------------- */

const char *env_get(const char *name);
int  env_set(const char *name, const char *value, int overwrite);
void env_unset(const char *name);
void env_each(void (*cb)(const char *name, const char *value, void *arg), void *arg);

/* ---- helpers --------------------------------------------------------- */

static inline void outb(uint16_t p, uint8_t v) { __asm__ volatile("outb %0, %1" : : "a"(v), "Nd"(p)); }
static inline uint8_t inb(uint16_t p) { uint8_t v; __asm__ volatile("inb %1, %0" : "=a"(v) : "Nd"(p)); return v; }
static inline void outw(uint16_t p, uint16_t v) { __asm__ volatile("outw %0, %1" : : "a"(v), "Nd"(p)); }

int loader_run(void);                        /* lua_loader.c: runs loader.lua */

#endif
