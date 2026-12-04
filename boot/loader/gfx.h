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

/* The biggest pointer sprite the saved-pixels buffer holds (the Breeze
 * cursor goes up to 48 px). */
#define GFX_CUR_MAX 48

struct gfx {
    uint8_t *base;                      /* framebuffer, top-left pixel */
    uint32_t width, height;             /* pixels */
    uint32_t pitch;                     /* bytes per scan line */
    uint8_t  rs, gs, bs;                /* channel shifts */
    uint8_t  rb, gb, bb;                /* channel widths, 1..8 */

    const uint32_t *cur_img;            /* the sprite, 0xAARRGGBB straight alpha */
    int      cur_w, cur_h;              /* its size */
    int      cur_hx, cur_hy;            /* its hot spot, inside the sprite */
    int      cur_visible;               /* the pointer is on the screen */
    int      cur_x, cur_y;              /* where the hot spot is */
    uint32_t under[GFX_CUR_MAX * GFX_CUR_MAX];   /* what it covers (on-screen pixels only) */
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

/* Use another pointer sprite (gfx_init picks the Breeze cursor, in the size
 * that suits the screen).  w and h must be 1..GFX_CUR_MAX and the hot spot
 * inside; anything else is ignored.  Keeps the pointer where it is. */
void     gfx_cursor_set(struct gfx *g, const uint32_t *img, int w, int h, int hx, int hy);

/* Show the pointer with its hot spot at (x, y), or move it there.  Positions
 * off the screen are fine, the sprite is clipped. */
void     gfx_cursor_move(struct gfx *g, int x, int y);
void     gfx_cursor_hide(struct gfx *g);

/* ---- drawing used by the picker (picker.c) -------------------------------- */

/* Blend (r, g, b) over a rectangle with alpha 0..255, clipped.  A rounded
 * corner of radius r_px is cut when r_px > 0. */
void     gfx_blend_rect(struct gfx *g, int x, int y, int w, int h, int r_px,
                        uint8_t r, uint8_t gr, uint8_t b, uint8_t alpha);

/* A ring (outer radius ro, inner ri) centred on (cx, cy).  gap 1 leaves the
 * upper-right wedge open (a "restart" symbol), gap 2 the top one ("power"). */
void     gfx_ring(struct gfx *g, int cx, int cy, int ro, int ri, uint32_t px, int gap);

/* Draw a 0xAARRGGBB (straight alpha) image sw x sh scaled to dw x dh with
 * bilinear sampling, alpha-blended over what is there.  `fade` (0..255)
 * scales the image's own alpha.  Clipped to the screen. */
void     gfx_blit(struct gfx *g, const uint32_t *src, int sw, int sh,
                  int dx, int dy, int dw, int dh, int fade);

/* Text in the built-in font (Inter, antialiased, ASCII 32..126, anything else
 * is a '?').  `font` is an index into the sizes the font was made at:
 * gfx_font_px() says how big each is, 0 .. GFX_FONT_COUNT-1, small to large.
 * (x, y) is the top left of the line box, gfx_font_height() tall.  rgb is
 * 0xRRGGBB; no background is painted, the glyphs are blended over it. */
int      gfx_font_count(void);
int      gfx_font_px(int font);
int      gfx_font_height(int font);
int      gfx_text_width(int font, const char *s);
void     gfx_text(struct gfx *g, int x, int y, int font, const char *s, uint32_t rgb);

#endif
