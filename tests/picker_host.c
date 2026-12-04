/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Host-side tests of the loader's graphical picker (no QEMU needed): picker.c
 * and gfx.c are drawn on a plain memory buffer, under ASan + UBSan.  With
 * PICKER_PPM_DIR set, the screens are also written there as .ppm files, to
 * look at.
 *
 *   make pickertest
 */
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static int failures, checks;
#define CHECK(c) do { checks++; if (!(c)) { failures++; \
    printf("  FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); } } while (0)

#include "gfx.c"
#include "picker.c"

static const struct picker_item items[] = {
    { "PrismOS", PICK_ICON_DISK },
    { "PrismOS (verbose)", PICK_ICON_DISK },
    { "Single user", PICK_ICON_DISK },
    { "Loader prompt", PICK_ICON_TERMINAL },
    { "Restart", PICK_ICON_RESTART },
    { "Shutdown", PICK_ICON_POWER },
};

static void dump(const char *name, struct gfx *g)
{
    const char *dir = getenv("PICKER_PPM_DIR");
    if (!dir) return;
    char path[512];
    snprintf(path, sizeof path, "%s/%s.ppm", dir, name);
    FILE *f = fopen(path, "wb");
    if (!f) return;
    fprintf(f, "P6\n%u %u\n255\n", g->width, g->height);
    for (uint32_t y = 0; y < g->height; y++)
        for (uint32_t x = 0; x < g->width; x++) {
            uint32_t px = *(uint32_t *)(g->base + (size_t)y * g->pitch + x * 4);
            fputc((int)chan_get(px, g->rs, g->rb), f);
            fputc((int)chan_get(px, g->gs, g->gb), f);
            fputc((int)chan_get(px, g->bs, g->bb), f);
        }
    fclose(f);
}

static void screen(const char *name, uint32_t w, uint32_t h, int n, int sel, int bgr)
{
    uint8_t *mem = calloc(1, (size_t)w * h * 4);
    struct prism_framebuffer fb = { 0 };
    struct gfx g;
    struct picker p;
    fb.addr = (uintptr_t)mem; fb.width = w; fb.height = h; fb.pitch = w * 4; fb.bpp = 32;
    fb.red_bits = fb.green_bits = fb.blue_bits = 8;
    fb.red_shift = bgr ? 0 : 16; fb.green_shift = 8; fb.blue_shift = bgr ? 16 : 0;
    CHECK(gfx_init(&g, &fb) == 0);

    picker_init(&p, &g, items, n, sel, "Welcome to PrismOS",
                "Left/Right select    Enter boot    Esc text menu");
    CHECK(p.sel >= 0 && p.sel < (n ? n : 1));
    CHECK(p.sel >= p.first && p.sel < p.first + p.fit);
    picker_draw_all(&p);
    picker_status(&p, "Autoboot in 5 s - any key stops it");
    gfx_cursor_move(&g, (int)w / 2 + 40, (int)h / 2 + 90);
    dump(name, &g);

    /* every visible tile is found by its own centre, nothing outside is */
    for (int k = 0; k < p.fit && p.first + k < p.n; k++)
        CHECK(picker_hit(&p, p.row_x + k * p.tile_w + p.tile_w / 2,
                         p.row_y + p.tile_h / 2) == p.first + k);
    CHECK(picker_hit(&p, 0, 0) == -1);
    CHECK(picker_hit(&p, (int)w - 1, (int)h - 1) == -1);
    free(mem);
}

int main(void)
{
    printf("picker: layouts\n");
    screen("1920x1080", 1920, 1080, 6, 0, 0);
    screen("1280x720", 1280, 720, 6, 2, 1);
    screen("1024x768", 1024, 768, 6, 5, 0);
    screen("640x480", 640, 480, 6, 5, 0);
    screen("one", 800, 600, 1, 0, 0);
    screen("none", 800, 600, 0, 0, 0);

    printf("picker: selection and scrolling\n");
    {
        uint8_t *mem = calloc(1, 640 * 480 * 4);
        struct prism_framebuffer fb = { 0 };
        struct gfx g; struct picker p;
        fb.addr = (uintptr_t)mem; fb.width = 640; fb.height = 480; fb.pitch = 2560; fb.bpp = 32;
        fb.red_bits = fb.green_bits = fb.blue_bits = 8;
        fb.red_shift = 16; fb.green_shift = 8; fb.blue_shift = 0;
        gfx_init(&g, &fb);
        picker_init(&p, &g, items, 6, 0, "t", "");
        CHECK(p.fit < 6);                           /* 640 wide: the row scrolls */
        CHECK(picker_select(&p, 0) == 0);           /* same item: no change */
        CHECK(picker_select(&p, 1) == 1);
        picker_select(&p, 5);
        CHECK(p.sel == 5 && p.first == 6 - p.fit);
        picker_select(&p, 99);                      /* clamped */
        CHECK(p.sel == 5);
        picker_select(&p, -4);
        CHECK(p.sel == 0 && p.first == 0);
        picker_draw_all(&p);
        free(mem);
    }

    printf("\n%d checks, %d failed\n", checks, failures);
    return failures ? 1 : 0;
}
