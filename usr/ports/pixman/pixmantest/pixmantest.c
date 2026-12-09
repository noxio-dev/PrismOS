/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * pixmantest -- the check of the pixman port (docs/XORG.md, step 3).
 *
 * Xorg's software path (fb, shadow, the modesetting driver on a shadow
 * framebuffer, the render extension) is pixman end to end.  This program
 * drives the calls the server leans on, with results that are known in
 * advance, so a first run under QEMU shows whether the library built for
 * PrismOS computes the right pixels:
 *
 *   1. version         pixman_version_string() agrees with the header
 *   2. fill            pixman_fill() on a raw 32 bpp buffer
 *   3. solid, SRC      composite a solid colour into an a8r8g8b8 image
 *   4. solid, OVER     50% red over opaque black (the blend and the
 *                      implementation dispatch: SSE2 is picked at run time
 *                      from cpuid, which is the likeliest thing to differ
 *                      between the build machine and the kernel)
 *   5. region32        init / intersect / union / contains_point / extents,
 *                      the clip bookkeeping of every X window
 *   6. scaled source   a transformed (0.5x) bilinear composite, the
 *                      general path of the render extension
 *
 * Exit status: 0 if every check passed, 1 otherwise.  Output is plain
 * stdio, so it reads the same on the serial console and in the log of
 * tests/boot_test.py.
 */
#include <pixman.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int checks;
static int failed;

#define CHECK(cond, ...)						\
	do {								\
		checks++;						\
		if (!(cond)) {						\
			failed++;					\
			printf("pixmantest: FAIL: ");			\
			printf(__VA_ARGS__);				\
			printf("\n");					\
		}							\
	} while (0)

static int
near(uint32_t got, uint32_t want, int tol)
{
	int i;

	for (i = 0; i < 32; i += 8) {
		int a = (got >> i) & 0xff, b = (want >> i) & 0xff;

		if (a - b > tol || b - a > tol)
			return 0;
	}
	return 1;
}

static pixman_image_t *
solid(uint16_t r, uint16_t g, uint16_t b, uint16_t a)
{
	pixman_color_t c;

	c.red = r;
	c.green = g;
	c.blue = b;
	c.alpha = a;
	return pixman_image_create_solid_fill(&c);
}

static uint32_t
pixel(pixman_image_t *img, int x, int y)
{
	uint32_t *row = (uint32_t *)((uint8_t *)pixman_image_get_data(img) +
	    (size_t)y * (size_t)pixman_image_get_stride(img));

	return row[x];
}

static void
test_version(void)
{
	const char *s = pixman_version_string();
	char want[32];

	snprintf(want, sizeof(want), "%d.%d.%d", PIXMAN_VERSION_MAJOR,
	    PIXMAN_VERSION_MINOR, PIXMAN_VERSION_MICRO);
	printf("pixmantest: pixman %s (header %s)\n", s, want);
	CHECK(strcmp(s, want) == 0, "version string \"%s\", header says \"%s\"",
	    s, want);
	CHECK(pixman_version() == PIXMAN_VERSION,
	    "pixman_version() %d, header %d", pixman_version(), PIXMAN_VERSION);
}

static void
test_fill(void)
{
	enum { W = 8, H = 8 };
	uint32_t buf[W * H];
	int x, y, bad = 0;

	memset(buf, 0, sizeof(buf));
	/* stride is counted in uint32_t units for pixman_fill */
	CHECK(pixman_fill(buf, W, 32, 2, 2, 4, 4, 0xff00ff00) != 0,
	    "pixman_fill refused a 32 bpp fill");
	for (y = 0; y < H; y++)
		for (x = 0; x < W; x++) {
			int in = x >= 2 && x < 6 && y >= 2 && y < 6;
			uint32_t want = in ? 0xff00ff00 : 0;

			if (buf[y * W + x] != want)
				bad++;
		}
	CHECK(bad == 0, "pixman_fill: %d pixels wrong", bad);
}

static void
test_solid_src_over(void)
{
	pixman_image_t *dst, *src;
	uint32_t p;

	dst = pixman_image_create_bits(PIXMAN_a8r8g8b8, 16, 16, NULL, 0);
	CHECK(dst != NULL, "pixman_image_create_bits failed");
	if (!dst)
		return;

	/* SRC: opaque black over the whole image */
	src = solid(0, 0, 0, 0xffff);
	pixman_image_composite32(PIXMAN_OP_SRC, src, NULL, dst,
	    0, 0, 0, 0, 0, 0, 16, 16);
	pixman_image_unref(src);
	p = pixel(dst, 3, 3);
	CHECK(p == 0xff000000, "SRC black: got %08x", (unsigned)p);

	/* OVER: 50% red, premultiplied, on opaque black -> ~(ff,80,00,00) */
	src = solid(0x8000, 0, 0, 0x8000);
	pixman_image_composite32(PIXMAN_OP_OVER, src, NULL, dst,
	    0, 0, 0, 0, 4, 4, 8, 8);
	pixman_image_unref(src);
	p = pixel(dst, 6, 6);
	CHECK(near(p, 0xff800000, 2), "OVER 50%% red: got %08x", (unsigned)p);
	/* and nothing outside the rectangle moved */
	p = pixel(dst, 2, 2);
	CHECK(p == 0xff000000, "OVER leaked outside its rectangle: %08x",
	    (unsigned)p);
	p = pixel(dst, 12, 12);
	CHECK(p == 0xff000000, "OVER leaked outside its rectangle: %08x",
	    (unsigned)p);

	pixman_image_unref(dst);
}

static void
test_region(void)
{
	pixman_region32_t a, b, i, u;
	pixman_box32_t *e;

	pixman_region32_init_rect(&a, 0, 0, 10, 10);
	pixman_region32_init_rect(&b, 5, 5, 10, 10);
	pixman_region32_init(&i);
	pixman_region32_init(&u);

	CHECK(pixman_region32_intersect(&i, &a, &b) != 0, "intersect failed");
	e = pixman_region32_extents(&i);
	CHECK(e->x1 == 5 && e->y1 == 5 && e->x2 == 10 && e->y2 == 10,
	    "intersect extents (%d,%d)-(%d,%d)", e->x1, e->y1, e->x2, e->y2);

	CHECK(pixman_region32_union(&u, &a, &b) != 0, "union failed");
	e = pixman_region32_extents(&u);
	CHECK(e->x1 == 0 && e->y1 == 0 && e->x2 == 15 && e->y2 == 15,
	    "union extents (%d,%d)-(%d,%d)", e->x1, e->y1, e->x2, e->y2);
	CHECK(pixman_region32_contains_point(&u, 12, 12, NULL) != 0,
	    "(12,12) should be inside the union");
	CHECK(pixman_region32_contains_point(&u, 12, 2, NULL) == 0,
	    "(12,2) is in the notch of the union");
	CHECK(pixman_region32_n_rects(&u) == 3,
	    "union of two overlapping squares is %d rects, expected 3",
	    pixman_region32_n_rects(&u));

	pixman_region32_fini(&a);
	pixman_region32_fini(&b);
	pixman_region32_fini(&i);
	pixman_region32_fini(&u);
}

static void
test_scaled(void)
{
	pixman_image_t *src, *dst;
	pixman_transform_t t;
	uint32_t green = 0xff00ff00, p;
	int x, y, bad = 0;

	src = pixman_image_create_bits(PIXMAN_a8r8g8b8, 4, 4, NULL, 0);
	dst = pixman_image_create_bits(PIXMAN_a8r8g8b8, 8, 8, NULL, 0);
	CHECK(src != NULL && dst != NULL, "image allocation failed");
	if (!src || !dst)
		return;
	for (y = 0; y < 4; y++)
		for (x = 0; x < 4; x++)
			((uint32_t *)((uint8_t *)pixman_image_get_data(src) +
			    y * pixman_image_get_stride(src)))[x] = green;

	/* destination 8x8 samples the 4x4 source at half steps: 0.5x */
	pixman_transform_init_scale(&t, pixman_double_to_fixed(0.5),
	    pixman_double_to_fixed(0.5));
	CHECK(pixman_image_set_transform(src, &t) != 0, "set_transform failed");
	pixman_image_set_filter(src, PIXMAN_FILTER_BILINEAR, NULL, 0);
	pixman_image_set_repeat(src, PIXMAN_REPEAT_PAD);

	pixman_image_composite32(PIXMAN_OP_SRC, src, NULL, dst,
	    0, 0, 0, 0, 0, 0, 8, 8);
	for (y = 0; y < 8; y++)
		for (x = 0; x < 8; x++) {
			p = pixel(dst, x, y);
			if (!near(p, green, 1))
				bad++;
		}
	CHECK(bad == 0, "scaled bilinear composite: %d pixels not green", bad);

	pixman_image_unref(src);
	pixman_image_unref(dst);
}

int
main(void)
{
	test_version();
	test_fill();
	test_solid_src_over();
	test_region();
	test_scaled();

	printf("pixmantest: %d/%d checks passed\n", checks - failed, checks);
	return failed ? 1 : 0;
}
