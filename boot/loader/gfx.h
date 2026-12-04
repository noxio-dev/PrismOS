/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * The loader's drawing layer: a 32 bpp linear framebuffer (the one the boot
 * KMS sets, see kms.h) with the few primitives the graphical loader screen
 * needs -- clipped rectangles and a software pointer.
 *
 * It is pure: no firmware, no allocation, no I/O.  The caller hands over the
 * framebuffer's address, so tests/gfx_host.c can run the very same code on a
 * plain memory buffer.
 *
 * The pointer is drawn straight onto the framebuffer, with the pixels under
 * it saved and put back when it moves (no back buffer: a 1920x1080 one would
 * be 8 MiB of the loader's heap for a 12x19 sprite).  Every primitive keeps
 * the pointer coherent: a fill that touches it hides it, fills, and shows it
 * again over the new pixels.
 */
#ifndef LOADER_GFX_H
#define LOADER_GFX_H

#include <stddef.h>
#include <stdint.h>
#include <prism/boot.h>

#define GFX_CUR_W 12
#define GFX_CUR_H 19

struct gfx {
    uint8_t *base;                      /* framebuffer, top-left pixel */
    uint32_t width, height;             /* pixels */
    uint32_t pitch;                     /* bytes per scan line */
    uint8_t  rs, gs, bs;                /* channel shifts */
    uint8_t  rb, gb, bb;                /* channel widths, 1..8 */

    int      cur_visible;               /* the pointer is on the screen */
    int      cur_x, cur_y;              /* its hot spot (top-left of the sprite) */
    uint32_t under[GFX_CUR_W * GFX_CUR_H];   /* what it covers (on-screen pixels only) */
};

/* 0, or -1 when fb is not something to draw on: no address, not 32 bpp,
 * a pitch shorter than a row, or a channel that is empty or wider than 8. */
int      gfx_init(struct gfx *g, const struct prism_framebuffer *fb);

/* A colour packed for this framebuffer. */
uint32_t gfx_rgb(const struct gfx *g, uint8_t r, uint8_t gr, uint8_t b);

/* Fill a rectangle, clipped to the screen. */
void     gfx_fill(struct gfx *g, int x, int y, int w, int h, uint32_t px);

/* Fill the whole screen.  The pointer ends up hidden: show it again with
 * gfx_cursor_move(). */
void     gfx_clear(struct gfx *g, uint32_t px);

/* Show the pointer at (x, y), or move it there.  Positions off the screen
 * are fine, the sprite is clipped. */
void     gfx_cursor_move(struct gfx *g, int x, int y);
void     gfx_cursor_hide(struct gfx *g);

#endif
