# xfont — step 4 of the Xorg port

```
ports/xfont/
├── build.sh                  fetch → zlib → freetype → fontenc → xfont2 →
│                             verify → test
├── xfonttest/xfonttest.c     the check program
└── README.md
```

Step 4 of `docs/XORG.md` section 3: the font stack `xorg-server` links.
`xorg-server`'s xfree86 DDX does not configure without `xfont2 >= 2.0.1`, and
`xfont2.pc` pulls the rest in:

| package | version | build | why |
|---------|---------|-------|-----|
| `zlib` | 1.3.1 | its own `configure --static` | gzip'd PCF fonts; `libfontenc` and `libXfont2` link it. **Not on the old roadmap**: nothing in the tree built zlib (openssh and curl are `--without-zlib`) |
| `freetype` | 2.13.3 | meson cross build | scalable fonts under libXfont2 |
| `libfontenc` | 1.1.8 | autotools, `--host=x86_64-prismos` | font encodings |
| `libXfont2` | 2.0.7 | autotools, `--host=x86_64-prismos` | the server's font code (`xfont2.pc`) |

Everything is **static**, built through libdrm's compiler driver
(`ports/libdrm/prism-cc`) and installed with `--prefix=/usr` into the shared
port sysroot `build/xorg-native/sysroot`, next to `xorgproto`, `libdrm` and
`pixman`. Nothing goes into the image.

## Usage

```
make xfont                              # stamp; needs make mlibc and make xorg
sh usr/ports/xfont/build.sh             # every stage
sh usr/ports/xfont/build.sh stage fontenc   # one stage
XFONT_FT_ZLIB=system make xfont         # FreeType links the zlib built here
```

Stages: `fetch zlib freetype fontenc xfont2 verify test`. Versions and
mirrors: `ZLIB_VER`, `FREETYPE_VER`, `LIBFONTENC_VER`, `LIBXFONT2_VER`,
`XORG_MIRROR`, `XORG_MIRROR2`. A tarball already in `build/xorg-src` is used
as it is (offline builds). Host requirements: whatever `make mlibc` needed,
plus meson ≥ 0.59, ninja, pkg-config, curl, tar (gzip, xz), make.

## What is in the port, and why

**zlib** configures in the source tree, so the script builds in a copy.
`--static --uname=prismos`: no shared library, and the system name is
declared instead of read from the build machine. The only program zlib's
`configure` ever *runs* is a `size_t` fallback that mlibc's headers never
reach, so the cross build needs no exe wrapper.

**FreeType** is a meson build like pixman: the cross file, every optional
dependency (`brotli bzip2 harfbuzz png tests`) switched off with the value of
its *type* looked up in the version's `meson_options.txt`. `zlib=internal`
(FreeType's own inflate) is the default so FreeType does not depend on a
pkg-config lookup of zlib; `XFONT_FT_ZLIB=system` links the port's zlib
(the cross file then carries `sys_root` so meson hands pkg-config a
`PKG_CONFIG_SYSROOT_DIR`). Note `freetype2.pc` reports the libtool version
(26.x), not 2.13.3, so `verify` does not compare it.

**libfontenc / libXfont2** use the recipe of `ports/userland`: `config.sub`
taught the `prismos` word (same `sed`, anchored on `serenity*`),
`--build` from `config.guess`, `--host=x86_64-prismos`, `--disable-shared`,
`PKG_CONFIG_LIBDIR` / `PKG_CONFIG_SYSROOT_DIR` on the port sysroot. A flag is
passed only if `configure --help` lists it: the documentation family
(`--without-xmlto`, `--without-fop`, ...), `--enable-malloc0returnsnull=no`
(a cross configure cannot run the test and stops otherwise; mlibc's
`malloc(0)` returns a pointer), and the network transports of the font
server client (`--disable-tcp-transport`, ...), which the server never uses.
libtool's `.la` files are deleted after install (they name the build host).

## What `verify` and `test` check

- headers and the four archives are in the sysroot;
- `pkg-config` (cross environment) resolves `zlib`, `freetype2`,
  `fontenc` (libfontenc's package name), `xfont2`; `xfont2 >= 2.0.1`; `pkg-config --static --libs xfont2`
  answers (every `Requires.private` is installed, which is what the
  server's `meson setup` will ask);
- the archives define the entry points the server and the test use
  (`inflate`, `FT_Init_FreeType`, `FontEncFind`, the `xfont2_*` family ...).

`build/xfont-out/xfonttest` links the four archives + `libc.a` (the closure
check) and, run under QEMU, prints `xfonttest: N/N checks passed`: zlib
version, the crc32 of `"123456789"`, a compress / uncompress round trip,
`FT_Init_FreeType` / `FT_Library_Version`, `FontEncDirectory`, and the link of
`xfont2_init`.

## Status

**Built and run.** `make xfont` completes against the cross toolchain, and
`build/xfont-out/xfonttest`, run on PrismOS, prints
`xfonttest: 9/9 checks passed` (zlib version, crc32, compress / uncompress,
FreeType init / version / done, `FontEncDirectory`, the link of
`xfont2_init`).  `pkg-config` resolves `zlib`, `freetype2` (26.x, the libtool
version), `fontenc` 1.1.8 and `xfont2` 2.0.7, and the static closure of
`xfont2` is `-lXfont2 -lm -lfontenc -lfreetype -lz`.

What the first runs fixed, for the next port that reuses `prism-cc`: meson
identifies the linker with `cc -Wl,--version`, which the driver now answers
with the real `ld`'s banner; and libfontenc's pkg-config name is `fontenc`.
