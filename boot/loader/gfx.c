/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/* The loader's drawing layer: see gfx.h. */
#include <string.h>
#include "gfx.h"

/* The pointer: ' ' transparent, 'X' outline, 'o' fill.  The hot spot is the
 * top-left corner. */
static const char *const cursor_art[GFX_CUR_H] = {
    "X           ",
    "XX          ",
    "XoX         ",
    "XooX        ",
    "XoooX       ",
    "XooooX      ",
    "XoooooX     ",
    "XooooooX    ",
    "XoooooooX   ",
    "XooooooooX  ",
    "XoooooXXXXX ",
    "XooXooX     ",
    "XoX XooX    ",
    "XX  XooX    ",
    "X    XooX   ",
    "     XooX   ",
    "      XooX  ",
    "      XooX  ",
    "       XX   ",
};

static inline uint32_t *pix(const struct gfx *g, int x, int y)
{
    return (uint32_t *)(g->base + (size_t)y * g->pitch + (size_t)x * 4);
}

static inline int on_screen(const struct gfx *g, int x, int y)
{
    return x >= 0 && y >= 0 && x < (int)g->width && y < (int)g->height;
}

int gfx_init(struct gfx *g, const struct prism_framebuffer *fb)
{
    memset(g, 0, sizeof *g);
    if (!fb || !fb->addr || fb->bpp != 32 || !fb->width || !fb->height) return -1;
    if (fb->pitch < fb->width * 4) return -1;
    if (!fb->red_bits || fb->red_bits > 8 || !fb->green_bits || fb->green_bits > 8 ||
        !fb->blue_bits || fb->blue_bits > 8) return -1;
    if (fb->red_shift > 24 || fb->green_shift > 24 || fb->blue_shift > 24) return -1;

    g->base = (uint8_t *)(uintptr_t)fb->addr;
    g->width = fb->width;
    g->height = fb->height;
    g->pitch = fb->pitch;
    g->rs = fb->red_shift;   g->rb = fb->red_bits;
    g->gs = fb->green_shift; g->gb = fb->green_bits;
    g->bs = fb->blue_shift;  g->bb = fb->blue_bits;
    return 0;
}

uint32_t gfx_rgb(const struct gfx *g, uint8_t r, uint8_t gr, uint8_t b)
{
    return ((uint32_t)(r >> (8 - g->rb)) << g->rs) |
           ((uint32_t)(gr >> (8 - g->gb)) << g->gs) |
           ((uint32_t)(b >> (8 - g->bb)) << g->bs);
}

/* ---- the pointer ---------------------------------------------------------- */

static uint32_t cursor_px(const struct gfx *g, char c)
{
    return c == 'X' ? gfx_rgb(g, 0, 0, 0) : gfx_rgb(g, 255, 255, 255);
}

/* Save what is under the sprite at (cur_x, cur_y), then draw it. */
static void cursor_draw(struct gfx *g)
{
    for (int j = 0; j < GFX_CUR_H; j++) {
        for (int i = 0; i < GFX_CUR_W; i++) {
            int x = g->cur_x + i, y = g->cur_y + j;
            if (!on_screen(g, x, y)) continue;
            g->under[j * GFX_CUR_W + i] = *pix(g, x, y);
            char c = cursor_art[j][i];
            if (c != ' ') *pix(g, x, y) = cursor_px(g, c);
        }
    }
    g->cur_visible = 1;
}

/* Put back what the sprite covered. */
static void cursor_erase(struct gfx *g)
{
    for (int j = 0; j < GFX_CUR_H; j++) {
        for (int i = 0; i < GFX_CUR_W; i++) {
            int x = g->cur_x + i, y = g->cur_y + j;
            if (on_screen(g, x, y)) *pix(g, x, y) = g->under[j * GFX_CUR_W + i];
        }
    }
    g->cur_visible = 0;
}

void gfx_cursor_move(struct gfx *g, int x, int y)
{
    if (g->cur_visible) cursor_erase(g);
    g->cur_x = x;
    g->cur_y = y;
    cursor_draw(g);
}

void gfx_cursor_hide(struct gfx *g)
{
    if (g->cur_visible) cursor_erase(g);
}

/* ---- rectangles ------------------------------------------------------------- */

void gfx_fill(struct gfx *g, int x, int y, int w, int h, uint32_t px)
{
    if (x < 0) { w += x; x = 0; }
    if (y < 0) { h += y; y = 0; }
    if (w <= 0 || h <= 0 || x >= (int)g->width || y >= (int)g->height) return;
    if (w > (int)g->width - x) w = (int)g->width - x;
    if (h > (int)g->height - y) h = (int)g->height - y;

    /* a fill over the pointer would leave its saved pixels stale */
    int touches = g->cur_visible &&
                  x < g->cur_x + GFX_CUR_W && x + w > g->cur_x &&
                  y < g->cur_y + GFX_CUR_H && y + h > g->cur_y;
    if (touches) cursor_erase(g);

    for (int j = 0; j < h; j++) {
        uint32_t *row = pix(g, x, y + j);
        for (int i = 0; i < w; i++) row[i] = px;
    }

    if (touches) cursor_draw(g);
}

void gfx_clear(struct gfx *g, uint32_t px)
{
    gfx_cursor_hide(g);
    gfx_fill(g, 0, 0, (int)g->width, (int)g->height, px);
}
