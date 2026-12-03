/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
#ifndef LOADER_PS2_H
#define LOADER_PS2_H

/*
 * PS/2 aux (mouse) on the i8042, polled -- BIOS loader only (see ps2.c).
 * The keyboard is deliberately NOT here: it stays the BIOS's (INT 16h,
 * USB legacy emulation included); only bytes the status register marks
 * as aux are ever consumed.
 */

/* Bring the aux port up (once, early): 0 when a mouse listens, -1 when
 * there is none -- in which case the controller is left as found. */
int  ps2_mouse_init(void);

int  ps2_mouse_present(void);

/* Consume one packet, when a full one is queued: dx/dy are pointer units
 * (mickeys) with y positive DOWN, wheel is +1/-1 steps (positive up),
 * buttons is the PS/2 mask (bit0 left, bit1 right, bit2 middle).
 * Returns 0 when nothing complete is pending. */
int  ps2_mouse_poll(int *dx, int *dy, int *wheel, int *buttons);

/* Stop the mouse from reporting (before handing the machine over). */
void ps2_mouse_quiet(void);

#endif
