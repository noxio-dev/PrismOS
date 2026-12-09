/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Boot-time KMS backend for UEFI: the Graphics Output Protocol.
 *
 * Connector  = a GOP handle (kms_gop picks which one)
 * Modes      = QueryMode() 0 .. MaxMode-1, framebuffer-capable 32 bpp only
 * EDID       = EFI_EDID_ACTIVE_PROTOCOL, then EFI_EDID_DISCOVERED_PROTOCOL
 * Commit     = SetMode(), then the framebuffer is re-read (its base can move)
 *
 * Quirks, named after their OpenCore counterparts:
 *   reconnect  ReconnectGraphicsOnConnect: connect every controller before
 *              looking for GOPs, for firmware that only brings the GPU up on demand
 *   clear      ClearScreenOnModeSwitch: some GPUs leave garbage after SetMode
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "efi.h"
#include "platform.h"
#include "kms.h"

extern EFI_HANDLE efi_image;
extern EFI_SYSTEM_TABLE *efi_st;
extern EFI_BOOT_SERVICES *efi_bs;

static EFI_GRAPHICS_OUTPUT_PROTOCOL *gop;
static EFI_HANDLE gop_handle;
static uint32_t orig_mode;
static int switched;
static int reconnected;

/* ---- helpers --------------------------------------------------------------------- */

static int bits_of(uint32_t m) { return m ? __builtin_popcount(m) : 0; }

/* Describe a GOP mode.  0 when it has no usable linear framebuffer. */
static int describe(const EFI_GRAPHICS_OUTPUT_MODE_INFORMATION *i, struct prism_display_mode *m)
{
    memset(m, 0, sizeof *m);
    if (i->pixel_format == PixelBltOnly) return 0;
    if (i->pixels_per_scan_line < i->horizontal_resolution) return 0;
    m->width = i->horizontal_resolution;
    m->height = i->vertical_resolution;
    m->bpp = 32;
    m->pitch = i->pixels_per_scan_line * 4;
    m->red_bits = m->green_bits = m->blue_bits = 8;
    if (i->pixel_format == PixelRedGreenBlueReserved8BitPerColor) {
        m->red_shift = 0; m->green_shift = 8; m->blue_shift = 16;
    } else if (i->pixel_format == PixelBlueGreenRedReserved8BitPerColor) {
        m->blue_shift = 0; m->green_shift = 8; m->red_shift = 16;
    } else {                                           /* PixelBitMask */
        uint32_t r = i->red_mask, g = i->green_mask, b = i->blue_mask;
        if (!r || !g || !b || bits_of(r) > 8 || bits_of(g) > 8 || bits_of(b) > 8) return 0;
        m->red_shift = (uint8_t)__builtin_ctz(r);   m->red_bits = (uint8_t)bits_of(r);
        m->green_shift = (uint8_t)__builtin_ctz(g); m->green_bits = (uint8_t)bits_of(g);
        m->blue_shift = (uint8_t)__builtin_ctz(b);  m->blue_bits = (uint8_t)bits_of(b);
    }
    return 1;
}

/* The framebuffer as it is right now (after a SetMode, the base may differ). */
static int current_fb(struct prism_framebuffer *fb)
{
    struct prism_display_mode m;
    if (!gop || !gop->mode || !gop->mode->info || !gop->mode->frame_buffer_base) return 0;
    if (!describe(gop->mode->info, &m)) return 0;
    memset(fb, 0, sizeof *fb);
    fb->addr = gop->mode->frame_buffer_base;
    fb->width = m.width;
    fb->height = m.height;
    fb->pitch = m.pitch;
    fb->bpp = 32;
    fb->red_shift = m.red_shift;     fb->red_bits = m.red_bits;
    fb->green_shift = m.green_shift; fb->green_bits = m.green_bits;
    fb->blue_shift = m.blue_shift;   fb->blue_bits = m.blue_bits;
    return 1;
}

static void connect_everything(void)
{
    EFI_HANDLE *h = NULL;
    UINTN n = 0;
    if (reconnected) return;
    reconnected = 1;
    if (efi_bs->locate_handle_buffer(ByAllHandles, NULL, NULL, &n, &h) != EFI_SUCCESS || !h) return;
    for (UINTN i = 0; i < n; i++) efi_bs->connect_controller(h[i], NULL, NULL, 1);
    efi_bs->free_pool(h);
}

/* Which GOP is "the display": kms_gop = console | first | largest | N */
static int select_gop(void)
{
    static const EFI_GUID gop_guid = GUID_GOP;
    const char *sel = env_get("kms_gop");
    EFI_HANDLE *h = NULL;
    UINTN n = 0, pick = 0;
    int found = 0;

    gop = NULL;
    gop_handle = NULL;
    if (!sel || !*sel) sel = "console";

    if (efi_bs->locate_handle_buffer(ByProtocol, (EFI_GUID *)&gop_guid, NULL, &n, &h) != EFI_SUCCESS || !h || !n)
        n = 0;

    if (n && strcmp(sel, "console")) {
        char *end;
        unsigned long idx = strtoul(sel, &end, 10);
        if (!strcmp(sel, "first")) {
            pick = 0;
        } else if (!strcmp(sel, "largest")) {
            uint64_t best = 0;
            for (UINTN i = 0; i < n; i++) {
                EFI_GRAPHICS_OUTPUT_PROTOCOL *g = NULL;
                if (efi_bs->handle_protocol(h[i], (EFI_GUID *)&gop_guid, (void **)&g) != EFI_SUCCESS || !g || !g->mode)
                    continue;
                if (g->mode->frame_buffer_size > best) { best = g->mode->frame_buffer_size; pick = i; }
            }
        } else if (end != sel && !*end && idx < n) {
            pick = idx;
        } else {
            printf("kms: kms_gop='%s' is not console, first, largest or a valid index (%u GOP): using console\n",
                   sel, (unsigned)n);
            sel = "console";
        }
        if (strcmp(sel, "console")) {
            if (efi_bs->handle_protocol(h[pick], (EFI_GUID *)&gop_guid, (void **)&gop) == EFI_SUCCESS && gop) {
                gop_handle = h[pick];
                found = 1;
            }
        }
    }
    if (h) efi_bs->free_pool(h);

    if (!found) {                                      /* the console's GOP, as before KMS */
        if (efi_st->console_out_handle &&
            efi_bs->handle_protocol(efi_st->console_out_handle, (EFI_GUID *)&gop_guid, (void **)&gop) == EFI_SUCCESS &&
            gop) {
            gop_handle = efi_st->console_out_handle;
        } else if (efi_bs->locate_protocol((EFI_GUID *)&gop_guid, NULL, (void **)&gop) != EFI_SUCCESS) {
            gop = NULL;
        }
    }
    if (!gop || !gop->mode || !gop->query_mode || !gop->set_mode) { gop = NULL; return -1; }
    if (!switched) orig_mode = gop->mode->mode;
    return 0;
}

static size_t read_edid(uint8_t *dst, size_t max)
{
    static const EFI_GUID guids[2] = { GUID_EDID_ACTIVE, GUID_EDID_DISCOVERED };
    for (int g = 0; g < 2; g++) {
        EFI_EDID_PROTOCOL *e = NULL;
        int ok = gop_handle &&
                 efi_bs->handle_protocol(gop_handle, (EFI_GUID *)&guids[g], (void **)&e) == EFI_SUCCESS;
        if (!ok) {
            e = NULL;
            ok = efi_bs->locate_protocol((EFI_GUID *)&guids[g], NULL, (void **)&e) == EFI_SUCCESS;
        }
        if (ok && e && e->edid && e->size_of_edid >= 128) {
            size_t n = e->size_of_edid > max ? max : e->size_of_edid;
            memcpy(dst, e->edid, n);
            return n;
        }
    }
    return 0;
}

/* ---- backend ---------------------------------------------------------------------- */

int plat_kms_auto_keeps_current(void) { return 1; }

int plat_kms_probe(struct kms_probe *pr)
{
    if (kms_quirks() & KMS_Q_RECONNECT) connect_everything();
    if (select_gop() < 0) return -1;

    pr->driver = PRISM_DISP_DRIVER_GOP;
    pr->n = 0;
    pr->current = -1;
    uint32_t count = gop->mode->max_mode;
    for (uint32_t i = 0; i < count && pr->n < KMS_MAX_MODES; i++) {
        EFI_GRAPHICS_OUTPUT_MODE_INFORMATION *info = NULL;
        UINTN sz = 0;
        if (gop->query_mode(gop, i, &sz, &info) != EFI_SUCCESS || !info) continue;
        struct prism_display_mode *m = &pr->modes[pr->n];
        if (describe(info, m)) {
            m->id = i;
            if (i == gop->mode->mode) pr->current = pr->n;
            pr->n++;
        }
        efi_bs->free_pool(info);
    }
    if (pr->n <= 0) return -1;
    pr->edid_len = read_edid(pr->edid, sizeof pr->edid);
    return 0;
}

int plat_kms_apply(struct prism_bootinfo *bi, const struct kms_probe *pr, const int *order, int n,
                   unsigned quirks, struct prism_framebuffer *fb)
{
    (void)bi;
    if (!gop) return -1;
    for (int t = 0; t < n; t++) {
        const struct prism_display_mode *m = &pr->modes[order[t]];
        int changed = 0;

        if (m->id != gop->mode->mode) {
            if (gop->set_mode(gop, m->id) != EFI_SUCCESS) continue;
            switched = 1;
            changed = 1;
            if (gop->mode->mode != m->id) continue;    /* firmware lied about success */
        }
        if (!current_fb(fb)) continue;
        if (changed && (quirks & KMS_Q_CLEAR)) {
            uint64_t bytes = (uint64_t)fb->pitch * fb->height;
            if (gop->mode->frame_buffer_size && bytes > gop->mode->frame_buffer_size)
                bytes = gop->mode->frame_buffer_size;
            memset((void *)(uintptr_t)fb->addr, 0, bytes);
        }
        return order[t];
    }
    return -1;
}

/* No framebuffer for the kernel: on UEFI that is simply the absence of the flag. */
void plat_kms_nofb(struct prism_bootinfo *bi) { bi->flags &= ~PRISM_FLAG_FB; }

/* The boot failed after the mode switch and the firmware is still alive. */
void plat_kms_restore(void)
{
    if (switched && gop && gop->mode && gop->mode->mode != orig_mode) gop->set_mode(gop, orig_mode);
    switched = 0;
}

/* The graphical loader screen.  UEFI's "auto" keeps the firmware's mode, so by
 * default this does not even switch; when kms_resolution asks for another one
 * it is set now, and plat_gfx_leave() puts the firmware's own mode back before
 * the text menu (the boot KMS commits its choice again at boot time). */
int plat_gfx_enter(const struct kms_probe *pr, const int *order, int n, struct prism_framebuffer *fb)
{
    return plat_kms_apply(NULL, pr, order, n, kms_quirks(), fb);
}

void plat_gfx_leave(void) { plat_kms_restore(); }

/* Width of the GOP's current mode, 0 before it is located: the absolute
 * pointer (efi.c) is scaled to it so that a sweep across the tablet is a
 * sweep across the screen. */
uint32_t gop_current_width(void)
{
    return gop && gop->mode && gop->mode->info ? gop->mode->info->horizontal_resolution : 0;
}
