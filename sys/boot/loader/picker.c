/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/* The graphical boot picker: see picker.h. */
#include <string.h>
#include "picker.h"
#include "gfx_icons.h"

#define LABEL_MAX 20        /* characters kept of a label */

#define C_BG        0x080808
#define C_TITLE     0xE8E8E8
#define C_LABEL     0x8C8C8C
#define C_LABEL_SEL 0xFFFFFF
#define C_HINT      0x6E6E6E
#define C_STATUS    0xB4B4B4
#define C_GLYPH     0xD8D8D8        /* the drawn icons: restart, power */

static uint32_t col(const struct gfx *g, uint32_t rgb)
{
    return gfx_rgb(g, (uint8_t)(rgb >> 16), (uint8_t)(rgb >> 8), (uint8_t)rgb);
}

static void bg_rect(struct picker *p, int y0, int y1)
{
    gfx_fill(p->g, 0, y0, (int)p->g->width, y1 - y0, col(p->g, C_BG));
}

/* A label as it will be drawn: cut with ".." when it is too long. */
static void label_text(const char *s, char *buf)
{
    size_t l = strlen(s);
    if (l > LABEL_MAX) {
        memcpy(buf, s, LABEL_MAX - 2);
        buf[LABEL_MAX - 2] = buf[LABEL_MAX - 1] = '.';
        buf[LABEL_MAX] = 0;
    } else {
        memcpy(buf, s, l + 1);
    }
}

void picker_init(struct picker *p, struct gfx *g, const struct picker_item *items,
                 int n, int sel, const char *title, const char *hint)
{
    memset(p, 0, sizeof *p);
    p->g = g;
    if (n > PICKER_MAX_ITEMS) n = PICKER_MAX_ITEMS;
    if (n < 0) n = 0;
    for (int i = 0; i < n; i++) p->items[i] = items[i];
    p->n = n;
    p->title = title ? title : "";
    p->hint = hint ? hint : "";

    int W = (int)g->width, H = (int)g->height;
    p->f_label = H < 600 ? 0 : H < 1400 ? 1 : 2;
    p->f_hint  = H < 1400 ? 0 : 1;
    p->f_title = H < 600 ? 2 : 3;
    p->icon = H / 8;
    if (p->icon < 48) p->icon = 48;
    if (p->icon > 160) p->icon = 160;
    p->pad = p->icon / 8;

    int longest = 0;
    for (int i = 0; i < n; i++) {
        char buf[LABEL_MAX + 1];
        label_text(p->items[i].label, buf);
        int w = gfx_text_width(p->f_label, buf);
        if (w > longest) longest = w;
    }
    p->tile_w = p->icon * 5 / 4;
    if (longest + 2 * p->pad > p->tile_w) p->tile_w = longest + 2 * p->pad;
    p->tile_h = p->pad + p->icon + p->pad + gfx_font_height(p->f_label) + p->pad;

    int margin = p->icon / 2;                   /* room for the scroll arrows */
    p->fit = (W - 2 * margin) / p->tile_w;
    if (p->fit < 1) p->fit = 1;
    if (p->fit > n) p->fit = n > 0 ? n : 1;

    p->row_y = H * 45 / 100 - p->tile_h / 2;
    p->band_y = p->row_y - p->pad;
    p->band_h = p->tile_h + 2 * p->pad;
    p->sel = 0;
    picker_select(p, sel);
}

/* Keep the row's x coordinate current: it centres the visible tiles. */
static void layout_x(struct picker *p)
{
    int shown = p->n - p->first;
    if (shown > p->fit) shown = p->fit;
    p->row_x = ((int)p->g->width - shown * p->tile_w) / 2;
}

int picker_select(struct picker *p, int i)
{
    int old_sel = p->sel, old_first = p->first;
    if (p->n == 0) return 0;
    if (i < 0) i = 0;
    if (i >= p->n) i = p->n - 1;
    p->sel = i;
    if (p->sel < p->first) p->first = p->sel;
    if (p->sel >= p->first + p->fit) p->first = p->sel - p->fit + 1;
    layout_x(p);
    return p->sel != old_sel || p->first != old_first;
}

int picker_hit(const struct picker *p, int x, int y)
{
    if (y < p->row_y || y >= p->row_y + p->tile_h) return -1;
    if (x < p->row_x) return -1;
    int k = (x - p->row_x) / p->tile_w;
    if (k < 0 || k >= p->fit || p->first + k >= p->n) return -1;
    return p->first + k;
}

/* ---- icons ------------------------------------------------------------------ */

static void icon_power(struct gfx *g, int cx, int cy, int size)
{
    uint32_t c = col(g, C_GLYPH);
    int ro = size * 30 / 100, th = size / 14 > 2 ? size / 14 : 2;
    gfx_ring(g, cx, cy + th, ro, ro - th, c, 2);
    gfx_fill(g, cx - th / 2, cy - ro - th, th, ro + th, c);
}

static void icon_restart(struct gfx *g, int cx, int cy, int size)
{
    uint32_t c = col(g, C_GLYPH);
    int ro = size * 30 / 100, th = size / 14 > 2 ? size / 14 : 2;
    gfx_ring(g, cx, cy, ro, ro - th, c, 1);
    /* arrow head at the open end, pointing along the ring */
    int mid = ro - th / 2, t = th * 2;
    for (int j = -t; j <= t; j++) {
        int len = (t - (j < 0 ? -j : j)) * 2;
        gfx_fill(g, cx, cy - mid + j, len, 1, c);
    }
}

static void draw_icon(struct picker *p, int kind, int x, int y, int size)
{
    struct gfx *g = p->g;
    int cx = x + size / 2, cy = y + size / 2;
    switch (kind) {
    case PICK_ICON_TERMINAL:
        gfx_blit(g, gfx_icon_terminal, GFX_ICON_W, GFX_ICON_H, x, y, size, size, 255);
        break;
    case PICK_ICON_RESTART: icon_restart(g, cx, cy, size); break;
    case PICK_ICON_POWER:   icon_power(g, cx, cy, size);   break;
    default:
        gfx_blit(g, gfx_icon_disk, GFX_ICON_W, GFX_ICON_H, x, y, size, size, 255);
        break;
    }
}

/* A solid triangle: tip at (cx - dir * s, cy), flat side at cx. */
static void arrow(struct gfx *g, int cx, int cy, int s, int dir, uint32_t px)
{
    for (int j = -s; j <= s; j++) {
        int a = j < 0 ? -j : j, len = s - a + 1;
        gfx_fill(g, dir < 0 ? cx - s + a : cx, cy + j, len, 1, px);
    }
}

void picker_draw_row(struct picker *p)
{
    struct gfx *g = p->g;
    bg_rect(p, p->band_y, p->band_y + p->band_h);

    for (int k = 0; k < p->fit && p->first + k < p->n; k++) {
        int i = p->first + k, selected = (i == p->sel);
        int tx = p->row_x + k * p->tile_w, ty = p->row_y;
        if (selected)
            gfx_blend_rect(g, tx + 2, ty, p->tile_w - 4, p->tile_h, p->pad, 255, 255, 255, 26);
        draw_icon(p, p->items[i].icon, tx + (p->tile_w - p->icon) / 2, ty + p->pad, p->icon);

        char buf[LABEL_MAX + 1];
        label_text(p->items[i].label, buf);
        gfx_text(g, tx + (p->tile_w - gfx_text_width(p->f_label, buf)) / 2,
                 ty + p->pad + p->icon + p->pad, p->f_label, buf,
                 selected ? C_LABEL_SEL : C_LABEL);
    }

    /* scroll arrows when the row does not fit */
    int s = p->icon / 12 > 4 ? p->icon / 12 : 4, cy = p->row_y + p->tile_h / 2;
    if (p->first > 0)
        arrow(g, p->row_x - p->icon / 4, cy, s, -1, col(g, C_LABEL));
    if (p->first + p->fit < p->n)
        arrow(g, p->row_x + p->fit * p->tile_w + p->icon / 4, cy, s, 1, col(g, C_LABEL));
}

void picker_status(struct picker *p, const char *msg)
{
    struct gfx *g = p->g;
    int H = (int)g->height, fh = gfx_font_height(p->f_hint);
    int y = H - H / 8 - fh;
    bg_rect(p, y, y + fh + 2);
    if (!msg || !*msg) return;
    gfx_text(g, ((int)g->width - gfx_text_width(p->f_hint, msg)) / 2, y, p->f_hint, msg, C_STATUS);
}

void picker_draw_all(struct picker *p)
{
    struct gfx *g = p->g;
    int W = (int)g->width, H = (int)g->height;
    bg_rect(p, 0, H);

    gfx_text(g, (W - gfx_text_width(p->f_title, p->title)) / 2, H / 9, p->f_title, p->title, C_TITLE);
    picker_draw_row(p);

    if (*p->hint)
        gfx_text(g, (W - gfx_text_width(p->f_hint, p->hint)) / 2,
                 H - H / 14 - gfx_font_height(p->f_hint), p->f_hint, p->hint, C_HINT);
}
