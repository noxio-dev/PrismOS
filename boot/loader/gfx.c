/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/* The loader's drawing layer: see gfx.h. */
#include <string.h>
#include "gfx.h"
#include "gfx_font.h"
#include "gfx_cursor.h"

static inline uint32_t *pix(const struct gfx *g, int x, int y)
{
    return (uint32_t *)(g->base + (size_t)y * g->pitch + (size_t)x * 4);
}

static inline int on_screen(const struct gfx *g, int x, int y)
{
    return x >= 0 && y >= 0 && x < (int)g->width && y < (int)g->height;
}

uint32_t gfx_rgb(const struct gfx *g, uint8_t r, uint8_t gr, uint8_t b)
{
    return ((uint32_t)(r >> (8 - g->rb)) << g->rs) |
           ((uint32_t)(gr >> (8 - g->gb)) << g->gs) |
           ((uint32_t)(b >> (8 - g->bb)) << g->bs);
}

static inline uint32_t chan_get(uint32_t px, int shift, int bits)
{
    uint32_t v = (px >> shift) & ((1u << bits) - 1);
    return (v << (8 - bits)) | (v >> (2 * bits - 8 > 0 ? 2 * bits - 8 : 0));
}

/* dst with (r, g, b) over it at alpha a (0..255), packed for this framebuffer. */
static inline uint32_t blend_px(const struct gfx *g, uint32_t dst, uint32_t r,
                                uint32_t gr, uint32_t b, uint32_t a)
{
    uint32_t dr = chan_get(dst, g->rs, g->rb), dg = chan_get(dst, g->gs, g->gb),
             db = chan_get(dst, g->bs, g->bb);
    dr = (r * a + dr * (255 - a)) / 255;
    dg = (gr * a + dg * (255 - a)) / 255;
    db = (b * a + db * (255 - a)) / 255;
    return gfx_rgb(g, (uint8_t)dr, (uint8_t)dg, (uint8_t)db);
}

/* ---- the pointer ---------------------------------------------------------- */

/* The Breeze cursor in the size that suits the screen: 24 px up to 1080 lines
 * high, 32 up to 1600, 48 above. */
static void cursor_default(struct gfx *g)
{
    int k = g->height <= 1080 ? 0 : g->height <= 1600 ? 1 : 2;
    const struct gfx_cursordef *c = &gfx_cursors[k];
    g->cur_img = c->px;
    g->cur_w = c->w; g->cur_h = c->h;
    g->cur_hx = c->hx; g->cur_hy = c->hy;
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
    cursor_default(g);
    return 0;
}

/* Top-left of the sprite. */
static inline int cur_left(const struct gfx *g) { return g->cur_x - g->cur_hx; }
static inline int cur_top(const struct gfx *g)  { return g->cur_y - g->cur_hy; }

/* Save what is under the sprite, then draw it. */
static void cursor_draw(struct gfx *g)
{
    int x0 = cur_left(g), y0 = cur_top(g);
    for (int j = 0; j < g->cur_h; j++) {
        for (int i = 0; i < g->cur_w; i++) {
            int x = x0 + i, y = y0 + j;
            if (!on_screen(g, x, y)) continue;
            uint32_t *d = pix(g, x, y), s = g->cur_img[j * g->cur_w + i], a = s >> 24;
            g->under[j * g->cur_w + i] = *d;
            if (a == 255)
                *d = gfx_rgb(g, (uint8_t)(s >> 16), (uint8_t)(s >> 8), (uint8_t)s);
            else if (a)
                *d = blend_px(g, *d, (s >> 16) & 255, (s >> 8) & 255, s & 255, a);
        }
    }
    g->cur_visible = 1;
}

/* Put back what the sprite covered. */
static void cursor_erase(struct gfx *g)
{
    int x0 = cur_left(g), y0 = cur_top(g);
    for (int j = 0; j < g->cur_h; j++) {
        for (int i = 0; i < g->cur_w; i++) {
            int x = x0 + i, y = y0 + j;
            if (on_screen(g, x, y)) *pix(g, x, y) = g->under[j * g->cur_w + i];
        }
    }
    g->cur_visible = 0;
}

void gfx_cursor_set(struct gfx *g, const uint32_t *img, int w, int h, int hx, int hy)
{
    if (!img || w < 1 || h < 1 || w > GFX_CUR_MAX || h > GFX_CUR_MAX ||
        hx < 0 || hy < 0 || hx >= w || hy >= h) return;
    int was = g->cur_visible;
    if (was) cursor_erase(g);
    g->cur_img = img;
    g->cur_w = w; g->cur_h = h;
    g->cur_hx = hx; g->cur_hy = hy;
    if (was) cursor_draw(g);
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

/* A write over the sprite would leave its saved pixels stale: callers hide it
 * around the write and show it again over the new pixels. */
static int touches_cursor(const struct gfx *g, int x, int y, int w, int h)
{
    return g->cur_visible &&
           x < cur_left(g) + g->cur_w && x + w > cur_left(g) &&
           y < cur_top(g) + g->cur_h && y + h > cur_top(g);
}

/* ---- rectangles ------------------------------------------------------------- */

void gfx_fill(struct gfx *g, int x, int y, int w, int h, uint32_t px)
{
    if (x < 0) { w += x; x = 0; }
    if (y < 0) { h += y; y = 0; }
    if (w <= 0 || h <= 0 || x >= (int)g->width || y >= (int)g->height) return;
    if (w > (int)g->width - x) w = (int)g->width - x;
    if (h > (int)g->height - y) h = (int)g->height - y;

    int touches = touches_cursor(g, x, y, w, h);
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

/* ---- alpha, shapes, images ------------------------------------------------------ */

/* Is (i, j), inside a w x h box, outside the rounded corner of radius r? */
static int corner_cut(int i, int j, int w, int h, int r)
{
    int cx, cy;
    if (r <= 0) return 0;
    if (i < r) cx = r; else if (i >= w - r) cx = w - r - 1; else return 0;
    if (j < r) cy = r; else if (j >= h - r) cy = h - r - 1; else return 0;
    int dx = i - cx, dy = j - cy;
    return dx * dx + dy * dy > r * r;
}

void gfx_blend_rect(struct gfx *g, int x, int y, int w, int h, int r_px,
                    uint8_t r, uint8_t gr, uint8_t b, uint8_t alpha)
{
    int x0 = x, y0 = y, w0 = w, h0 = h;
    if (x < 0) { w += x; x = 0; }
    if (y < 0) { h += y; y = 0; }
    if (w <= 0 || h <= 0 || x >= (int)g->width || y >= (int)g->height) return;
    if (w > (int)g->width - x) w = (int)g->width - x;
    if (h > (int)g->height - y) h = (int)g->height - y;
    int touches = touches_cursor(g, x, y, w, h);
    if (touches) cursor_erase(g);
    for (int j = 0; j < h; j++) {
        uint32_t *row = pix(g, x, y + j);
        for (int i = 0; i < w; i++) {
            if (corner_cut(x - x0 + i, y - y0 + j, w0, h0, r_px)) continue;
            row[i] = blend_px(g, row[i], r, gr, b, alpha);
        }
    }
    if (touches) cursor_draw(g);
}

void gfx_ring(struct gfx *g, int cx, int cy, int ro, int ri, uint32_t px, int gap)
{
    int touches = touches_cursor(g, cx - ro, cy - ro, 2 * ro + 1, 2 * ro + 1);
    if (touches) cursor_erase(g);
    for (int j = -ro; j <= ro; j++) {
        for (int i = -ro; i <= ro; i++) {
            int d = i * i + j * j;
            if (d > ro * ro || d < ri * ri) continue;
            if (gap == 1 && i >= 0 && j < 0 && i <= -j) continue;            /* upper right */
            if (gap == 2 && j < 0 && (i < 0 ? -i : i) * 2 <= -j) continue;   /* top */
            if (on_screen(g, cx + i, cy + j)) *pix(g, cx + i, cy + j) = px;
        }
    }
    if (touches) cursor_draw(g);
}

void gfx_blit(struct gfx *g, const uint32_t *src, int sw, int sh,
              int dx, int dy, int dw, int dh, int fade)
{
    if (dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0) return;
    int touches = touches_cursor(g, dx, dy, dw, dh);
    if (touches) cursor_erase(g);
    for (int j = 0; j < dh; j++) {
        int y = dy + j;
        if (y < 0 || y >= (int)g->height) continue;
        /* source position in 1/256 pixel, centre-aligned */
        int sy = (int)(((long)(2 * j + 1) * sh * 256) / (2 * dh)) - 128;
        if (sy < 0) sy = 0;
        int y0 = sy >> 8, fy = sy & 255, y1 = y0 + 1 < sh ? y0 + 1 : y0;
        for (int i = 0; i < dw; i++) {
            int x = dx + i;
            if (x < 0 || x >= (int)g->width) continue;
            int sx = (int)(((long)(2 * i + 1) * sw * 256) / (2 * dw)) - 128;
            if (sx < 0) sx = 0;
            int x0 = sx >> 8, fx = sx & 255, x1 = x0 + 1 < sw ? x0 + 1 : x0;
            const uint32_t p[4] = { src[y0 * sw + x0], src[y0 * sw + x1],
                                    src[y1 * sw + x0], src[y1 * sw + x1] };
            const uint32_t wgt[4] = { (256 - fx) * (256 - fy), fx * (256 - fy),
                                      (256 - fx) * fy, fx * fy };
            /* premultiplied accumulation: no dark fringe at the edges */
            uint64_t a = 0, r = 0, gc = 0, b = 0;
            for (int k = 0; k < 4; k++) {
                uint32_t pa = p[k] >> 24;
                a  += (uint64_t)pa * wgt[k];
                r  += (uint64_t)pa * ((p[k] >> 16) & 255) * wgt[k];
                gc += (uint64_t)pa * ((p[k] >> 8) & 255) * wgt[k];
                b  += (uint64_t)pa * (p[k] & 255) * wgt[k];
            }
            if (!a) continue;
            uint32_t cr = (uint32_t)(r / a), cg = (uint32_t)(gc / a), cb = (uint32_t)(b / a);
            uint32_t ca = (uint32_t)(a >> 16);
            ca = ca * (uint32_t)fade / 255;
            if (!ca) continue;
            uint32_t *d = pix(g, x, y);
            *d = blend_px(g, *d, cr, cg, cb, ca);
        }
    }
    if (touches) cursor_draw(g);
}

/* ---- text ------------------------------------------------------------------------ */

int gfx_font_count(void) { return GFX_FONT_COUNT; }

static const struct gfx_fontdef *font_of(int font)
{
    if (font < 0) font = 0;
    if (font >= GFX_FONT_COUNT) font = GFX_FONT_COUNT - 1;
    return &gfx_fonts[font];
}

int gfx_font_px(int font)     { return font_of(font)->px; }
int gfx_font_height(int font) { return font_of(font)->height; }

static const struct gfx_glyph *glyph_of(const struct gfx_fontdef *f, unsigned char c)
{
    if (c < GFX_FONT_FIRST || c > GFX_FONT_LAST) c = '?';
    return &f->glyph[c - GFX_FONT_FIRST];
}

int gfx_text_width(int font, const char *s)
{
    const struct gfx_fontdef *f = font_of(font);
    int pen = 0;                                        /* 1/16 pixel */
    for (; *s; s++) pen += glyph_of(f, (unsigned char)*s)->adv;
    return (pen + 8) / 16;
}

void gfx_text(struct gfx *g, int x, int y, int font, const char *s, uint32_t rgb)
{
    const struct gfx_fontdef *f = font_of(font);
    int w = gfx_text_width(font, s), base = y + f->ascent;
    uint32_t r = (rgb >> 16) & 255, gr = (rgb >> 8) & 255, b = rgb & 255;
    int touches = touches_cursor(g, x - 2, y, w + 4, f->height);
    if (touches) cursor_erase(g);

    int pen = x * 16;
    for (; *s; s++) {
        const struct gfx_glyph *gl = glyph_of(f, (unsigned char)*s);
        int gx = (pen + 8) / 16 + gl->left, gy = base + gl->top;
        for (int j = 0; j < gl->h; j++) {
            int Y = gy + j;
            if (Y < 0 || Y >= (int)g->height) continue;
            for (int i = 0; i < gl->w; i++) {
                int X = gx + i;
                uint32_t a = f->bits[gl->off + j * gl->w + i];
                if (!a || X < 0 || X >= (int)g->width) continue;
                uint32_t *d = pix(g, X, Y);
                *d = a == 255 ? gfx_rgb(g, (uint8_t)r, (uint8_t)gr, (uint8_t)b)
                              : blend_px(g, *d, r, gr, b, a);
            }
        }
        pen += gl->adv;
    }
    if (touches) cursor_draw(g);
}
