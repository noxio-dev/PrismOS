/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * The graphical boot picker: a row of big icons with a label under each, one
 * selected, on a plain background, in the spirit of OpenCore's picker.  Pure drawing and layout --
 * no firmware, no input, no allocation -- on top of gfx.h, so
 * tests/picker_host.c renders it on a plain memory buffer.  The event loop
 * (keys, pointer, autoboot countdown) lives in gfx_screen.c.
 */
#ifndef LOADER_PICKER_H
#define LOADER_PICKER_H

#include "gfx.h"

enum {
    PICK_ICON_DISK = 0,     /* a bootable system: the PrismOS disk */
    PICK_ICON_TERMINAL,     /* loader prompt / shell */
    PICK_ICON_RESTART,
    PICK_ICON_POWER,
};

#define PICKER_MAX_ITEMS 16

struct picker_item {
    const char *label;
    int icon;               /* PICK_ICON_* */
};

struct picker {
    struct gfx *g;
    struct picker_item items[PICKER_MAX_ITEMS];
    int n;
    int sel;                /* selected item */
    int first;              /* first item shown (the row scrolls) */
    int fit;                /* items that fit on the screen */
    const char *title;
    const char *hint;       /* footer line, "" for none */

    /* layout, computed by picker_init() from the screen size */
    int f_label, f_hint, f_title;   /* font sizes (gfx_font_px() indexes) */
    int pad;                /* spacing unit, pixels */
    int icon;               /* icon size, pixels */
    int tile_w, tile_h;
    int row_x, row_y;       /* top-left of the first tile */
    int band_y, band_h;     /* the strip picker_draw_row() repaints */
};

/* Lay the picker out for g.  At most PICKER_MAX_ITEMS items are kept. */
void picker_init(struct picker *p, struct gfx *g, const struct picker_item *items,
                 int n, int sel, const char *title, const char *hint);

/* Everything: background, title, row, footer. */
void picker_draw_all(struct picker *p);

/* Only the strip with the icons (cheap enough to redo on every change). */
void picker_draw_row(struct picker *p);

/* The status line under the row ("Booting in 5 s"), "" clears it. */
void picker_status(struct picker *p, const char *msg);

/* Select item i (clamped); scrolls the row to keep it visible.  Returns 1
 * when the selection or the scroll changed, so the caller redraws. */
int  picker_select(struct picker *p, int i);

/* The item under pixel (x, y), or -1. */
int  picker_hit(const struct picker *p, int x, int y);

#endif
