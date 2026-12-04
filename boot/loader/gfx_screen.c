/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * The graphical loader screen -- for now just a pointer on a framebuffer.
 *
 * The display comes from the boot KMS (kms.h): the same policy that picks the
 * kernel's mode (kms_resolution, kms_max, kms_edid...) picks this one, and the
 * platform backend sets it right away instead of at the point of no return.
 * The pointer is the unified input layer's, switched to a pixel space.
 *
 * Esc leaves: the console goes back to text and the caller carries on with
 * the text menu, so the machine stays bootable while this screen grows into
 * the real thing.
 */
#include <stdio.h>
#include <string.h>
#include "platform.h"
#include "input.h"
#include "kms.h"
#include "gfx.h"

static struct gfx screen;

int gfx_screen_run(void)
{
    struct kms_view v;
    struct kms_policy used;
    struct prism_framebuffer fb;
    int order[KMS_MAX_TRIES];

    if (!input_pointer_present()) {
        printf("gfx: no pointer found, using the text menu\n");
        return 0;
    }
    if (kms_view_get(&v, 1) < 0) {
        printf("gfx: no display found, using the text menu\n");
        return 0;
    }
    int n = kms_plan(&v, NULL, order, KMS_MAX_TRIES, &used);
    if (n <= 0) {
        printf("gfx: kms_resolution gives no graphics mode, using the text menu\n");
        return 0;
    }

    /* said before the switch: the screen is about to leave text mode, but a
     * serial console keeps the line */
    printf("gfx: pointer screen (%s pointer), Esc for the text menu\n", plat_mouse_kind());
    { const char *d = env_get("loader_gfx_debug"); if (d && !strcmp(d, "YES")) printf("gfx: debug marks on\n"); }

    if (plat_gfx_enter(v.pr, order, n, &fb) < 0) {
        printf("gfx: no graphics mode would set, using the text menu\n");
        return 0;
    }
    if (gfx_init(&screen, &fb) < 0) {
        plat_gfx_leave();
        printf("gfx: framebuffer not usable (%ux%u, %u bpp), using the text menu\n",
               fb.width, fb.height, fb.bpp);
        return 0;
    }

    gfx_clear(&screen, gfx_rgb(&screen, 0x1D, 0x20, 0x2B));
    input_pointer_space((int)screen.width, (int)screen.height);
    int x, y;
    input_pointer_pos(&x, &y);
    gfx_cursor_move(&screen, x, y);

    /* loader_gfx_debug="YES": three marks tell what is wrong when the pointer
     * does not move --
     *   square, top left:  blinks every ~250 ms (the loop runs and drawing
     *                      reaches the screen)
     *   yellow bar:        grows one pixel per input event of any kind
     *   blue bar:          grows one pixel per pointer MOVE event
     * Pointer not moving and no blue: the firmware reports nothing; blue growing
     * but no pointer: the drawing. */
    const char *dbg = env_get("loader_gfx_debug");
    int debug = dbg && !strcmp(dbg, "YES");
    unsigned all = 0, moves = 0, beat = 0;
    uint32_t c_on = gfx_rgb(&screen, 0x40, 0xFF, 0x40), c_off = gfx_rgb(&screen, 0xFF, 0x30, 0x30);
    uint32_t c_all = gfx_rgb(&screen, 0xFF, 0xD0, 0x20), c_mv = gfx_rgb(&screen, 0x20, 0xC0, 0xFF);

    for (;;) {
        struct input_event ev;
        if (!input_getevent(&ev, debug ? 250 : -1)) {
            if (debug) gfx_fill(&screen, 4, 4, 16, 16, (beat++ & 1) ? c_on : c_off);
            continue;
        }
        if (debug) {
            gfx_fill(&screen, (int)(all++ % screen.width), 24, 1, 8, c_all);
            if (ev.type == INPUT_MOVE) gfx_fill(&screen, (int)(moves++ % screen.width), 36, 1, 8, c_mv);
        }
        if (ev.type == INPUT_MOVE) gfx_cursor_move(&screen, ev.x, ev.y);
        else if (ev.type == INPUT_KEY && ev.key == 27) break;
    }

    gfx_cursor_hide(&screen);
    input_pointer_space(0, 0);
    plat_gfx_leave();
    return 1;
}
