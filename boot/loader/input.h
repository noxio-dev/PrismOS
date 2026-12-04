/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
#ifndef LOADER_INPUT_H
#define LOADER_INPUT_H

/*
 * The loader's unified input layer: keys, pointer moves, buttons and wheel
 * all surface as one event stream.  The platform backends provide the raw
 * pieces -- plat_key_poll() for keys, plat_mouse_poll() for pointer
 * packets -- and this file turns them into a small queue of events, with
 * the pointer kept as a position in console cells so a text menu (or the
 * graphical one of the planned loader rewrite) can just read it.
 *
 * console_getkey() is a client of this layer: it drains the pointer while
 * waiting for a key, so the i8042 queue never backs up behind pointer
 * bytes even in code that never looks at the mouse.
 */

/* event types */
enum {
    INPUT_KEY = 1,      /* a key: ev.key (ASCII, or KEY_UP ... KEY_F1+11) */
    INPUT_MOVE,         /* pointer moved to (ev.x, ev.y) */
    INPUT_DOWN,         /* button pressed: ev.button */
    INPUT_UP,           /* button released: ev.button */
    INPUT_WHEEL,        /* wheel step: ev.wheel (+1 up, -1 down) */
};

/* pointer buttons, PS/2 bit order (bit0 left, bit1 right, bit2 middle) */
#define INPUT_BTN_L 1
#define INPUT_BTN_R 2
#define INPUT_BTN_M 4

/* keyboard modifiers (plat_key_mods()) */
#define INPUT_MOD_SHIFT 1
#define INPUT_MOD_CTRL  2
#define INPUT_MOD_ALT   4

struct input_event {
    int type;
    int key;        /* INPUT_KEY */
    int mods;       /* INPUT_KEY: INPUT_MOD_* mask */
    int x, y;       /* INPUT_MOVE / INPUT_DOWN / INPUT_UP / INPUT_WHEEL:
                       console cell, 0-based, origin top-left */
    int buttons;    /* INPUT_BTN_* mask after the event */
    int button;     /* INPUT_DOWN / INPUT_UP: which button changed */
    int wheel;      /* INPUT_WHEEL: -1 or +1 */
};

/* Wait for the next event; 0 on timeout (timeout_ms < 0 waits forever). */
int input_getevent(struct input_event *ev, int timeout_ms);

/* Wait for the next key only; pointer events update the pointer state and
 * are consumed.  Returns the key code, or -1 on timeout. */
int input_getkey(int timeout_ms);

/* Drain whatever is pending right now (no wait); pointer state and the
 * event queue are updated.  Cheap when nothing happened. */
void input_pump(void);

/* The pointer's instantaneous state; console cells, 0-based (or pixels,
 * see input_pointer_space). */
int  input_pointer_present(void);
void input_pointer_pos(int *x, int *y);
int  input_pointer_buttons(void);

/*
 * Where the pointer lives.  By default it moves over the console's cells
 * (8x16 pointer units to a cell).  The graphical loader screen asks for a
 * w x h pixel space instead: one pointer unit is one pixel, positions in
 * events are pixels, and the pointer starts at the centre.  (0, 0) goes back
 * to console cells, also centred.  Queued pointer events of the old space
 * are dropped, queued keys are kept.
 */
void input_pointer_space(int w, int h);

/* The keyboard modifiers as of the last poll. */
int input_key_mods(void);

#endif
