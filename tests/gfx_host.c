/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Host-side tests of the loader's drawing layer (no QEMU needed): gfx.c is
 * built unchanged -- included right here so the pointer sprite can be
 * checked -- and drawn on a plain memory buffer, under ASan + UBSan so any
 * write outside the framebuffer is caught.
 *
 *   make gfxtest
 */
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static int failures, checks;
#define CHECK(c) do { checks++; if (!(c)) { failures++; \
    printf("  FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); } } while (0)
#define SECTION(n) printf("%s\n", n)

#include "gfx.c"

/* A framebuffer in malloc'd memory with a guard band on every side, so an
 * out-of-bounds write is seen even without the sanitizer. */
enum { GUARD = 256 };
struct fbmem {
    uint8_t *raw;
    size_t size;
    struct prism_framebuffer fb;
    struct gfx g;
};

static void fbmem_open(struct fbmem *m, uint32_t w, uint32_t h, uint32_t pitch,
                       int bgr)
{
    m->size = (size_t)pitch * h;
    m->raw = malloc(m->size + 2 * GUARD);
    memset(m->raw, 0xA5, m->size + 2 * GUARD);
    memset(m->raw + GUARD, 0, m->size);
    memset(&m->fb, 0, sizeof m->fb);
    m->fb.addr = (uint64_t)(uintptr_t)(m->raw + GUARD);
    m->fb.width = w;
    m->fb.height = h;
    m->fb.pitch = pitch;
    m->fb.bpp = 32;
    m->fb.red_bits = m->fb.green_bits = m->fb.blue_bits = 8;
    m->fb.green_shift = 8;
    if (bgr) { m->fb.blue_shift = 0; m->fb.red_shift = 16; }
    else     { m->fb.red_shift = 0;  m->fb.blue_shift = 16; }
}

static int guards_intact(const struct fbmem *m)
{
    for (int i = 0; i < GUARD; i++)
        if (m->raw[i] != 0xA5 || m->raw[GUARD + m->size + i] != 0xA5) return 0;
    return 1;
}

static uint32_t at(const struct fbmem *m, int x, int y)
{
    return *(const uint32_t *)(m->raw + GUARD + (size_t)y * m->fb.pitch + (size_t)x * 4);
}

static void fbmem_close(struct fbmem *m) { free(m->raw); }

/* ---- tests ------------------------------------------------------------------- */

static void test_init(void)
{
    struct fbmem m;
    struct gfx g;
    struct prism_framebuffer bad;

    SECTION("gfx: init and colour packing");
    fbmem_open(&m, 64, 32, 64 * 4, 1);
    CHECK(gfx_init(&m.g, &m.fb) == 0);
    CHECK(m.g.width == 64 && m.g.height == 32 && m.g.pitch == 256);
    CHECK(gfx_rgb(&m.g, 0x12, 0x34, 0x56) == 0x00123456);       /* BGRX: red at 16 */
    fbmem_close(&m);

    fbmem_open(&m, 64, 32, 64 * 4, 0);
    CHECK(gfx_init(&m.g, &m.fb) == 0);
    CHECK(gfx_rgb(&m.g, 0x12, 0x34, 0x56) == 0x00563412);       /* RGBX: red at 0 */
    CHECK(gfx_rgb(&m.g, 255, 255, 255) == 0x00FFFFFF);          /* reserved byte stays 0 */
    fbmem_close(&m);

    /* a 10-bit-per-channel style mask is packed down to its width */
    fbmem_open(&m, 64, 32, 64 * 4, 1);
    m.fb.red_bits = 5; m.fb.green_bits = 6; m.fb.blue_bits = 5;
    m.fb.red_shift = 11; m.fb.green_shift = 5; m.fb.blue_shift = 0;
    CHECK(gfx_init(&m.g, &m.fb) == 0);
    CHECK(gfx_rgb(&m.g, 255, 255, 255) == 0xFFFF);
    CHECK(gfx_rgb(&m.g, 0, 0, 0) == 0);
    fbmem_close(&m);

    /* what it refuses */
    fbmem_open(&m, 64, 32, 64 * 4, 1);
    bad = m.fb; bad.addr = 0;               CHECK(gfx_init(&g, &bad) < 0);
    bad = m.fb; bad.bpp = 16;               CHECK(gfx_init(&g, &bad) < 0);
    bad = m.fb; bad.width = 0;              CHECK(gfx_init(&g, &bad) < 0);
    bad = m.fb; bad.height = 0;             CHECK(gfx_init(&g, &bad) < 0);
    bad = m.fb; bad.pitch = 64 * 4 - 1;     CHECK(gfx_init(&g, &bad) < 0);
    bad = m.fb; bad.red_bits = 0;           CHECK(gfx_init(&g, &bad) < 0);
    bad = m.fb; bad.blue_bits = 9;          CHECK(gfx_init(&g, &bad) < 0);
    CHECK(gfx_init(&g, NULL) < 0);
    fbmem_close(&m);
}

static void test_fill(void)
{
    struct fbmem m;
    const uint32_t C = 0x00C0FFEE;

    SECTION("gfx: fill and clear, clipped");
    /* pitch wider than the row: the padding must never be touched */
    fbmem_open(&m, 40, 20, 40 * 4 + 32, 1);
    CHECK(gfx_init(&m.g, &m.fb) == 0);

    gfx_fill(&m.g, 5, 3, 10, 4, C);
    CHECK(at(&m, 5, 3) == C && at(&m, 14, 6) == C);
    CHECK(at(&m, 4, 3) == 0 && at(&m, 15, 3) == 0 && at(&m, 5, 2) == 0 && at(&m, 5, 7) == 0);

    /* clipped on every side, and wholly outside */
    gfx_fill(&m.g, -5, -5, 10, 10, 0x11);
    CHECK(at(&m, 0, 0) == 0x11 && at(&m, 4, 4) == 0x11);
    CHECK(at(&m, 5, 5) == C);                           /* the first rectangle, not overwritten */
    CHECK(at(&m, 5, 8) == 0 && at(&m, 20, 2) == 0);     /* clip stops at 5 */
    gfx_fill(&m.g, 35, 15, 100, 100, 0x22);
    CHECK(at(&m, 39, 19) == 0x22 && at(&m, 35, 15) == 0x22 && at(&m, 34, 15) == 0);
    gfx_fill(&m.g, 100, 100, 5, 5, 0x33);
    gfx_fill(&m.g, -100, 0, 50, 5, 0x33);
    gfx_fill(&m.g, 0, 0, 0, 5, 0x33);
    gfx_fill(&m.g, 0, 0, -3, 5, 0x33);
    CHECK(at(&m, 39, 0) != 0x33 && at(&m, 0, 10) != 0x33);

    gfx_clear(&m.g, C);
    int all = 1;
    for (int y = 0; y < 20; y++) for (int x = 0; x < 40; x++) all &= at(&m, x, y) == C;
    CHECK(all);
    /* the pitch padding at the end of every row is untouched */
    int pad = 1;
    for (int y = 0; y < 20; y++)
        for (int b = 40 * 4; b < (int)m.fb.pitch; b++)
            pad &= m.raw[GUARD + (size_t)y * m.fb.pitch + b] == 0;
    CHECK(pad);
    CHECK(guards_intact(&m));
    fbmem_close(&m);
}

/* A tiny pointer of our own for the tests that want known pixels: 'X' black,
 * 'o' white, ' ' transparent, hot spot at the top-left corner. */
enum { TS_W = 12, TS_H = 19 };
static const char *const test_art[TS_H] = {
    "X           ", "XX          ", "XoX         ", "XooX        ", "XoooX       ",
    "XooooX      ", "XoooooX     ", "XooooooX    ", "XoooooooX   ", "XooooooooX  ",
    "XoooooXXXXX ", "XooXooX     ", "XoX XooX    ", "XX  XooX    ", "X    XooX   ",
    "     XooX   ", "      XooX  ", "      XooX  ", "       XX   ",
};
static uint32_t test_img[TS_W * TS_H];

static void use_test_sprite(struct gfx *g)
{
    for (int j = 0; j < TS_H; j++)
        for (int i = 0; i < TS_W; i++) {
            char c = test_art[j][i];
            test_img[j * TS_W + i] = c == 'X' ? 0xFF000000u : c == 'o' ? 0xFFFFFFFFu : 0;
        }
    gfx_cursor_set(g, test_img, TS_W, TS_H, 0, 0);
}

static void test_sprite(void)
{
    struct fbmem m;
    SECTION("gfx: the Breeze pointer, by screen height");
    int heights[] = { 60, 1080, 1081, 1600, 1601, 2160 };
    int want[]    = { 24, 24,   32,   32,   48,   48 };
    for (int k = 0; k < 6; k++) {
        fbmem_open(&m, 16, (uint32_t)heights[k], 16 * 4, 1);
        CHECK(gfx_init(&m.g, &m.fb) == 0);
        CHECK(m.g.cur_w == want[k] && m.g.cur_h == want[k]);
        CHECK(m.g.cur_w <= GFX_CUR_MAX);
        CHECK(m.g.cur_hx >= 0 && m.g.cur_hx < m.g.cur_w && m.g.cur_hy >= 0 && m.g.cur_hy < m.g.cur_h);
        int opaque = 0, partial = 0;
        for (int i = 0; i < m.g.cur_w * m.g.cur_h; i++) {
            uint32_t a = m.g.cur_img[i] >> 24;
            opaque += a == 255; partial += a > 0 && a < 255;
        }
        CHECK(opaque > m.g.cur_w * 2);          /* a body and an outline */
        CHECK(partial > 0);                     /* antialiased edges */
        fbmem_close(&m);
    }

    /* a sprite the buffer cannot hold, or with a hot spot outside, is refused */
    fbmem_open(&m, 64, 64, 64 * 4, 1);
    gfx_init(&m.g, &m.fb);
    const uint32_t *keep = m.g.cur_img;
    static uint32_t big[(GFX_CUR_MAX + 1) * (GFX_CUR_MAX + 1)];
    gfx_cursor_set(&m.g, big, GFX_CUR_MAX + 1, GFX_CUR_MAX + 1, 0, 0);
    gfx_cursor_set(&m.g, test_img, TS_W, TS_H, TS_W, 0);
    gfx_cursor_set(&m.g, test_img, TS_W, TS_H, 0, -1);
    gfx_cursor_set(&m.g, NULL, TS_W, TS_H, 0, 0);
    CHECK(m.g.cur_img == keep);
    fbmem_close(&m);
}

static int rect_is(const struct fbmem *m, int x, int y, int w, int h, uint32_t px)
{
    for (int j = y; j < y + h; j++)
        for (int i = x; i < x + w; i++)
            if (at(m, i, j) != px) return 0;
    return 1;
}

static void test_cursor(void)
{
    struct fbmem m;
    const uint32_t BG = 0x00203040, BLACK = 0, WHITE = 0x00FFFFFF;

    SECTION("gfx: the pointer moves and puts the background back");
    fbmem_open(&m, 100, 60, 100 * 4, 1);
    CHECK(gfx_init(&m.g, &m.fb) == 0);
    use_test_sprite(&m.g);
    gfx_clear(&m.g, BG);
    CHECK(!m.g.cur_visible);

    gfx_cursor_move(&m.g, 10, 10);
    CHECK(m.g.cur_visible);
    CHECK(at(&m, 10, 10) == BLACK);                     /* hot spot: outline */
    CHECK(at(&m, 11, 12) == WHITE);                     /* row 2 "XoX": fill */
    CHECK(at(&m, 9, 10) == BG && at(&m, 10, 9) == BG);  /* nothing around it */
    CHECK(at(&m, 10 + TS_W, 10) == BG);
    CHECK(at(&m, 10 + 5, 10 + 1) == BG);                /* a transparent cell */

    /* moving restores what was under it, whatever it was */
    gfx_fill(&m.g, 40, 10, 30, 30, 0x00112233);         /* a patch of other colour */
    gfx_cursor_move(&m.g, 45, 15);
    CHECK(at(&m, 45, 15) == BLACK);
    gfx_cursor_move(&m.g, 80, 40);
    CHECK(rect_is(&m, 40, 10, 30, 30, 0x00112233));     /* the patch is whole again */
    CHECK(rect_is(&m, 10, 10, 1, 1, BG));               /* and the old spot too */

    /* hide */
    gfx_cursor_hide(&m.g);
    CHECK(!m.g.cur_visible);
    CHECK(at(&m, 80, 40) == BG);
    gfx_cursor_hide(&m.g);                              /* twice is harmless */
    CHECK(at(&m, 80, 40) == BG);

    /* a fill under the pointer: the pointer stays on top, and what it
     * saved is the NEW pixels (moving away shows the fill, not the old) */
    gfx_cursor_move(&m.g, 20, 20);
    gfx_fill(&m.g, 15, 15, 30, 30, 0x00ABCDEF);
    CHECK(m.g.cur_visible);
    CHECK(at(&m, 20, 20) == BLACK);                     /* still drawn */
    gfx_cursor_move(&m.g, 70, 5);
    CHECK(rect_is(&m, 15, 15, 30, 30, 0x00ABCDEF));
    /* a fill that does not touch it leaves it alone */
    gfx_fill(&m.g, 0, 50, 100, 10, 0x00777777);
    CHECK(at(&m, 70, 5) == BLACK);

    /* gfx_clear hides the pointer; showing it again works */
    gfx_clear(&m.g, BG);
    CHECK(!m.g.cur_visible);
    gfx_cursor_move(&m.g, 3, 3);
    CHECK(at(&m, 3, 3) == BLACK);
    gfx_cursor_hide(&m.g);
    CHECK(rect_is(&m, 0, 0, 100, 60, BG));
    CHECK(guards_intact(&m));
    fbmem_close(&m);
}

static void test_cursor_edges(void)
{
    struct fbmem m;
    const uint32_t BG = 0x00405060;
    static const int pos[][2] = {
        { -5, -5 }, { -TS_W, 0 }, { 0, -TS_H }, { 90, 50 }, { 99, 59 },
        { 100, 60 }, { 95, -10 }, { -10, 55 }, { 1000, 1000 }, { -1000, -1000 },
    };

    SECTION("gfx: the pointer at the edges of the screen");
    fbmem_open(&m, 100, 60, 100 * 4 + 16, 0);
    CHECK(gfx_init(&m.g, &m.fb) == 0);
    use_test_sprite(&m.g);
    gfx_clear(&m.g, BG);

    /* partly or fully off-screen: clipped, no write outside, and moving
     * on restores every pixel it touched */
    for (size_t i = 0; i < sizeof pos / sizeof *pos; i++) {
        gfx_cursor_move(&m.g, pos[i][0], pos[i][1]);
        CHECK(guards_intact(&m));
        gfx_cursor_hide(&m.g);
        CHECK(rect_is(&m, 0, 0, 100, 60, BG));
    }

    /* the hot spot at the very corner is drawn */
    gfx_cursor_move(&m.g, 0, 0);
    CHECK(at(&m, 0, 0) == 0);
    /* partly outside the left edge: the visible part of the sprite is there */
    gfx_cursor_move(&m.g, -3, 20);
    CHECK(at(&m, 0, 20 + 8) != BG);                     /* row 8 reaches column 3 */
    gfx_cursor_hide(&m.g);
    CHECK(rect_is(&m, 0, 0, 100, 60, BG));
    CHECK(guards_intact(&m));
    fbmem_close(&m);
}

static void test_hotspot_alpha(void)
{
    struct fbmem m;
    const uint32_t BG = 0x00204060;
    static uint32_t img[4 * 4];

    SECTION("gfx: hot spot offset and sprite alpha");
    fbmem_open(&m, 40, 30, 40 * 4, 1);
    CHECK(gfx_init(&m.g, &m.fb) == 0);
    for (int i = 0; i < 16; i++) img[i] = 0xFFFFFFFFu;            /* opaque white */
    img[0] = 0x80FF0000u;                                          /* half red, top-left */
    gfx_cursor_set(&m.g, img, 4, 4, 2, 1);                         /* hot spot (2, 1) */
    gfx_clear(&m.g, BG);
    gfx_cursor_move(&m.g, 10, 10);
    CHECK(at(&m, 8, 9) != BG);                                     /* sprite starts at (8, 9) */
    CHECK(at(&m, 7, 9) == BG && at(&m, 8, 8) == BG);
    CHECK(at(&m, 11, 12) == 0x00FFFFFF);                           /* its last pixel */
    CHECK(at(&m, 12, 12) == BG);
    uint32_t half = at(&m, 8, 9);                                  /* 50% red over BG */
    CHECK((half & 0xFF0000) > 0x800000 && (half & 0xFF0000) < 0xA00000);
    CHECK((half & 0xFF) > 0x20 && (half & 0xFF) < 0x40);           /* blue halved */

    /* changing the sprite while shown: the old one goes, the new one appears */
    gfx_cursor_set(&m.g, img + 5, 2, 2, 0, 0);
    CHECK(at(&m, 11, 12) == BG);
    CHECK(at(&m, 10, 10) == 0x00FFFFFF && at(&m, 11, 11) == 0x00FFFFFF && at(&m, 12, 10) == BG);
    gfx_cursor_hide(&m.g);
    CHECK(rect_is(&m, 0, 0, 40, 30, BG));
    CHECK(guards_intact(&m));
    fbmem_close(&m);
}

static void test_text(void)
{
    struct fbmem m;
    const uint32_t BG = 0x00101010;

    SECTION("gfx: antialiased text");
    fbmem_open(&m, 300, 100, 300 * 4 + 8, 1);
    CHECK(gfx_init(&m.g, &m.fb) == 0);
    use_test_sprite(&m.g);
    CHECK(gfx_font_count() >= 4);
    for (int f = 1; f < gfx_font_count(); f++) {
        CHECK(gfx_font_px(f) > gfx_font_px(f - 1));
        CHECK(gfx_font_height(f) > gfx_font_height(f - 1));
        CHECK(gfx_text_width(f, "PrismOS") > gfx_text_width(f - 1, "PrismOS"));
    }
    CHECK(gfx_text_width(1, "") == 0);
    CHECK(gfx_text_width(1, "WWWW") > gfx_text_width(1, "iiii"));    /* proportional */
    CHECK(gfx_text_width(1, "a\x01\xFF") == gfx_text_width(1, "a??"));  /* outside ASCII: '?' */

    gfx_clear(&m.g, BG);
    gfx_text(&m.g, 20, 10, 1, "Hello", 0xFFFFFF);
    int lit = 0, partial = 0, outside = 0;
    int w = gfx_text_width(1, "Hello"), h = gfx_font_height(1);
    for (int y = 0; y < 100; y++)
        for (int x = 0; x < 300; x++) {
            uint32_t px = at(&m, x, y);
            if (px == BG) continue;
            if (x < 20 - 3 || x > 20 + w + 3 || y < 10 || y >= 10 + h) outside++;
            lit += px == 0x00FFFFFF;
            partial += px != 0x00FFFFFF;
        }
    CHECK(lit > 20 && partial > 20);        /* solid cores and antialiased edges */
    CHECK(outside == 0);

    /* clipped on every side, no write outside, the pointer stays coherent */
    gfx_cursor_move(&m.g, 25, 15);
    gfx_text(&m.g, 22, 12, 3, "Pointer", 0xFFFFFF);
    CHECK(m.g.cur_visible);
    int xs[] = { -40, -5, 280, 299, 400 }, ys[] = { -30, -5, 90, 99, 200 };
    for (int a = 0; a < 5; a++)
        for (int b = 0; b < 5; b++) gfx_text(&m.g, xs[a], ys[b], 2, "Clipped text", 0xA0B0C0);
    CHECK(guards_intact(&m));
    gfx_cursor_hide(&m.g);
    gfx_clear(&m.g, BG);
    gfx_text(&m.g, 10, 10, 0, "", 0xFFFFFF);                         /* empty: nothing */
    CHECK(rect_is(&m, 0, 0, 300, 100, BG));
    CHECK(guards_intact(&m));
    fbmem_close(&m);
}

int main(void)
{
    test_init();
    test_fill();
    test_sprite();
    test_cursor();
    test_cursor_edges();
    test_hotspot_alpha();
    test_text();

    printf("\n%d checks, %d failed\n", checks, failures);
    return failures ? 1 : 0;
}
