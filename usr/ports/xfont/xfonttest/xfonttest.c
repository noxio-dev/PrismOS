/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * xfonttest -- the check program of ports/xfont.  It is linked against
 * libXfont2.a + libfontenc.a + libfreetype.a + libz.a + libc.a, so that the
 * link itself is the closure check (every libc / libm need of the four
 * libraries answered by mlibc), and it runs a few results known in advance:
 *
 *   zlib        version string, the crc32 of "123456789", a deflate /
 *               inflate round trip
 *   FreeType    FT_Init_FreeType, FT_Library_Version (major 2)
 *   libfontenc  FontEncDirectory() answers
 *   libXfont2   (only if the archive exports xfont2_init) the entry point
 *               is linked in; it is referenced, not called -- calling it
 *               needs the server's client-function table
 *
 * Prints `xfonttest: N/N checks passed` and exits 0 when all pass.
 */
#include <stdio.h>
#include <string.h>
#include <stdlib.h>

#include <zlib.h>

#include <ft2build.h>
#include FT_FREETYPE_H

#include <X11/fonts/fontenc.h>

#ifdef XFONTTEST_XFONT2
/* declared by hand: only the symbol matters, not its argument type */
extern int xfont2_init();
#endif

static int checks, passed;

static void check(const char *what, int ok)
{
	checks++;
	if (ok)
		passed++;
	printf("  [%s] %s\n", ok ? " ok " : "FAIL", what);
}

int main(void)
{
	/* ---- zlib ---- */
	const char *zv = zlibVersion();
	check("zlibVersion() is a non-empty string", zv != NULL && zv[0] != '\0');

	uLong crc = crc32(0L, (const Bytef *)"123456789", 9);
	check("crc32(\"123456789\") == 0xCBF43926", crc == 0xCBF43926UL);

	{
		static Bytef src[4096], packed[8192], back[4096];
		uLongf plen = sizeof packed, blen = sizeof back;
		size_t i;
		int r1, r2;

		for (i = 0; i < sizeof src; i++)
			src[i] = (Bytef)("fixed font data "[i % 16]);
		r1 = compress(packed, &plen, src, sizeof src);
		check("compress() succeeds and shrinks a repetitive buffer",
		      r1 == Z_OK && plen < sizeof src / 4);
		r2 = uncompress(back, &blen, packed, plen);
		check("uncompress() restores the buffer exactly",
		      r2 == Z_OK && blen == sizeof src &&
		      memcmp(src, back, sizeof src) == 0);
	}

	/* ---- FreeType ---- */
	{
		FT_Library lib = NULL;
		FT_Int maj = 0, min = 0, pat = 0;
		int err = FT_Init_FreeType(&lib);

		check("FT_Init_FreeType() returns 0", err == 0 && lib != NULL);
		if (lib != NULL) {
			FT_Library_Version(lib, &maj, &min, &pat);
			check("FT_Library_Version() reports FreeType 2.x", maj == 2);
			check("FT_Done_FreeType() returns 0",
			      FT_Done_FreeType(lib) == 0);
		}
	}

	/* ---- libfontenc ---- */
	{
		const char *dir = FontEncDirectory();

		check("FontEncDirectory() answers", dir != NULL && dir[0] != '\0');
	}

	/* ---- libXfont2 ---- */
#ifdef XFONTTEST_XFONT2
	{
		/* referenced through a volatile pointer so the linker has to pull
		 * the archive member in, without calling it */
		int (*volatile fn)() = xfont2_init;

		check("libXfont2: xfont2_init is linked in", fn != NULL);
	}
#endif

	printf("xfonttest: %d/%d checks passed\n", passed, checks);
	return passed == checks ? 0 : 1;
}
