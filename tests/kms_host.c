/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Host-side tests of the loader's boot-time KMS (no QEMU needed).  It builds
 * boot/loader/kms_core.c and boot/loader/kms.c unchanged and drives them with
 * a fake firmware backend:
 *
 *   make kmstest
 */
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include "platform.h"
#include "fs.h"
#include "kms.h"

static int failures, checks;
#define CHECK(c) do { checks++; if (!(c)) { failures++; \
    printf("  FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); } } while (0)
#define SECTION(n) printf("%s\n", n)

/* ---- fake loader environment ------------------------------------------------ */

static struct { char name[32]; char val[96]; } envtab[16];
static int envn;
static void env_reset(void) { envn = 0; }
static void setenv_(const char *n, const char *v)
{
    for (int i = 0; i < envn; i++) if (!strcmp(envtab[i].name, n)) { strcpy(envtab[i].val, v); return; }
    strcpy(envtab[envn].name, n); strcpy(envtab[envn].val, v); envn++;
}
const char *env_get(const char *n)
{
    for (int i = 0; i < envn; i++) if (!strcmp(envtab[i].name, n)) return envtab[i].val;
    return NULL;
}
int env_set(const char *n, const char *v, int o) { (void)o; setenv_(n, v); return 0; }
void env_unset(const char *n) { (void)n; }
void env_each(void (*cb)(const char *, const char *, void *), void *a) { (void)cb; (void)a; }

static const uint8_t *fs_data; static size_t fs_len; static const char *fs_path;
int fs_readall(const char *path, char **buf, size_t *len)
{
    if (!fs_path || strcmp(path, fs_path)) return -2;
    *buf = malloc(fs_len + 1);
    memcpy(*buf, fs_data, fs_len);
    *len = fs_len;
    return 0;
}

/* ---- fake firmware ------------------------------------------------------------ */

static struct { int wh[16][2]; int n; int current; int driver; int keeps; int has_edid;
                uint8_t edid[256]; size_t edid_len; int apply_fail; int nofb_flag;
                int applied; int restored; int fail_first; } fw;

static void fw_reset(int driver, int keeps)
{
    memset(&fw, 0, sizeof fw);
    fw.driver = driver; fw.keeps = keeps; fw.current = -1;
}
static void fw_mode(int w, int h) { fw.wh[fw.n][0] = w; fw.wh[fw.n][1] = h; fw.n++; }

int plat_kms_probe(struct kms_probe *pr)
{
    if (!fw.n) return -1;
    pr->driver = fw.driver;
    for (int i = 0; i < fw.n; i++) {
        struct prism_display_mode *m = &pr->modes[i];
        m->id = 0x100 + i; m->width = fw.wh[i][0]; m->height = fw.wh[i][1];
        m->bpp = 32; m->pitch = m->width * 4;
        m->red_shift = 16; m->red_bits = 8; m->green_shift = 8; m->green_bits = 8;
        m->blue_shift = 0; m->blue_bits = 8;
    }
    pr->n = fw.n;
    pr->current = fw.current;
    if (fw.has_edid) { memcpy(pr->edid, fw.edid, fw.edid_len); pr->edid_len = fw.edid_len; }
    return 0;
}
int plat_kms_auto_keeps_current(void) { return fw.keeps; }
const char *plat_name(void) { return fw.driver == PRISM_DISP_DRIVER_GOP ? "uefi" : "bios"; }
int plat_kms_apply(struct prism_bootinfo *bi, const struct kms_probe *pr, const int *order, int n,
                   unsigned q, struct prism_framebuffer *fb)
{
    (void)bi; (void)q;
    fw.applied++;
    if (fw.apply_fail) return -1;
    int pick = order[fw.fail_first && n > 1 ? 1 : 0];
    fb->addr = 0xE0000000u; fb->width = pr->modes[pick].width; fb->height = pr->modes[pick].height;
    fb->pitch = fb->width * 4; fb->bpp = 32;
    fb->red_shift = 16; fb->red_bits = 8; fb->green_shift = 8; fb->green_bits = 8; fb->blue_bits = 8;
    return pick;
}
void plat_kms_nofb(struct prism_bootinfo *bi)
{
    if (fw.nofb_flag) bi->flags |= PRISM_FLAG_VGATEXT;
}
void plat_kms_restore(void) { fw.restored++; }

/* ---- EDID builder --------------------------------------------------------------- */

static void edid_fix(uint8_t *b)
{
    uint8_t s = 0;
    b[127] = 0;
    for (int i = 0; i < 127; i++) s = (uint8_t)(s + b[i]);
    b[127] = (uint8_t)(0x100 - s);
}

static void edid_make(uint8_t *b, int w, int h, const char *name)
{
    static const uint8_t hdr[8] = { 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0 };
    memset(b, 0, 128);
    memcpy(b, hdr, 8);
    b[8] = 0x10; b[9] = 0xAC;                 /* "DEL" */
    b[10] = 0x34; b[11] = 0x12;
    b[18] = 1; b[19] = 4;
    b[21] = 53; b[22] = 30;
    uint8_t *d = b + 54;                      /* preferred detailed timing */
    d[0] = 0x01; d[1] = 0x1D;                 /* pixel clock != 0 */
    d[2] = w & 0xFF;  d[4] = (uint8_t)((w >> 8) << 4);
    d[5] = h & 0xFF;  d[7] = (uint8_t)((h >> 8) << 4);
    if (name) {
        uint8_t *n = b + 54 + 18;
        n[3] = 0xFC;
        memset(n + 5, ' ', 13);
        size_t l = strlen(name);
        memcpy(n + 5, name, l);
        n[5 + l] = 0x0A;
    }
    edid_fix(b);
}

/* ---- tests ---------------------------------------------------------------------- */

static struct prism_display_mode M(int w, int h, int bpp)
{
    struct prism_display_mode m;
    memset(&m, 0, sizeof m);
    m.width = w; m.height = h; m.bpp = bpp; m.pitch = w * 4;
    return m;
}

static void test_parse(void)
{
    struct kms_policy p;
    uint32_t w, h;
    SECTION("resolution syntax");
    CHECK(kms_parse_size("1920x1080", &w, &h) && w == 1920 && h == 1080);
    CHECK(kms_parse_size("800X600", &w, &h) && w == 800 && h == 600);
    CHECK(!kms_parse_size("1920x", &w, &h));
    CHECK(!kms_parse_size("x1080", &w, &h));
    CHECK(!kms_parse_size("1920x1080x", &w, &h));
    CHECK(!kms_parse_size("0x0", &w, &h));
    CHECK(!kms_parse_size("99999x10", &w, &h));
    CHECK(!kms_parse_size("12 x 12", &w, &h));
    CHECK(kms_parse_resolution("auto", &p) == 0 && p.kind == KMS_AUTO);
    CHECK(kms_parse_resolution("AUTO", &p) == 0 && p.kind == KMS_AUTO);
    CHECK(kms_parse_resolution("  Native ", &p) == 0 && p.kind == KMS_NATIVE);
    CHECK(kms_parse_resolution("keep", &p) == 0 && p.kind == KMS_KEEP);
    CHECK(kms_parse_resolution("max", &p) == 0 && p.kind == KMS_MAX);
    CHECK(kms_parse_resolution("min", &p) == 0 && p.kind == KMS_MIN);
    CHECK(kms_parse_resolution("1280x1024", &p) == 0 && p.kind == KMS_EXACT && p.width == 1280 && p.height == 1024);
    CHECK(kms_parse_resolution("1280x1024@32", &p) == 0 && p.kind == KMS_EXACT);
    CHECK(kms_parse_resolution("1280x1024@16", &p) < 0);
    const char *offs[] = { "off", "OFF", "no", "NO", "0", "text", "none", "false" };
    for (unsigned i = 0; i < sizeof offs / sizeof *offs; i++)
        CHECK(kms_parse_resolution(offs[i], &p) == 0 && p.kind == KMS_OFF);
    CHECK(kms_parse_resolution("banana", &p) < 0 && p.kind == KMS_AUTO);
    CHECK(kms_parse_resolution("", &p) < 0);
    CHECK(kms_parse_resolution(NULL, &p) < 0);
    CHECK(kms_parse_resolution("this-is-a-very-long-string-that-cannot-be-a-resolution", &p) < 0);
    CHECK(kms_parse_quirks("reconnect,clear") == (KMS_Q_RECONNECT | KMS_Q_CLEAR));
    CHECK(kms_parse_quirks(" Clear ; bogus") == KMS_Q_CLEAR);
    CHECK(kms_parse_quirks("") == 0 && kms_parse_quirks(NULL) == 0);
    char s[64];
    kms_parse_resolution("auto", &p);
    kms_policy_str(&p, s, sizeof s);
    CHECK(!strcmp(s, "auto (cap 1920x1080)"));
    kms_parse_resolution("1024x768", &p);
    kms_policy_str(&p, s, sizeof s);
    CHECK(!strcmp(s, "1024x768"));
}

static void test_rank(void)
{
    SECTION("mode ranking");
    struct prism_display_mode m[] = {
        M(640, 480, 32),      /* 0: the smallest usable one */
        M(800, 600, 32),      /* 1 */
        M(1024, 768, 32),     /* 2 */
        M(1920, 1080, 32),    /* 3 */
        M(2560, 1440, 32),    /* 4 */
        M(3840, 2160, 32),    /* 5 */
        M(1280, 1024, 24),    /* 6: not 32 bpp */
        M(1600, 1200, 32),    /* 7 */
        M(1920, 1080, 32),    /* 8: duplicate of 3 */
    };
    int n = sizeof m / sizeof *m, order[16];
    struct kms_policy p = { KMS_AUTO, 0, 0, 0, 0 };

    int k = kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(k == 8);                          /* only the 24 bpp one is out */
    CHECK(order[0] == 3 && order[1] == 8);  /* 1080p, ties in firmware order */
    CHECK(order[2] == 2);                   /* then 1024x768: 1600x1200 is taller than the cap */
    CHECK(order[k - 3] == 7 && order[k - 2] == 4 && order[k - 1] == 5);   /* over the cap: smallest first, after */

    p.kind = KMS_MAX;
    kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(order[0] == 5);
    p.kind = KMS_MIN;
    kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(order[0] == 0);
    p.kind = KMS_EXACT; p.width = 1024; p.height = 768;
    kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(order[0] == 2 && order[1] == 3);
    p.width = 1000; p.height = 1000;       /* not there: acts like auto */
    kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(order[0] == 3);
    p.kind = KMS_KEEP;
    kms_rank(m, n, &p, 4, -1, order, 16);
    CHECK(order[0] == 4 && order[1] == 3);  /* the current mode first, auto after */
    kms_rank(m, n, &p, 6, -1, order, 16);
    CHECK(order[0] == 3);                   /* an unusable current mode is ignored */
    p.kind = KMS_NATIVE;
    kms_rank(m, n, &p, -1, 7, order, 16);
    CHECK(order[0] == 7);
    kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(order[0] == 3);                   /* no EDID: auto */
    p.kind = KMS_AUTO; p.max_w = 1280; p.max_h = 1024;
    kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(order[0] == 2);                   /* a custom cap */
    p.max_w = p.max_h = 600;                /* nothing fits: the smallest of them all */
    kms_rank(m, n, &p, -1, -1, order, 16);
    CHECK(order[0] == 0);
    p.kind = KMS_OFF;
    CHECK(kms_rank(m, n, &p, -1, -1, order, 16) == 0);
    p.kind = KMS_AUTO; p.max_w = p.max_h = 0;
    CHECK(kms_rank(m, n, &p, -1, -1, order, 3) == 3);        /* bounded by `max` */
    CHECK(kms_rank(NULL, 0, &p, -1, -1, order, 3) == 0);
    CHECK(kms_rank(m, n, &p, 99, 99, order, 16) == 8);       /* bad indices are ignored */

    struct prism_display_mode big[KMS_MAX_MODES + 8];
    for (int i = 0; i < KMS_MAX_MODES + 8; i++) big[i] = M(800 + i, 600, 32);
    int o2[KMS_MAX_MODES];
    CHECK(kms_rank(big, KMS_MAX_MODES + 8, &p, -1, -1, o2, KMS_MAX_MODES) == KMS_MAX_MODES);
}

static void test_edid(void)
{
    SECTION("EDID");
    uint8_t e[256];
    struct kms_edid o;
    edid_make(e, 2560, 1440, "U2723QE");
    CHECK(kms_edid_parse(e, 128, &o) == 0 && o.valid);
    CHECK(o.pref_w == 2560 && o.pref_h == 1440);
    CHECK(!strcmp(o.mfg, "DEL") && o.product == 0x1234);
    CHECK(!strcmp(o.name, "U2723QE"));
    CHECK(o.width_mm == 530 && o.height_mm == 300 && o.version == 1 && o.revision == 4);
    CHECK(o.blocks == 1);

    e[30] ^= 0x55;                              /* corrupt: checksum fails */
    CHECK(kms_edid_parse(e, 128, &o) < 0 && !o.valid);
    edid_make(e, 1920, 1080, NULL);
    e[0] = 1;
    edid_fix(e);                                /* good checksum, bad header */
    CHECK(kms_edid_parse(e, 128, &o) < 0);
    CHECK(kms_edid_parse(e, 64, &o) < 0);       /* too short */
    CHECK(kms_edid_parse(NULL, 0, &o) < 0);

    edid_make(e, 1920, 1080, NULL);
    CHECK(kms_edid_parse(e, 128, &o) == 0 && o.name[0] == 0);
    e[126] = 1;                                 /* one extension announced, but not there */
    edid_fix(e);
    CHECK(kms_edid_parse(e, 128, &o) == 0 && o.blocks == 1);
    memset(e + 128, 0, 128);
    e[128] = 0x02;                              /* CTA-861 block with a good checksum */
    uint8_t s = 0;
    for (int i = 128; i < 255; i++) s = (uint8_t)(s + e[i]);
    e[255] = (uint8_t)(0x100 - s);
    CHECK(kms_edid_parse(e, 256, &o) == 0 && o.blocks == 2);
    e[255] ^= 1;
    CHECK(kms_edid_parse(e, 256, &o) == 0 && o.blocks == 1);   /* bad extension is dropped */

    edid_make(e, 1920, 1080, NULL);
    kms_edid_parse(e, 128, &o);
    struct prism_display_mode m[] = { M(1280, 720, 32), M(1920, 1080, 32), M(1920, 1080, 24) };
    CHECK(kms_edid_find_native(m, 3, &o) == 1);
    m[1].bpp = 24;
    CHECK(kms_edid_find_native(m, 3, &o) == -1);
    o.valid = 0;
    CHECK(kms_edid_find_native(m, 3, &o) == -1);
}

static struct prism_bootinfo bi;
static uint8_t area[KMS_AREA_SIZE];

static void run_setup(void)
{
    memset(&bi, 0, sizeof bi);
    memset(area, 0, sizeof area);
    bi.flags = 0;
    kms_setup(&bi, area, sizeof area);
}
static const struct prism_display_mode *table(void) { return (const void *)(uintptr_t)bi.display.modes_phys; }

static void test_setup_bios(void)
{
    SECTION("kms_setup, BIOS-like backend (auto = best up to 1080p)");
    env_reset();
    fw_reset(PRISM_DISP_DRIVER_VBE, 0);
    fw_mode(640, 480); fw_mode(1024, 768); fw_mode(2560, 1440); fw_mode(1920, 1080); fw_mode(1280, 1024);
    run_setup();
    CHECK(bi.flags & PRISM_FLAG_DISPLAY);
    CHECK(bi.flags & PRISM_FLAG_FB);
    CHECK(!(bi.flags & PRISM_FLAG_VGATEXT));
    CHECK(bi.fb.width == 1920 && bi.fb.height == 1080 && bi.fb.addr);
    CHECK(bi.display.size == sizeof bi.display);
    CHECK(bi.display.driver == PRISM_DISP_DRIVER_VBE);
    CHECK(bi.display.mode_count == 5 && bi.display.mode_entry_size == sizeof(struct prism_display_mode));
    CHECK(bi.display.current == 3);
    CHECK(bi.display.native == PRISM_DISP_NONE);
    CHECK(table()[3].flags & PRISM_DMODE_CURRENT);
    CHECK(!(table()[0].flags & PRISM_DMODE_CURRENT));
    CHECK(bi.display.flags & PRISM_DISP_MODESET);          /* unknown current: we changed it */
    CHECK(!(bi.display.flags & PRISM_DISP_FALLBACK));
    CHECK(bi.display.edid_size == 0);
    CHECK((uint8_t *)(uintptr_t)bi.display.modes_phys == area + KMS_AREA_MODES_OFF);

    SECTION("explicit resolution, then one that is not there");
    setenv_("kms_resolution", "1024x768");
    run_setup();
    CHECK(bi.fb.width == 1024 && !(bi.display.flags & PRISM_DISP_FALLBACK));
    setenv_("kms_resolution", "1600x900");
    run_setup();
    CHECK(bi.fb.width == 1920 && (bi.display.flags & PRISM_DISP_FALLBACK));

    SECTION("legacy vbe_mode still works, kms_resolution wins over it");
    env_reset();
    setenv_("vbe_mode", "1024x768");
    run_setup();
    CHECK(bi.fb.width == 1024);
    setenv_("kms_resolution", "max");
    run_setup();
    CHECK(bi.fb.width == 2560);
    setenv_("kms_resolution", "min");
    run_setup();
    CHECK(bi.fb.width == 640);

    SECTION("custom cap and a bad value");
    env_reset();
    setenv_("kms_max", "1280x1024");
    run_setup();
    CHECK(bi.fb.width == 1280 && bi.fb.height == 1024);
    env_reset();
    setenv_("kms_resolution", "banana");
    setenv_("kms_max", "huge");
    run_setup();
    CHECK(bi.fb.width == 1920);                              /* both fall back to defaults */

    SECTION("off: VGA text is the platform's business");
    env_reset();
    setenv_("kms_resolution", "off");
    fw.nofb_flag = 1;
    int applied0 = fw.applied;
    run_setup();
    CHECK(!(bi.flags & PRISM_FLAG_FB) && (bi.flags & PRISM_FLAG_VGATEXT));
    CHECK(bi.fb.addr == 0 && bi.display.driver == PRISM_DISP_DRIVER_NONE && bi.display.current == PRISM_DISP_NONE);
    CHECK(bi.flags & PRISM_FLAG_DISPLAY);
    CHECK(fw.applied == applied0);                          /* never touched the hardware */
    env_reset();
    setenv_("vbe_mode", "off");                             /* the old spelling */
    run_setup();
    CHECK(!(bi.flags & PRISM_FLAG_FB));

    SECTION("backend refuses every mode / no display at all");
    env_reset();
    fw.apply_fail = 1;
    run_setup();
    CHECK(!(bi.flags & PRISM_FLAG_FB) && bi.display.current == PRISM_DISP_NONE && (bi.flags & PRISM_FLAG_VGATEXT));
    fw.n = 0;
    fw.apply_fail = 0;
    run_setup();
    CHECK(!(bi.flags & PRISM_FLAG_FB) && bi.display.mode_count == 0);

    SECTION("late fallback (BIOS: the switch happens at the point of no return)");
    env_reset();
    fw_reset(PRISM_DISP_DRIVER_VBE, 0);
    fw_mode(1024, 768); fw_mode(1920, 1080);
    run_setup();
    CHECK(bi.fb.width == 1920);
    struct prism_framebuffer fb = bi.fb;
    fb.width = 1024; fb.height = 768; fb.pitch = 4096;
    kms_note_mode(&bi, 0, &fb);                              /* what plat_exit does on a refusal */
    CHECK(bi.fb.width == 1024 && bi.display.current == 0);
    CHECK((table()[0].flags & PRISM_DMODE_CURRENT) && !(table()[1].flags & PRISM_DMODE_CURRENT));
    CHECK(bi.display.flags & PRISM_DISP_FALLBACK);
    kms_note_none(&bi);
    CHECK(!(bi.flags & PRISM_FLAG_FB) && bi.fb.addr == 0 && bi.display.current == PRISM_DISP_NONE);
    CHECK(!(table()[0].flags & PRISM_DMODE_CURRENT) && !(table()[1].flags & PRISM_DMODE_CURRENT));
}

static void test_setup_uefi(void)
{
    SECTION("kms_setup, UEFI-like backend (auto = keep the firmware's mode)");
    env_reset();
    fw_reset(PRISM_DISP_DRIVER_GOP, 1);
    fw_mode(800, 600); fw_mode(1024, 768); fw_mode(1920, 1080); fw_mode(1280, 720);
    fw.current = 1;
    run_setup();
    CHECK(bi.fb.width == 1024 && bi.display.current == 1);
    CHECK(!(bi.display.flags & PRISM_DISP_MODESET));         /* nothing changed */
    CHECK(!(bi.display.flags & PRISM_DISP_FALLBACK));
    CHECK(bi.display.driver == PRISM_DISP_DRIVER_GOP);
    CHECK(table()[1].flags & PRISM_DMODE_CURRENT);

    setenv_("kms_resolution", "max");
    run_setup();
    CHECK(bi.fb.width == 1920 && (bi.display.flags & PRISM_DISP_MODESET));

    SECTION("auto with an unknown current mode");
    env_reset();
    fw.current = -1;
    run_setup();
    CHECK(bi.fb.width == 1920);                              /* falls to the generic ranking */

    SECTION("first candidate refused, the next one is applied");
    fw.fail_first = 1;
    setenv_("kms_resolution", "max");
    run_setup();
    CHECK(bi.fb.width != 1920 && (bi.display.flags & PRISM_DISP_FALLBACK));

    SECTION("vbe_mode is a BIOS-only spelling: UEFI never read it");
    env_reset();
    fw.fail_first = 0;
    fw.current = 1;
    setenv_("vbe_mode", "max");
    run_setup();
    CHECK(bi.fb.width == 1024);                              /* still "keep" */
    setenv_("kms_resolution", "max");
    run_setup();
    CHECK(bi.fb.width == 1920);

    SECTION("restore is forwarded");
    int r = fw.restored;
    kms_restore();
    CHECK(fw.restored == r + 1);
}

static void test_edid_flow(void)
{
    SECTION("EDID: firmware, native, override");
    env_reset();
    fw_reset(PRISM_DISP_DRIVER_GOP, 1);
    fw_mode(1024, 768); fw_mode(1920, 1080); fw_mode(2560, 1440);
    fw.current = 0;
    fw.has_edid = 1;
    edid_make(fw.edid, 2560, 1440, "PRISM-MON");
    fw.edid_len = 128;

    run_setup();
    CHECK(bi.display.edid_size == 128 && (bi.display.flags & PRISM_DISP_EDID_VALID));
    CHECK(!(bi.display.flags & PRISM_DISP_EDID_OVERRIDE));
    CHECK(bi.display.native == 2 && (table()[2].flags & PRISM_DMODE_NATIVE));
    CHECK(!memcmp((void *)(uintptr_t)bi.display.edid_phys, fw.edid, 128));
    CHECK(bi.fb.width == 1024);                              /* auto still keeps the current mode */

    setenv_("kms_resolution", "native");
    run_setup();
    CHECK(bi.fb.width == 2560 && !(bi.display.flags & PRISM_DISP_FALLBACK));

    SECTION("native without EDID is a flagged fallback");
    setenv_("kms_edid", "off");
    run_setup();
    CHECK(bi.display.edid_size == 0 && bi.display.native == PRISM_DISP_NONE);
    CHECK(bi.fb.width == 1920 && (bi.display.flags & PRISM_DISP_FALLBACK));

    SECTION("EDID override from a file");
    static uint8_t file[128];
    edid_make(file, 1920, 1080, "FILE-MON");
    fs_data = file; fs_len = 128; fs_path = "/boot/edid/mon.bin";
    setenv_("kms_edid", "/boot/edid/mon.bin");
    run_setup();
    CHECK((bi.display.flags & PRISM_DISP_EDID_OVERRIDE) && bi.display.native == 1);
    CHECK(bi.fb.width == 1920 && !(bi.display.flags & PRISM_DISP_FALLBACK));
    struct kms_view v;
    kms_view_get(&v, 0);
    CHECK(v.edid_override && !strcmp(v.edid.name, "FILE-MON"));

    SECTION("bad / missing override file falls back to the monitor");
    file[20] ^= 0xFF;
    run_setup();
    CHECK(!(bi.display.flags & PRISM_DISP_EDID_OVERRIDE) && bi.display.native == 2);
    setenv_("kms_edid", "/nope");
    run_setup();
    CHECK(!(bi.display.flags & PRISM_DISP_EDID_OVERRIDE) && bi.display.native == 2);
    fs_path = NULL;

    SECTION("a corrupt firmware EDID is ignored, not trusted");
    env_reset();
    fw.edid[40] ^= 0x7F;
    run_setup();
    CHECK(bi.display.edid_size == 0 && bi.display.native == PRISM_DISP_NONE);
}

static void test_plan(void)
{
    SECTION("kms_plan (the `kms plan` command)");
    env_reset();
    fw_reset(PRISM_DISP_DRIVER_VBE, 0);
    fw_mode(800, 600); fw_mode(1920, 1080); fw_mode(1280, 1024);
    struct kms_view v;
    int order[8];
    struct kms_policy used;
    CHECK(kms_view_get(&v, 1) == 0);
    CHECK(kms_plan(&v, NULL, order, 8, &used) == 3 && order[0] == 1 && used.kind == KMS_AUTO);
    CHECK(kms_plan(&v, "800x600", order, 8, &used) == 3 && order[0] == 0 && used.kind == KMS_EXACT);
    CHECK(kms_plan(&v, "off", order, 8, &used) == 0 && used.kind == KMS_OFF);
    CHECK(kms_plan(&v, "banana", order, 8, &used) == -1);
    fw.n = 0;
    CHECK(kms_view_get(&v, 1) == -1);
}

int main(void)
{
    test_parse();
    test_rank();
    test_edid();
    test_setup_bios();
    test_setup_uefi();
    test_edid_flow();
    test_plan();
    printf("%d checks, %d failure(s)\n", checks, failures);
    return failures ? 1 : 0;
}
