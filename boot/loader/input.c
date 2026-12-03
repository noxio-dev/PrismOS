/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * The unified input layer (see input.h).  The platform backends hand over
 * raw pieces -- one key at a time, one pointer packet at a time -- and
 * this file owns everything above them: the pointer position in console
 * cells (moves are relative on the wire, so they are accumulated and
 * clamped), the button edges (a PS/2 packet reports the button state, the
 * menu wants down/up), and a small queue so a burst of pointer packets
 * cannot bury a key.
 */
#include <string.h>
#include "platform.h"
#include "input.h"

/* ---- pointer state ----------------------------------------------------- */

static struct {
    int present;
    int x, y;               /* console cells, 0-based, origin top-left */
    int buttons;            /* INPUT_BTN_* mask */
    int acc_x, acc_y;       /* pointer units carried over between cells */
} ptr;

/*
 * Pointer units (mickeys) per console cell.  A PS/2 count is roughly one
 * pixel and a text cell is 8x16 pixels, so one hand movement the width of
 * a character moves the pointer a character -- the pointer feels like it
 * does in a graphical OS, not like a fast racing dot.
 */
#define PTR_SENS_X 8
#define PTR_SENS_Y 16

/* ---- event queue ------------------------------------------------------- */

enum { RING_SIZE = 32 };

static struct input_event ring[RING_SIZE];
static unsigned ring_head, ring_count;
static unsigned dropped_moves;        /* diagnostics only */

static void push(const struct input_event *ev)
{
    if (ring_count == RING_SIZE) {
        /* a full queue means nobody is draining it: moves may be lost
         * (the position state still stays right), key and button presses
         * are never dropped on their own -- something is evicted. */
        if (ev->type == INPUT_MOVE) { dropped_moves++; return; }
        ring_head = (ring_head + 1) % RING_SIZE;
        ring_count--;
    }
    ring[(ring_head + ring_count) % RING_SIZE] = *ev;
    ring_count++;
}

static void pop(struct input_event *ev)
{
    *ev = ring[ring_head];
    ring_head = (ring_head + 1) % RING_SIZE;
    ring_count--;
}

/* ---- one pointer packet -> state updates + events ----------------------- */

static void pointer_packet(int dx, int dy, int wheel, int buttons)
{
    struct input_event ev;
    int rows, cols, nx, ny, chg, b;

    if (wheel) {                     /* wheel: one menu step per click */
        memset(&ev, 0, sizeof ev);
        ev.type = INPUT_WHEEL;
        ev.wheel = wheel > 0 ? 1 : -1;
        ev.x = ptr.x; ev.y = ptr.y; ev.buttons = ptr.buttons;
        push(&ev);
    }

    /* move: accumulate the leftover units so slow drags are not lost.
     * A push against a screen edge drains the accumulator, so a long
     * slide along the border does not have to be walked back before the
     * pointer leaves it the other way. */
    console_size(&rows, &cols);
    ptr.acc_x += dx; ptr.acc_y += dy;
    if (ptr.x <= 0 && ptr.acc_x < 0) ptr.acc_x = 0;
    if (ptr.x >= cols - 1 && ptr.acc_x > 0) ptr.acc_x = 0;
    if (ptr.y <= 0 && ptr.acc_y < 0) ptr.acc_y = 0;
    if (ptr.y >= rows - 1 && ptr.acc_y > 0) ptr.acc_y = 0;
    nx = ptr.x + ptr.acc_x / PTR_SENS_X;
    ny = ptr.y + ptr.acc_y / PTR_SENS_Y;
    if (nx < 0) nx = 0;
    if (nx > cols - 1) nx = cols - 1;
    if (ny < 0) ny = 0;
    if (ny > rows - 1) ny = rows - 1;
    ptr.acc_x -= (nx - ptr.x) * PTR_SENS_X;
    ptr.acc_y -= (ny - ptr.y) * PTR_SENS_Y;
    if (nx != ptr.x || ny != ptr.y) {
        ptr.x = nx; ptr.y = ny;
        memset(&ev, 0, sizeof ev);
        ev.type = INPUT_MOVE;
        ev.x = nx; ev.y = ny; ev.buttons = ptr.buttons;
        push(&ev);
    }

    /* buttons: the packet holds the state, the edges are what is wanted */
    chg = buttons ^ ptr.buttons;
    ptr.buttons = buttons;
    for (b = INPUT_BTN_L; b <= INPUT_BTN_M; b <<= 1) {
        if (!(chg & b)) continue;
        memset(&ev, 0, sizeof ev);
        ev.type = (buttons & b) ? INPUT_DOWN : INPUT_UP;
        ev.button = b;
        ev.x = ptr.x; ev.y = ptr.y; ev.buttons = ptr.buttons;
        push(&ev);
    }
}

/* ---- the pump ----------------------------------------------------------- */

void input_pump(void)
{
    for (;;) {
        int k = plat_key_poll();
        if (k) {
            struct input_event ev;
            memset(&ev, 0, sizeof ev);
            ev.type = INPUT_KEY;
            ev.key = k;
            ev.mods = plat_key_mods();
            push(&ev);
            continue;
        }
        int dx, dy, wheel, buttons;
        if (plat_mouse_poll(&dx, &dy, &wheel, &buttons)) {
            pointer_packet(dx, dy, wheel, buttons);
            continue;
        }
        break;
    }
}

/* ---- the waiting API ------------------------------------------------------ */

int input_getevent(struct input_event *ev, int timeout_ms)
{
    uint64_t start = plat_ms();
    for (;;) {
        input_pump();
        if (ring_count) { pop(ev); return 1; }
        if (timeout_ms >= 0 && plat_ms() - start >= (uint64_t)timeout_ms) return 0;
        plat_idle();
    }
}

int input_getkey(int timeout_ms)
{
    uint64_t start = plat_ms();
    for (;;) {
        struct input_event ev;
        input_pump();
        while (ring_count) {
            pop(&ev);
            if (ev.type == INPUT_KEY) return ev.key;
            /* pointer events: consumed, but the state stays current */
        }
        if (timeout_ms >= 0 && plat_ms() - start >= (uint64_t)timeout_ms) return -1;
        plat_idle();
    }
}

/* ---- state --------------------------------------------------------------- */

void input_init(void)
{
    int rows, cols;
    console_size(&rows, &cols);
    ptr.present = plat_mouse_present();
    ptr.x = cols / 2;
    ptr.y = rows / 2;
    ptr.buttons = 0;
    ptr.acc_x = ptr.acc_y = 0;
    ring_head = ring_count = dropped_moves = 0;
}

int input_pointer_present(void) { return ptr.present; }

void input_pointer_pos(int *x, int *y) { *x = ptr.x; *y = ptr.y; }

int input_pointer_buttons(void) { return ptr.buttons; }

int input_key_mods(void) { return plat_key_mods(); }
