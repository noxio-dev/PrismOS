/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/*
 * Host-side tests of the loader's input layer (no QEMU needed).  It builds
 * boot/loader/input.c and boot/loader/ps2.c unchanged -- included right
 * here, with platform.h replaced by this harness (the port shims replace
 * the asm inb/outb, so a simulated i8042 sits behind ps2.c) -- and the
 * unified layer runs against a fake platform: scripted keys and pointer
 * packets, a clock that only advances in plat_idle().
 *
 * The test the whole design hangs on: a keyboard byte sitting in front of
 * pointer bytes is never read by the mouse driver (that byte is INT 16h's
 * to take) -- and pointer packets still get through once it is gone.
 *
 *   make inputtest
 */
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static int failures, checks;
#define CHECK(c) do { checks++; if (!(c)) { failures++; \
    printf("  FAIL %s:%d: %s\n", __FILE__, __LINE__, #c); } } while (0)
#define SECTION(n) printf("%s\n", n)

/* ---- a simulated i8042 + ImPS/2 mouse -------------------------------------------- */

enum { Q_MAX = 64 };
static struct { uint8_t byte; int aux; } q[Q_MAX];
static int qn;
static int kbd_reads;                     /* keyboard bytes taken off the queue */
static uint8_t ctrl_cfg = 0x41;           /* a plausible BIOS setup: IRQ1 + translation */
static int d4_pending, cfg_pending;
static int controller_alive = 1;

static struct {
    int present, reporting, wheel_mode;
    int rate_pending;
    int rates[16], rate_n;                  /* sample rates, in order */
    uint8_t log[32]; int log_n;           /* every byte the mouse received */
} mouse;

static void q_push(uint8_t b, int aux)
{
    if (qn < Q_MAX) { q[qn].byte = b; q[qn].aux = aux; qn++; }
}

static void sim_reset(void)
{
    qn = kbd_reads = d4_pending = cfg_pending = 0;
    ctrl_cfg = 0x41;
    controller_alive = 1;
    memset(&mouse, 0, sizeof mouse);
    mouse.present = 1;
}

/* INT 15h with interrupts on: the BIOS keyboard handler takes one keyboard
 * byte off the controller queue.  Pointer bytes are not its to take. */
static void sim_bios_takes_its_byte(void)
{
    if (qn > 0 && !q[0].aux) {
        memmove(q, q + 1, (--qn) * sizeof *q);
        kbd_reads++;
    }
}

static void mouse_ack(void) { q_push(0xFA, 1); }

static void mouse_write(uint8_t b)
{
    if (mouse.log_n < (int)sizeof mouse.log) mouse.log[mouse.log_n++] = b;
    if (mouse.rate_pending) {
        /* the byte after "set sample rate" (0xF3): the ImPS/2 knock ends
         * with the rates 200, 100, 80 -- that is what switches the device
         * to wheel mode (4-byte packets, id 3) */
        mouse.rate_pending = 0;
        if (mouse.rate_n < (int)(sizeof mouse.rates / sizeof *mouse.rates))
            mouse.rates[mouse.rate_n] = b;
        if (++mouse.rate_n >= 3) {
            int i = mouse.rate_n - 3;
            if (mouse.rates[i] == 200 && mouse.rates[i + 1] == 100
                && mouse.rates[i + 2] == 80)
                mouse.wheel_mode = 1;
        }
        mouse_ack();
        return;
    }
    switch (b) {
    case 0xF5: mouse.reporting = 0; mouse_ack(); break;
    case 0xF6: mouse_ack(); break;
    case 0xF4: mouse.reporting = 1; mouse_ack(); break;
    case 0xF3: mouse.rate_pending = 1; mouse_ack(); break;
    case 0xF2: mouse_ack(); q_push(mouse.wheel_mode ? 3 : 0, 1); break;
    default:
        mouse_ack();                      /* a real mouse ACKs everything */
    }
}

static uint8_t shim_in(uint16_t port)
{
    if (port == 0x64) {
        if (!controller_alive) return 0xFF;          /* floating bus */
        uint8_t st = 0x0C;                           /* power on + system flag */
        if (qn > 0) {
            st |= 0x01;
            if (q[0].aux) st |= 0x20;
        }
        return st;
    }
    if (qn > 0) {
        uint8_t b = q[0].byte;
        int aux = q[0].aux;
        memmove(q, q + 1, (--qn) * sizeof *q);
        if (!aux) kbd_reads++;
        return b;
    }
    return 0;
}

static void shim_out(uint16_t port, uint8_t v)
{
    if (port == 0x80) return;                       /* the pace writes */
    if (port == 0x64) {
        switch (v) {
        case 0x20: q_push(ctrl_cfg, 0); break;      /* config reply: not aux */
        case 0x60: cfg_pending = 1; break;
        case 0xA7: ctrl_cfg |= 0x20; break;
        case 0xA8: ctrl_cfg &= (uint8_t)~0x20; break;
        case 0xD4: d4_pending = 1; break;
        }
        return;
    }
    if (cfg_pending) { ctrl_cfg = v; cfg_pending = 0; return; }
    if (d4_pending) { d4_pending = 0; if (mouse.present) mouse_write(v); return; }
}

/* ---- this file IS platform.h for the code under test ---------------------------- */

#define LOADER_PLATFORM_H
#include "input.h"
#include "ps2.h"

static inline uint8_t inb(uint16_t p) { return shim_in(p); }
static inline void outb(uint16_t p, uint8_t v) { shim_out(p, v); }

uint64_t plat_ms(void);
void plat_idle(void);
int plat_key_poll(void);
int plat_key_mods(void);
int plat_mouse_present(void);
int plat_mouse_poll(int *dx, int *dy, int *wheel, int *buttons);
void console_size(int *rows, int *cols);

#include "input.c"
#include "ps2.c"

/* ---- the fake platform --------------------------------------------------------- */

static uint64_t now_ms;
static int con_rows = 25, con_cols = 80;

static int key_queue[16], key_n;          /* script: keys plat_key_poll hands out */
static int mock_mods;

/* scripted pointer packets for the input-layer tests */
static struct { int dx, dy, wheel, buttons; } feed[256];
static int feed_n, feed_head;
static int use_ps2;                       /* or: packets come from ps2.c above */

uint64_t plat_ms(void) { return now_ms; }

void plat_idle(void)
{
    now_ms += 2;                          /* the loader's idle wait is ~2 ms */
    sim_bios_takes_its_byte();            /* INT 15h with sti: the IRQ1 handler */
}

int plat_key_poll(void)
{
    if (!key_n) return 0;
    int k = key_queue[0];
    memmove(key_queue, key_queue + 1, (--key_n) * sizeof *key_queue);
    return k;
}

int plat_key_mods(void) { return mock_mods; }

int plat_mouse_present(void)
{
    return use_ps2 ? ps2_mouse_present() : feed_n > 0;
}

int plat_mouse_poll(int *dx, int *dy, int *wheel, int *buttons)
{
    if (use_ps2) return ps2_mouse_poll(dx, dy, wheel, buttons);
    if (feed_head >= feed_n) return 0;
    *dx = feed[feed_head].dx; *dy = feed[feed_head].dy;
    *wheel = feed[feed_head].wheel; *buttons = feed[feed_head].buttons;
    feed_head++;
    return 1;
}

void console_size(int *rows, int *cols) { *rows = con_rows; *cols = con_cols; }

/* inject one mouse packet, input convention (dx right, dy down, wheel up).
 * The wire counts +Y as up and the wheel's positive nibble as down. */
static void sim_mouse_packet(int dx, int dy, int wheel, int buttons)
{
    int wy = -dy;
    q_push((uint8_t)(0x08 | (buttons & 7)
                     | ((dx < 0) << 4) | ((wy < 0) << 5)), 1);
    q_push((uint8_t)dx, 1);
    q_push((uint8_t)wy, 1);
    if (wheel || mouse.wheel_mode) {
        int z = wheel > 0 ? 16 - wheel : -wheel;
        q_push((uint8_t)z, 1);
    }
}

/* ---- input-layer helpers ------------------------------------------------------- */

static struct input_event evbuf[64];
static int evn;

static void pump_all(void)
{
    struct input_event ev;
    input_pump();
    while (evn < (int)(sizeof evbuf / sizeof *evbuf) && input_getevent(&ev, 0))
        evbuf[evn++] = ev;
}

static void feed_packet(int dx, int dy, int wheel, int buttons)
{
    feed[feed_n].dx = dx; feed[feed_n].dy = dy;
    feed[feed_n].wheel = wheel; feed[feed_n].buttons = buttons;
    feed_n++;
}

/* ---- tests ---------------------------------------------------------------------- */

static void test_ps2_bringup(void)
{
    SECTION("ps2: bring-up");

    /* no controller at all */
    sim_reset();
    controller_alive = 0;
    CHECK(ps2_mouse_init() == -1);
    CHECK(!ps2_mouse_present());

    /* controller, but no mouse behind the aux port: fail, and leave the
     * keyboard side of the config byte exactly as the BIOS set it */
    sim_reset();
    mouse.present = 0;
    CHECK(ps2_mouse_init() == -1);
    CHECK(!ps2_mouse_present());
    CHECK((ctrl_cfg & 0x51) == (0x41 & 0x51));     /* IRQ1, kbd enabled, translation */

    /* an ImPS/2 mouse: full knock, wheel mode, reporting on */
    sim_reset();
    CHECK(ps2_mouse_init() == 0);
    CHECK(ps2_mouse_present());
    CHECK(mouse.wheel_mode);                       /* 200, 100, 80 knocked in */
    CHECK(mouse.reporting);                        /* F4 */
    static const uint8_t want[] = { 0xF5, 0xF6, 0xF3, 200, 0xF3, 100, 0xF3, 80, 0xF2, 0xF4 };
    CHECK(mouse.log_n == (int)sizeof want);
    CHECK(!memcmp(mouse.log, want, sizeof want));
    /* the aux port is on, its IRQ stays off, the keyboard bits untouched */
    CHECK(!(ctrl_cfg & 0x20));
    CHECK(!(ctrl_cfg & 0x02));
    CHECK((ctrl_cfg & 0x51) == (0x41 & 0x51));
}

static void test_ps2_packets(void)
{
    int dx, dy, wheel, buttons;

    SECTION("ps2: packets and decoding");
    sim_reset();
    CHECK(ps2_mouse_init() == 0);

    /* right and down, both buttons; the wire counts +Y as up */
    sim_mouse_packet(32, 16, 0, INPUT_BTN_L | INPUT_BTN_R);
    dx = dy = wheel = buttons = -1;
    CHECK(ps2_mouse_poll(&dx, &dy, &wheel, &buttons) == 1);
    CHECK(dx == 32);
    CHECK(dy == 16);                                /* input counts down */
    CHECK(wheel == 0);
    CHECK(buttons == (INPUT_BTN_L | INPUT_BTN_R));

    /* the wheel: byte 3 low nibble, two's complement, positive is up */
    sim_mouse_packet(0, 0, -1, 0);
    CHECK(ps2_mouse_poll(&dx, &dy, &wheel, &buttons) == 1);
    CHECK(wheel == -1);
    sim_mouse_packet(0, 0, 1, 0);
    CHECK(ps2_mouse_poll(&dx, &dy, &wheel, &buttons) == 1);
    CHECK(wheel == 1);

    /* out of sync: a byte without bit 3 is junk, skipped, packet still lands */
    q_push(0x05, 1);
    sim_mouse_packet(-8, -8, 0, 0);
    CHECK(ps2_mouse_poll(&dx, &dy, &wheel, &buttons) == 1);
    CHECK(dx == -8 && dy == -8);

    /* overflow bits: the packet is dropped, the queue is drained */
    q_push(0x88, 1); q_push(0, 1); q_push(0, 1); q_push(0, 1);
    CHECK(ps2_mouse_poll(&dx, &dy, &wheel, &buttons) == 0);
    CHECK(qn == 0);

    /* quiet before the kernel handoff */
    ps2_mouse_quiet();
    CHECK(!mouse.reporting);
}

static void test_ps2_shares_the_queue(void)
{
    int dx, dy, wheel, buttons;

    SECTION("ps2: sharing the queue with the BIOS keyboard");
    sim_reset();
    CHECK(ps2_mouse_init() == 0);
    kbd_reads = 0;

    /* a keyboard byte in front of a whole packet: the driver reads none of
     * it, the packet waits behind */
    q_push(0x1E, 0);                                /* keyboard: 'a' make code */
    sim_mouse_packet(40, 40, 0, 0);
    CHECK(ps2_mouse_poll(&dx, &dy, &wheel, &buttons) == 0);
    CHECK(qn == 5);                                 /* the keyboard byte survived */
    CHECK(kbd_reads == 0);                          /* and was never read here */

    /* one BIOS call later the keyboard byte is gone: the packet comes */
    sim_bios_takes_its_byte();
    CHECK(qn == 4);
    CHECK(ps2_mouse_poll(&dx, &dy, &wheel, &buttons) == 1);
    CHECK(dx == 40 && dy == 40);
    CHECK(kbd_reads == 1);                          /* the BIOS's byte, not ours */
}

static void test_input_layer(void)
{
    int x, y, x0, y0;

    SECTION("input: the unified layer");

    /* centre of an 80x25 console; the pointer is present because packets
     * are fed, and the probe packet itself is taken back */
    use_ps2 = 0;
    feed_n = feed_head = 0;
    feed_packet(0, 0, 0, 0);
    input_init();
    CHECK(input_pointer_present());
    input_pointer_pos(&x, &y);
    CHECK(x == 40 && y == 12);
    feed_n = feed_head = 0;

    /* a move: 80 units right is 10 cells at the text-menu sensitivity */
    feed_packet(80, 0, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1);
    CHECK(evbuf[0].type == INPUT_MOVE && evbuf[0].x == 50 && evbuf[0].y == 12);

    /* slow drags are not lost: the units below one cell accumulate */
    feed_packet(4, 0, 0, 0);
    feed_packet(4, 0, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1);
    CHECK(evbuf[0].type == INPUT_MOVE && evbuf[0].x == 51);

    /* clamped at the right edge, and pushing against it does not have to
     * be walked back: one cell left works immediately */
    for (int i = 0; i < 40; i++) feed_packet(1000, 0, 0, 0);
    evn = 0;
    pump_all();
    input_pointer_pos(&x, &y);
    CHECK(x == con_cols - 1);
    feed_packet(-8, 0, 0, 0);
    evn = 0;
    pump_all();
    input_pointer_pos(&x, &y);
    CHECK(x == con_cols - 2);

    /* buttons: a packet reports state, the events are the edges */
    feed_packet(0, 0, 0, INPUT_BTN_L);
    feed_packet(0, 0, 0, INPUT_BTN_L);              /* no edge: no event */
    feed_packet(0, 0, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 2);
    CHECK(evbuf[0].type == INPUT_DOWN && evbuf[0].button == INPUT_BTN_L);
    CHECK(evbuf[1].type == INPUT_UP && evbuf[1].button == INPUT_BTN_L);

    /* the wheel is one step per event, +1 up */
    feed_packet(0, 0, 2, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1);
    CHECK(evbuf[0].type == INPUT_WHEEL && evbuf[0].wheel == 1);

    /* keys ride along with their modifiers */
    evn = 0;
    mock_mods = 0;
    key_queue[key_n++] = 'a';
    pump_all();
    mock_mods = INPUT_MOD_CTRL;
    key_queue[key_n++] = 1;                          /* ctrl-a */
    pump_all();
    mock_mods = 0;
    CHECK(evn == 2);
    CHECK(evbuf[0].type == INPUT_KEY && evbuf[0].key == 'a' && evbuf[0].mods == 0);
    CHECK(evbuf[1].type == INPUT_KEY && evbuf[1].key == 1
          && evbuf[1].mods == INPUT_MOD_CTRL);

    /* input_getkey eats pointer events but keeps the state current */
    input_pointer_pos(&x0, &y0);
    feed_packet(-8, 0, 0, INPUT_BTN_R);
    CHECK(input_getkey(10) == -1);                   /* no key ever came */
    input_pointer_pos(&x, &y);
    CHECK(x == x0 - 1);                              /* the move happened anyway */
    CHECK(input_pointer_buttons() == INPUT_BTN_R);
    evn = 0;
    pump_all();
    CHECK(evn == 0);                                 /* nothing left queued */

    /* the button goes up, then the queue overflows by dropping moves,
     * never keys or button edges: the pointer oscillates so every packet
     * really produces a move event */
    feed_packet(0, 0, 0, 0);                        /* right button up */
    feed_packet(-320, 0, 0, 0);                     /* back near the centre */
    for (int i = 0; i < 60; i++) feed_packet(i & 1 ? -8 : 8, 0, 0, 0);
    key_queue[key_n++] = 'k';
    evn = 0;
    pump_all();
    int keys = 0, moves = 0, edges = 0;
    for (int i = 0; i < evn; i++) {
        if (evbuf[i].type == INPUT_KEY) keys++;
        if (evbuf[i].type == INPUT_MOVE) moves++;
        if (evbuf[i].type == INPUT_DOWN || evbuf[i].type == INPUT_UP) edges++;
    }
    CHECK(keys == 1);
    CHECK(edges == 1);                               /* the UP survived */
    CHECK(moves == 30);                              /* ring minus key + edge */
    input_pointer_pos(&x, &y);
    CHECK(x == 37);                                  /* the position stayed true */

    /* timeouts only advance in plat_idle */
    now_ms = 0;
    CHECK(input_getevent(&evbuf[0], 4) == 0);
    CHECK(now_ms >= 4);
}

static void test_input_over_ps2(void)
{
    struct input_event ev;
    int x, y;

    SECTION("input: the whole stack over the simulated i8042");
    sim_reset();
    use_ps2 = 1;
    CHECK(ps2_mouse_init() == 0);
    input_init();
    CHECK(input_pointer_present());

    input_pointer_pos(&x, &y);
    sim_mouse_packet(-160, 32, 0, 0);                /* 20 cells left, 2 down */
    CHECK(input_getevent(&ev, 2) == 1);
    CHECK(ev.type == INPUT_MOVE);
    CHECK(ev.x == x - 20 && ev.y == y + 2);

    sim_mouse_packet(0, 0, 0, INPUT_BTN_M);
    CHECK(input_getevent(&ev, 2) == 1);
    CHECK(ev.type == INPUT_DOWN && ev.button == INPUT_BTN_M);
    input_pointer_pos(&x, &y);
    CHECK(ev.x == x && ev.y == y);

    use_ps2 = 0;
}

/* The graphical loader screen asks for the pointer in pixels. */
static void test_pixel_space(void)
{
    int x, y;

    SECTION("input: the pointer in pixels (graphical loader screen)");

    use_ps2 = 0;
    feed_n = feed_head = 0;
    feed_packet(0, 0, 0, 0);
    input_init();
    feed_n = feed_head = 0;
    key_n = 0;

    /* an event queued in the text space is dropped on the switch, a key is kept */
    feed_packet(80, 0, 0, 0);
    input_pump();                                   /* a move to cell 50 is queued */
    key_queue[key_n++] = 'a';
    input_pump();
    input_pointer_space(1024, 768);
    input_pointer_pos(&x, &y);
    CHECK(x == 512 && y == 384);                    /* the centre of the new space */
    evn = 0;
    pump_all();
    CHECK(evn == 1 && evbuf[0].type == INPUT_KEY && evbuf[0].key == 'a');

    /* one pointer unit is one pixel, and Y is down */
    feed_packet(10, -5, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1);
    CHECK(evbuf[0].type == INPUT_MOVE && evbuf[0].x == 522 && evbuf[0].y == 379);
    input_pointer_pos(&x, &y);
    CHECK(x == 522 && y == 379);

    /* a single unit moves it: there is no leftover to wait for */
    feed_packet(1, 1, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1 && evbuf[0].x == 523 && evbuf[0].y == 380);

    /* clamped to the screen, never beyond */
    feed_packet(5000, 5000, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1 && evbuf[0].x == 1023 && evbuf[0].y == 767);
    feed_packet(-9000, -9000, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1 && evbuf[0].x == 0 && evbuf[0].y == 0);

    /* pushed against the edge, then moving back: the first move back counts */
    feed_packet(-300, -300, 0, 0);                  /* more pushing at the corner */
    feed_packet(7, 3, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 1 && evbuf[0].x == 7 && evbuf[0].y == 3);

    /* the same on the far corner after a huge overshoot */
    feed_packet(100000, 100000, 0, 0);
    feed_packet(-10, -4, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evn == 2);
    CHECK(evbuf[1].x == 1013 && evbuf[1].y == 763);

    /* buttons carry the pixel position */
    feed_packet(-3, -3, 0, INPUT_BTN_L);
    evn = 0;
    pump_all();
    CHECK(evn == 2 && evbuf[0].type == INPUT_MOVE && evbuf[1].type == INPUT_DOWN);
    CHECK(evbuf[1].x == 1010 && evbuf[1].y == 760 && evbuf[1].button == INPUT_BTN_L);

    /* back to console cells: centred, text sensitivity again */
    input_pointer_space(0, 0);
    input_pointer_pos(&x, &y);
    CHECK(x == 40 && y == 12);
    feed_packet(0, 0, 0, 0);                        /* releases the button */
    feed_packet(80, 0, 0, 0);
    evn = 0;
    pump_all();
    CHECK(evbuf[evn - 1].type == INPUT_MOVE && evbuf[evn - 1].x == 50 && evbuf[evn - 1].y == 12);
}

int main(void)
{
    test_ps2_bringup();
    test_ps2_packets();
    test_ps2_shares_the_queue();
    test_input_layer();
    test_input_over_ps2();
    test_pixel_space();

    printf("\n%d checks, %d failed\n", checks, failures);
    return failures ? 1 : 0;
}
