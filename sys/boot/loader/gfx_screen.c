/*
 * The graphical loader screen: the boot picker, OpenCore style.
 *
 * The display comes from the boot KMS (kms.h): the same policy that picks the
 * kernel's mode (kms_resolution, kms_max, kms_edid...) picks this one, and the
 * platform backend sets it right away instead of at the point of no return.
 * The drawing and layout are picker.c's; this file is the event loop: keys,
 * the pointer (the unified input layer, switched to a pixel space) and the
 * autoboot countdown.
 *
 * Esc leaves: the console goes back to text and the caller carries on with
 * the text menu, so the machine stays bootable whatever happens here.
 */
#include <stdio.h>
#include <string.h>
#include "platform.h"
#include "input.h"
#include "kms.h"
#include "picker.h"

static struct gfx screen;

int gfx_screen_run(const struct picker_item *items, int n, int def, int timeout_s,
                   const char *title)
{
    struct kms_view v;
    struct kms_policy used;
    struct prism_framebuffer fb;
    int order[KMS_MAX_TRIES];

    if (n <= 0) return -2;
    if (kms_view_get(&v, 1) < 0) {
        printf("gfx: no display found, using the text menu\n");
        return -2;
    }
    int cnt = kms_plan(&v, NULL, order, KMS_MAX_TRIES, &used);
    if (cnt <= 0) {
        printf("gfx: kms_resolution gives no graphics mode, using the text menu\n");
        return -2;
    }

    /* said before the switch: the screen is about to leave text mode, but a
     * serial console keeps the line */
    int pointer = input_pointer_present();
    printf("gfx: boot picker (%s pointer), Esc for the text menu\n",
           pointer ? plat_mouse_kind() : "no");
    { const char *d = env_get("loader_gfx_debug"); if (d && !strcmp(d, "YES")) printf("gfx: debug marks on\n"); }

    if (plat_gfx_enter(v.pr, order, cnt, &fb) < 0) {
        printf("gfx: no graphics mode would set, using the text menu\n");
        return -2;
    }
    if (gfx_init(&screen, &fb) < 0) {
        plat_gfx_leave();
        printf("gfx: framebuffer not usable (%ux%u, %u bpp), using the text menu\n",
               fb.width, fb.height, fb.bpp);
        return -2;
    }

    static struct picker pk;
    picker_init(&pk, &screen, items, n, def, title, NULL);
    picker_draw_all(&pk);

    if (pointer) {
        input_pointer_space((int)screen.width, (int)screen.height);
        int x, y;
        input_pointer_pos(&x, &y);
        gfx_cursor_move(&screen, x, y);
    }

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

    uint64_t deadline = timeout_s > 0 ? plat_ms() + (uint64_t)timeout_s * 1000 : 0;
    int left = -1, result = -1;             /* seconds shown; what to return */

    for (;;) {
        if (deadline) {
            uint64_t now = plat_ms();
            if (now >= deadline) { result = pk.sel; break; }
            int s = (int)((deadline - now + 999) / 1000);
            if (s != left) {
                char msg[64];
                snprintf(msg, sizeof msg, "Autoboot in %d s - any key stops it", s);
                picker_status(&pk, msg);
                left = s;
            }
        }

        struct input_event ev;
        if (!input_getevent(&ev, (deadline || debug) ? 200 : -1)) {
            if (debug) gfx_fill(&screen, 4, 4, 16, 16, (beat++ & 1) ? c_on : c_off);
            continue;
        }
        if (debug) {
            gfx_fill(&screen, (int)(all++ % screen.width), 24, 1, 8, c_all);
            if (ev.type == INPUT_MOVE) gfx_fill(&screen, (int)(moves++ % screen.width), 36, 1, 8, c_mv);
        }
        if (deadline) {                     /* a human is here: stop the countdown */
            deadline = 0;
            picker_status(&pk, "");
        }

        int changed = 0;
        if (ev.type == INPUT_MOVE) {
            int hit = picker_hit(&pk, ev.x, ev.y);
            if (hit >= 0) changed = picker_select(&pk, hit);
        } else if (ev.type == INPUT_DOWN && ev.button == INPUT_BTN_L) {
            int hit = picker_hit(&pk, ev.x, ev.y);
            if (hit >= 0) { picker_select(&pk, hit); result = hit; break; }
        } else if (ev.type == INPUT_WHEEL) {
            changed = picker_select(&pk, pk.sel - ev.wheel);
        } else if (ev.type == INPUT_KEY) {
            if (ev.key == 27) break;
            else if (ev.key == '\r' || ev.key == '\n') { result = pk.sel; break; }
            else if (ev.key == KEY_LEFT || ev.key == KEY_UP) changed = picker_select(&pk, pk.sel - 1);
            else if (ev.key == KEY_RIGHT || ev.key == KEY_DOWN) changed = picker_select(&pk, pk.sel + 1);
            else if (ev.key == KEY_HOME) changed = picker_select(&pk, 0);
            else if (ev.key == KEY_END) changed = picker_select(&pk, pk.n - 1);
            else if (ev.key >= '1' && ev.key <= '9' && ev.key - '1' < pk.n) { result = ev.key - '1'; break; }
        }
        if (changed) picker_draw_row(&pk);
        /* the pointer sprite survives a redraw (every primitive keeps it
         * coherent), but a move event is also what moves it */
        if (pointer && ev.type == INPUT_MOVE) gfx_cursor_move(&screen, ev.x, ev.y);
    }

    gfx_cursor_hide(&screen);
    if (pointer) input_pointer_space(0, 0);
    plat_gfx_leave();
    return result;
}
