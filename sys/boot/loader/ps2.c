/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * PS/2 aux (mouse) driver for the BIOS loader -- polled, no interrupts.
 *
 * The loader runs with interrupts off except while a BIOS call is being
 * made (boot1's thunk does `sti` around the INT), so mouse packets are
 * fished out of the i8042's output queue by hand.  The BIOS keeps the
 * keyboard: keys are never read here, only bytes the status register
 * marks as coming from the aux port -- INT 16h (and, behind it, the
 * "USB legacy support" SMM emulation) keeps working untouched.  A
 * keyboard byte sitting in front of pointer bytes is the BIOS's to
 * take; polling stops there and picks the packet up again after the
 * next BIOS call has let the IRQ1 handler run.
 *
 * The bring-up transposes the kernel's driver (sys/kern/src/hw/kbd.rs):
 * every access to 0x60/0x64 is paced (~50 us) and every wait is
 * bounded, because with USB legacy support the firmware's SMM handler
 * traps those ports and an un-paced polling loop livelocks the machine
 * into SMM; the controller config byte is re-read until two reads
 * agree; a mouse that never ACKs means there is none, and the aux port
 * is switched off again the way it was found.
 *
 * The device is switched to the ImPS/2 "wheel mouse" protocol (the magic
 * sample-rate knock: F3 C8, F3 64, F3 50) so the wheel byte arrives too;
 * a plain mouse answers id 0 and stays on 3-byte packets.  Decoding and
 * resync follow psmouse (and sys/kern/src/input/ps2.rs): bit 3 of byte 0
 * is always set, so a byte without it is packet junk to be skipped, and
 * the overflow bits discard a torn packet.
 */
#include "platform.h"
#include "ps2.h"

#define I8042_DATA     0x60
#define I8042_STATUS   0x64

#define ST_OBF  0x01            /* output buffer full: 0x60 holds a byte */
#define ST_IBF  0x02            /* input buffer full: the chip has not taken ours yet */
#define ST_AUXB 0x20            /* the byte in 0x60 came from the aux (mouse) port */

/* wait budgets, in paced polls of ~50 us (the kernel's figures) */
#define CTL_TIMEOUT  10000      /* ~500 ms: the controller replies */
#define ACK_TIMEOUT   4000      /* ~200 ms: the mouse ACKs a command */

static int mouse_present;
static int pkt_len = 3;
static uint8_t pkt[4];
static int pkt_n, pkt_stall;

static void pace(void)
{
    for (int i = 0; i < 50; i++) outb(0x80, 0);      /* ~1 us each: the POST port */
}

static int wait_set(uint8_t mask, uint32_t budget)
{
    for (uint32_t n = 0; n < budget; n++) {
        if (inb(I8042_STATUS) & mask) return 1;
        pace();
    }
    return 0;
}

static int wait_clear(uint8_t mask, uint32_t budget)
{
    for (uint32_t n = 0; n < budget; n++) {
        if (!(inb(I8042_STATUS) & mask)) return 1;
        pace();
    }
    return 0;
}

static void drain(void)
{
    for (int n = 0; n < 32; n++) {
        if (!(inb(I8042_STATUS) & ST_OBF)) break;
        pace();
        (void)inb(I8042_DATA);
    }
}

/* Read the controller config byte, re-reading until two consecutive
 * reads agree (a single read can come back corrupted behind the SMM
 * trap -- the kernel double-reads it for the same reason). */
static int read_config(uint8_t *cfg)
{
    uint8_t prev = 0;
    if (!wait_clear(ST_IBF, CTL_TIMEOUT)) return 0;
    outb(I8042_STATUS, 0x20);
    if (!wait_set(ST_OBF, CTL_TIMEOUT)) return 0;
    prev = inb(I8042_DATA);
    for (int i = 0; i < 10; i++) {
        uint8_t cur;
        if (!wait_clear(ST_IBF, CTL_TIMEOUT)) break;
        outb(I8042_STATUS, 0x20);
        if (!wait_set(ST_OBF, CTL_TIMEOUT)) break;
        cur = inb(I8042_DATA);
        if (cur == prev) break;
        pace();
        prev = cur;
    }
    *cfg = prev;
    return 1;
}

static int write_config(uint8_t cfg)
{
    if (!wait_clear(ST_IBF, CTL_TIMEOUT)) return 0;
    outb(I8042_STATUS, 0x60);
    if (!wait_clear(ST_IBF, CTL_TIMEOUT)) return 0;
    outb(I8042_DATA, cfg);
    return 1;
}

/* a no-parameter, no-reply controller command (0xA7, 0xA8) */
static void ctl_outb(uint8_t cmd)
{
    if (!wait_clear(ST_IBF, CTL_TIMEOUT)) return;
    outb(I8042_STATUS, cmd);
}

/* Wait for one byte from the aux port.  A keyboard byte waiting in
 * front is the BIOS's (INT 16h): it is never read here -- a couple of
 * BIOS calls are let run instead, so the IRQ1 handler can take it
 * away.  This is what makes sharing the chip with the BIOS safe. */
static int aux_read_byte(uint8_t *out)
{
    uint32_t n = 0;
    int idles = 0;
    while (n++ < ACK_TIMEOUT) {
        uint8_t st = inb(I8042_STATUS);
        if (st & ST_OBF) {
            if (st & ST_AUXB) {
                pace();
                *out = inb(I8042_DATA);
                return 1;
            }
            if (++idles > 4) return 0;      /* a stuck key byte: give up */
            plat_idle();                    /* let the BIOS take its byte */
            continue;
        }
        pace();
    }
    return 0;
}

/* Send one byte TO THE MOUSE and wait for its ACK (0xFA), tolerating
 * one resend request (0xFE) and BAT/echo noise, twice in all. */
static int aux_write(uint8_t b)
{
    for (int attempt = 0; attempt < 2; attempt++) {
        if (!wait_clear(ST_IBF, CTL_TIMEOUT)) return 0;
        outb(I8042_STATUS, 0xD4);           /* "the next byte is for the aux port" */
        if (!wait_clear(ST_IBF, CTL_TIMEOUT)) return 0;
        outb(I8042_DATA, b);
        for (int noise = 0; noise < 8; noise++) {
            uint8_t r;
            if (!aux_read_byte(&r)) return 0;
            if (r == 0xFA) return 1;        /* ACK */
            if (r == 0xFE) break;           /* resend: send the byte again */
            /* BAT ok (0xAA) / echo (0xEE) / leftovers: keep waiting */
        }
    }
    return 0;
}

int ps2_mouse_init(void)
{
    uint8_t cfg, id = 0, st;
    int heard = 0;

    /* presence: a floating bus reads 0xFF, no controller reads 0x00 */
    pace();
    st = inb(I8042_STATUS);
    pace();
    if (st == 0xFF || (st == 0x00 && inb(I8042_STATUS) == 0x00)) return -1;

drain();

    /* the controller config: the aux port on, its IRQ off (polled here,
     * nothing would answer IRQ12 in the loader) -- and every keyboard
     * bit left exactly the way the BIOS set it. */
    if (!read_config(&cfg)) return -1;
    ctl_outb(0xA7);                         /* aux port off while configuring */
    if (!write_config(cfg & (uint8_t)~0x22)) return -1;     /* 0x20 clock | 0x02 irq */
    ctl_outb(0xA8);                         /* aux port on */

    /* wake the mouse up: silence, defaults, then the ImPS/2 knock that
     * switches it to wheel mode (4-byte packets). */
    if (!aux_write(0xF5)) goto fail;        /* reporting off (whatever the firmware left) */
    heard = 1;
    if (!aux_write(0xF6)) goto fail;        /* defaults: sample 100, resolution 4, scale 1:1 */        /* defaults: sample 100, resolution 4, scale 1:1 */
    if (!aux_write(0xF3) || !aux_write(0xC8)) goto fail;
    if (!aux_write(0xF3) || !aux_write(0x64)) goto fail;
    if (!aux_write(0xF3) || !aux_write(0x50)) goto fail;
    if (!aux_write(0xF2)) goto fail;        /* read device id */
    if (!aux_read_byte(&id)) goto fail;
    pkt_len = (id == 3 || id == 4) ? 4 : 3; /* 3: ImPS/2 wheel mouse */
    if (!aux_write(0xF4)) goto fail;        /* reporting on */

    drain();
    mouse_present = 1;
    return 0;

fail:
    if (heard) (void)aux_write(0xF5);       /* best effort: back to silence */
    ctl_outb(0xA7);                         /* the aux port as it was found */
    return -1;
}

int ps2_mouse_present(void)
{
    return mouse_present;
}

void ps2_mouse_quiet(void)
{
    if (!mouse_present) return;
    (void)aux_write(0xF5);                 /* the kernel brings its own mouse */
}

int ps2_mouse_poll(int *dx, int *dy, int *wheel, int *buttons)
{
    if (!mouse_present) return 0;
    for (;;) {
        uint8_t st, b;
        pace();
        st = inb(I8042_STATUS);
        if (!(st & ST_OBF)) break;              /* nothing new */
        if (!(st & ST_AUXB)) break;             /* a keyboard byte: the BIOS's */
        pace();
        b = inb(I8042_DATA);
        if (pkt_n == 0 && !(b & 0x08)) continue;    /* out of sync: skip (psmouse) */
        pkt[pkt_n++] = b;
        if (pkt_n < pkt_len) { pkt_stall = 0; continue; }
        pkt_n = 0;
        if (pkt[0] & 0xC0) continue;            /* overflow: drop the packet */
        *dx = pkt[1] - ((pkt[0] << 4) & 0x100);
        *dy = pkt[2] - ((pkt[0] << 3) & 0x100);
        *dy = -*dy;                             /* wire: positive is up */
        if (pkt_len == 4) {
            int z = pkt[3] & 0x0F;
            if (z >= 8) z -= 16;
            *wheel = -z;                        /* wire: positive is toward the user */
        } else {
            *wheel = 0;
        }
        *buttons = pkt[0] & 7;
        return 1;
    }
    /* a packet stalled half-way through means a lost byte: drop it */
    if (pkt_n && ++pkt_stall > 10) { pkt_n = 0; pkt_stall = 0; }
    return 0;
}
