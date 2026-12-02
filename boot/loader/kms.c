/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Boot-time KMS, the loader half: reads the configuration, asks the platform
 * backend what the display can do, ranks the modes (kms_core.c), commits the
 * best one and describes the result to the kernel (struct prism_display).
 *
 * The backend contract is in kms.h (plat_kms_*): efi/gop.c drives UEFI GOP,
 * bios/bios.c drives VESA VBE.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "platform.h"
#include "fs.h"
#include "kms.h"

static struct kms_probe probe;
static int probed, have_display;
static struct kms_edid edid;
static int edid_override;
static uint8_t edid_raw[KMS_EDID_MAX];
static size_t edid_raw_len;
static int native_idx = -1;

/* the table the kernel reads, and what the commit intends (see kms_note_mode) */
static struct prism_display_mode *out_modes;
static int out_n;
static int wanted = -1;                 /* mode index the request resolves to, -1: could not be honoured */

static const char *cfg(const char *name, const char *dflt)
{
    const char *v = env_get(name);
    return v && *v ? v : dflt;
}

unsigned kms_quirks(void) { return kms_parse_quirks(env_get("kms_quirks")); }

/* ---- configuration --------------------------------------------------------- */

static void read_policy(struct kms_policy *p)
{
    /* kms_resolution wins; vbe_mode is the pre-KMS spelling, which only ever
     * applied to BIOS boots, and still does */
    const char *res = env_get("kms_resolution");
    if ((!res || !*res) && !strcmp(plat_name(), "bios")) res = env_get("vbe_mode");
    if (!res || !*res) res = "auto";
    if (kms_parse_resolution(res, p) < 0) {
        printf("kms: '%s' is not a resolution (auto, keep, native, max, min, WxH, off): using auto\n", res);
        kms_parse_resolution("auto", p);
    }
    p->max_w = p->max_h = 0;
    const char *cap = env_get("kms_max");
    if (cap && *cap) {
        if (!kms_parse_size(cap, &p->max_w, &p->max_h)) {
            printf("kms: kms_max='%s' is not WxH: using %dx%d\n", cap, KMS_DEF_MAX_W, KMS_DEF_MAX_H);
            p->max_w = p->max_h = 0;
        }
    }
}

/* ---- probing ------------------------------------------------------------------ */

static void load_edid(void)
{
    const char *src = cfg("kms_edid", "auto");
    edid_override = 0;
    edid_raw_len = 0;
    memset(&edid, 0, sizeof edid);

    if (!strcasecmp(src, "off") || !strcasecmp(src, "no") || !strcasecmp(src, "none")) return;

    if (src[0] == '/') {                            /* kms_edid=/boot/edid/monitor.bin */
        char *buf = NULL;
        size_t len = 0;
        if (fs_readall(src, &buf, &len) >= 0 && buf) {
            struct kms_edid e;
            if (len > KMS_EDID_MAX) len = KMS_EDID_MAX;
            if (kms_edid_parse((const uint8_t *)buf, len, &e) == 0) {
                memcpy(edid_raw, buf, len);
                edid_raw_len = e.blocks * 128u;
                edid = e;
                edid_override = 1;
                free(buf);
                return;
            }
            printf("kms: %s is not a valid EDID: using the monitor's\n", src);
            free(buf);
        } else {
            printf("kms: cannot read %s: using the monitor's EDID\n", src);
        }
    } else if (strcasecmp(src, "auto")) {
        printf("kms: kms_edid='%s' is not auto, off or a path: using auto\n", src);
    }

    if (probe.edid_len >= 128) {
        struct kms_edid e;
        if (kms_edid_parse(probe.edid, probe.edid_len, &e) == 0) {
            memcpy(edid_raw, probe.edid, e.blocks * 128u);
            edid_raw_len = e.blocks * 128u;
            edid = e;
        }
    }
}

static void do_probe(void)
{
    memset(&probe, 0, sizeof probe);
    probe.current = -1;
    have_display = plat_kms_probe(&probe) == 0 && probe.n > 0;
    if (!have_display) { probe.n = 0; probe.current = -1; }
    probed = 1;
    load_edid();
    native_idx = have_display ? kms_edid_find_native(probe.modes, probe.n, &edid) : -1;
    for (int i = 0; i < probe.n; i++) {
        probe.modes[i].flags = 0;
        if (i == native_idx) probe.modes[i].flags |= PRISM_DMODE_NATIVE;
        if (i == probe.current) probe.modes[i].flags |= PRISM_DMODE_CURRENT;
    }
}

int kms_view_get(struct kms_view *v, int refresh)
{
    if (!probed || refresh) do_probe();
    memset(v, 0, sizeof *v);
    v->pr = &probe;
    v->edid = edid;
    v->edid_override = edid_override;
    v->native = native_idx;
    read_policy(&v->policy);
    return have_display ? 0 : -1;
}

int kms_plan(const struct kms_view *v, const char *spec, int *order, int max, struct kms_policy *used)
{
    struct kms_policy p = v->policy;
    if (spec) {
        struct kms_policy q;
        if (kms_parse_resolution(spec, &q) < 0) return -1;
        q.max_w = p.max_w;
        q.max_h = p.max_h;
        p = q;
    }
    if (used) *used = p;
    if (p.kind == KMS_OFF || !v->pr || v->pr->n <= 0) return 0;

    /* UEFI's "auto" is "keep what the firmware chose": the GOP mode the
     * firmware (and the user's setup screen) picked is the best guess there is */
    struct kms_policy rp = p;
    if (rp.kind == KMS_AUTO && plat_kms_auto_keeps_current()) rp.kind = KMS_KEEP;
    return kms_rank(v->pr->modes, v->pr->n, &rp, v->pr->current, v->native, order, max);
}

/* ---- what the kernel is told -------------------------------------------------- */

static void clear_current(void)
{
    for (int i = 0; i < out_n; i++) out_modes[i].flags &= ~PRISM_DMODE_CURRENT;
}

void kms_note_mode(struct prism_bootinfo *bi, int idx, const struct prism_framebuffer *fb)
{
    struct prism_display *d = &bi->display;

    bi->fb = *fb;
    bi->flags = (bi->flags & ~PRISM_FLAG_VGATEXT) | PRISM_FLAG_FB;
    clear_current();
    if (idx >= 0 && idx < out_n) {
        out_modes[idx].flags |= PRISM_DMODE_CURRENT;
        if (fb->pitch) out_modes[idx].pitch = fb->pitch;
    }
    d->current = idx >= 0 ? (uint32_t)idx : PRISM_DISP_NONE;
    d->flags &= ~(PRISM_DISP_MODESET | PRISM_DISP_FALLBACK);
    if (idx != probe.current) d->flags |= PRISM_DISP_MODESET;
    if (wanted < 0 || idx != wanted) d->flags |= PRISM_DISP_FALLBACK;
}

void kms_note_none(struct prism_bootinfo *bi)
{
    memset(&bi->fb, 0, sizeof bi->fb);
    bi->flags &= ~PRISM_FLAG_FB;
    clear_current();
    bi->display.current = PRISM_DISP_NONE;
    bi->display.flags &= ~PRISM_DISP_MODESET;
    plat_kms_nofb(bi);
}

/* The mode index the request means, or -1 when it cannot be honoured. */
static int resolve_wanted(const struct kms_policy *p, const int *order, int n)
{
    if (n <= 0) return -1;
    switch (p->kind) {
    case KMS_NATIVE: return native_idx;
    case KMS_EXACT:
        return (probe.modes[order[0]].width == p->width && probe.modes[order[0]].height == p->height)
               ? order[0] : -1;
    case KMS_KEEP: return probe.current >= 0 ? probe.current : order[0];
    default:
        if (p->kind == KMS_AUTO && plat_kms_auto_keeps_current() && probe.current >= 0) return probe.current;
        return order[0];
    }
}

void kms_setup(struct prism_bootinfo *bi, void *area, size_t area_size)
{
    struct prism_display *d = &bi->display;
    struct kms_view v;
    struct kms_policy used;
    int order[KMS_MAX_TRIES];

    memset(d, 0, sizeof *d);
    d->size = sizeof *d;
    d->driver = PRISM_DISP_DRIVER_NONE;
    d->current = d->native = PRISM_DISP_NONE;
    d->mode_entry_size = sizeof(struct prism_display_mode);
    bi->flags |= PRISM_FLAG_DISPLAY;
    out_modes = NULL;
    out_n = 0;
    wanted = -1;

    read_policy(&used);
    if (used.kind == KMS_OFF) { plat_kms_nofb(bi); return; }

    if (kms_view_get(&v, 1) < 0 || area_size < KMS_AREA_SIZE) { plat_kms_nofb(bi); return; }
    int n = kms_plan(&v, NULL, order, KMS_MAX_TRIES, &used);
    if (n <= 0) { plat_kms_nofb(bi); return; }

    /* the table and the EDID outlive this call: they go into loader memory */
    uint8_t *base = area;
    out_modes = (struct prism_display_mode *)(base + KMS_AREA_MODES_OFF);
    out_n = probe.n;
    memcpy(out_modes, probe.modes, (size_t)probe.n * sizeof *out_modes);
    d->modes_phys = (uint64_t)(uintptr_t)out_modes;
    d->mode_count = (uint32_t)probe.n;
    d->driver = (uint32_t)probe.driver;
    d->native = native_idx >= 0 ? (uint32_t)native_idx : PRISM_DISP_NONE;
    if (edid_raw_len >= 128) {
        memcpy(base + KMS_AREA_EDID_OFF, edid_raw, edid_raw_len);
        d->edid_phys = (uint64_t)(uintptr_t)(base + KMS_AREA_EDID_OFF);
        d->edid_size = (uint32_t)edid_raw_len;
        d->flags |= PRISM_DISP_EDID_VALID | (edid_override ? PRISM_DISP_EDID_OVERRIDE : 0);
    }

    wanted = resolve_wanted(&used, order, n);

    struct prism_framebuffer fb;
    memset(&fb, 0, sizeof fb);
    int idx = plat_kms_apply(bi, &probe, order, n, kms_quirks(), &fb);
    if (idx < 0) kms_note_none(bi);
    else kms_note_mode(bi, idx, &fb);
}

void kms_restore(void) { plat_kms_restore(); }
