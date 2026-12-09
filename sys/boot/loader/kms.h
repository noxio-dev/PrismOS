/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Boot-time KMS: the loader's display layer.
 *
 * Same vocabulary as the kernel's DRM/KMS, at loader scale: a *connector*
 * (the monitor, described by its EDID), a list of *modes* the firmware can
 * drive, a *policy* that ranks them, and a *commit* that sets the best one,
 * falling back to the next candidates and finally to the firmware's own mode.
 * The result is handed to the kernel in struct prism_display.
 *
 * The configuration is OpenCore-flavoured (UEFI/Output: Resolution,
 * ReconnectGraphicsOnConnect, ClearScreenOnModeSwitch, GOP selection) but
 * spelled as loader.conf variables:
 *
 *   kms_resolution   auto | keep | native | max | min | WxH | off
 *   kms_max          cap used by "auto" (default 1920x1080)
 *   kms_edid         auto | off | /path/to/edid.bin (override)
 *   kms_gop          console | first | largest | N        (UEFI)
 *   kms_quirks       comma list: reconnect, clear          (UEFI)
 *
 * kms_core.c is pure (no firmware, no allocation, no I/O) so the host test
 * tests/kms_host.c can compile and exercise it as is.
 */
#ifndef LOADER_KMS_H
#define LOADER_KMS_H

#include <stddef.h>
#include <stdint.h>
#include <prism/boot.h>

#define KMS_MAX_MODES   PRISM_DISPLAY_MAX_MODES
#define KMS_EDID_MAX    PRISM_EDID_MAX
#define KMS_MAX_TRIES   4               /* candidates tried before giving up */
#define KMS_MIN_W       640             /* smaller modes are never picked */
#define KMS_MIN_H       400
#define KMS_DEF_MAX_W   1920            /* default cap of "auto" */
#define KMS_DEF_MAX_H   1080

/* ---- policy (kms_core.c) ------------------------------------------------ */

enum kms_kind {
    KMS_AUTO,           /* largest mode within the cap, else the smallest above it */
    KMS_KEEP,           /* the firmware's current mode, then like auto */
    KMS_NATIVE,         /* the monitor's preferred mode (EDID), then like auto */
    KMS_MAX,            /* the largest mode, no cap */
    KMS_MIN,            /* the smallest usable mode */
    KMS_EXACT,          /* width x height, then like auto */
    KMS_OFF,            /* no framebuffer for the kernel (VGA text / headless) */
};

struct kms_policy {
    enum kms_kind kind;
    uint32_t width, height;             /* KMS_EXACT */
    uint32_t max_w, max_h;              /* the cap of auto, 0 = default */
};

/* "auto", "1280x1024", "1280x1024@32", "Native", ...  Returns 0, or -1 when
 * the text is not a resolution (p is then left at KMS_AUTO). */
int  kms_parse_resolution(const char *s, struct kms_policy *p);
/* strict "WxH" (digits, 'x' or 'X', digits).  Returns 1 on success. */
int  kms_parse_size(const char *s, uint32_t *w, uint32_t *h);
const char *kms_kind_name(enum kms_kind k);
/* "auto (cap 1920x1080)", "exact 1280x1024", ... */
void kms_policy_str(const struct kms_policy *p, char *buf, size_t n);

/* A mode the loader may pick: 32 bpp, at least KMS_MIN_W x KMS_MIN_H. */
int  kms_mode_usable(const struct prism_display_mode *m);

/*
 * Order the usable modes by preference (best first) into order[]; returns how
 * many.  `current` / `native` are indices into modes[] or -1.  Deterministic
 * and stable: ties keep the firmware's order, which is what makes "auto" give
 * the very same answer the pre-KMS BIOS loader gave.
 */
int  kms_rank(const struct prism_display_mode *modes, int n, const struct kms_policy *p,
              int current, int native, int *order, int max);

/* ---- EDID (kms_core.c) -------------------------------------------------- */

struct kms_edid {
    int      valid;             /* header + checksum of block 0 are good */
    int      blocks;            /* leading blocks whose checksum is good (>= 1 if valid) */
    uint8_t  version, revision;
    char     mfg[4];            /* PNP id, "DEL", "SAM", ... */
    uint16_t product;
    char     name[14];          /* monitor name descriptor, "" if none */
    uint32_t pref_w, pref_h;    /* first detailed timing: the preferred mode, 0 if none */
    uint32_t width_mm, height_mm;
};

/* Returns 0 and fills *o when block 0 is a sane EDID, -1 (and o->valid = 0). */
int  kms_edid_parse(const uint8_t *edid, size_t len, struct kms_edid *o);
/* Index of the usable mode matching the EDID's preferred size, or -1. */
int  kms_edid_find_native(const struct prism_display_mode *modes, int n, const struct kms_edid *e);

/* ---- quirks ------------------------------------------------------------- */

#define KMS_Q_RECONNECT (1u << 0)   /* connect every controller so every GOP shows up */
#define KMS_Q_CLEAR     (1u << 1)   /* black out the framebuffer after a mode switch */
/* Parse "reconnect,clear"; unknown names are ignored.  Pure. */
unsigned kms_parse_quirks(const char *list);

/* ---- what a backend reports (kms.c owns the storage) --------------------- */

struct kms_probe {
    int      driver;                            /* PRISM_DISP_DRIVER_* */
    struct prism_display_mode modes[KMS_MAX_MODES];
    int      n;
    int      current;                           /* index of the mode in use now, -1 unknown */
    uint8_t  edid[KMS_EDID_MAX];
    size_t   edid_len;                          /* firmware's EDID, 0 if none */
};

/* ---- the loader side (kms.c) --------------------------------------------- */

unsigned kms_quirks(void);                      /* from kms_quirks in the environment */

/*
 * Called by boot_kernel() after plat_fill_bootinfo(), before the page tables
 * are built: probe, rank, commit (UEFI) or plan the commit (BIOS: the switch
 * happens at the point of no return), and fill bi->fb, bi->flags and
 * bi->display.  `area` is loader memory that outlives the call (it becomes
 * the mode table and EDID the kernel reads).
 */
#define KMS_AREA_EDID_OFF   0x0000
#define KMS_AREA_MODES_OFF  0x0200
#define KMS_AREA_SIZE       0x4000
void kms_setup(struct prism_bootinfo *bi, void *area, size_t area_size);
/* Undo a UEFI mode switch if the boot fails afterwards (firmware still alive). */
void kms_restore(void);

/* Backends call these from their commit once the final mode is known. */
void kms_note_mode(struct prism_bootinfo *bi, int idx, const struct prism_framebuffer *fb);
void kms_note_none(struct prism_bootinfo *bi);

/* What `loader.kms()` and the loader prompt's `kms` command show. */
struct kms_view {
    const struct kms_probe *pr;
    struct kms_edid edid;
    int    edid_override;                       /* edid comes from kms_edid=<file> */
    int    native;                              /* modes[] index of the preferred mode, -1 */
    struct kms_policy policy;                   /* as configured, auto already mapped */
};
int  kms_view_get(struct kms_view *v, int refresh);     /* 0, or -1 when there is no display */
/* Candidates for `spec` (NULL: the configured policy), best first.  Returns the
 * count, or -1 when `spec` is not a resolution.  *used is the policy applied. */
int  kms_plan(const struct kms_view *v, const char *spec, int *order, int max, struct kms_policy *used);

/* ---- platform backend (efi/gop.c or bios/bios.c) -------------------------- */

/* Enumerate the drivable modes and read the EDID.  0, or -1: no usable display. */
int  plat_kms_probe(struct kms_probe *pr);
/* 1 when "auto" should keep the firmware's current mode (UEFI), 0 on BIOS. */
int  plat_kms_auto_keeps_current(void);
/*
 * Switch to the first candidate that works (order[0..n), best first) and
 * describe it in *fb.  UEFI does it now; BIOS verifies the first candidate and
 * does the switch from plat_exit(), telling kms_note_mode()/kms_note_none()
 * if it had to fall back.  Returns the index in pr->modes[] or -1 (no mode).
 */
int  plat_kms_apply(struct prism_bootinfo *bi, const struct kms_probe *pr, const int *order,
                    int n, unsigned quirks, struct prism_framebuffer *fb);
/* No framebuffer for the kernel: BIOS falls back to VGA text, UEFI to nothing. */
void plat_kms_nofb(struct prism_bootinfo *bi);
void plat_kms_restore(void);

/*
 * Early use of the display, by the graphical loader screen (gfx_screen.c):
 * the same candidates as plat_kms_apply(), but the switch happens NOW, on
 * both platforms, and the loader keeps the framebuffer for itself.
 * plat_gfx_enter() returns the index in pr->modes[] it set, or -1 (the display
 * is then as it was); plat_gfx_leave() puts the text console back.  The boot
 * KMS (kms_setup) is not involved: it probes and commits again at boot time.
 */
int  plat_gfx_enter(const struct kms_probe *pr, const int *order, int n, struct prism_framebuffer *fb);
void plat_gfx_leave(void);

#endif
