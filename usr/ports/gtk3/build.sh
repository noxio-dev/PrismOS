#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# GTK3, on top of `make glib` and `make gtk-deps`.
#
#   xlibs    libXrandr, libXcomposite, libXdamage, libXinerama, libXres
#   epoxy    1.5.10   OpenGL entry points (GLX only)
#   pixbuf   2.42.12  gdk-pixbuf, its image loaders built in (no cache file)
#   atspi    2.54.1   at-spi2-core: ATK and the accessibility bus
#   gtk      3.24.43  X11 backend, input methods built in, printing to a file;
#                     gtk3-demo and gtk3-widget-factory
#   fonts    2.37     DejaVu (Sans, Sans Mono, Serif)
#
# Everything but the fonts installs with --prefix=/usr into the shared port
# sysroot, build/xorg-native/sysroot; the fonts go to build/gtk3-out/root.
#
# Usage:
#   sh usr/ports/gtk3/build.sh               # every stage, in order
#   sh usr/ports/gtk3/build.sh stage <name>  # one stage
#   sh usr/ports/gtk3/build.sh list
#
# Host tools: meson, ninja, python3, pkg-config, curl, glib-compile-resources
# and glib-compile-schemas (glib2).  The archives already present in
# build/xorg-src are used as they are (offline builds).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PORT=$REPO/usr/ports/gtk3
TARGET=x86_64-prismos
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/gtk3-native
OUT=$REPO/build/gtk3-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "fetch xlibs epoxy pixbuf atspi gtk fonts verify test"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

CC=$REPO/usr/ports/mesa/prism-cc
DYNCC=$REPO/usr/ports/xserver/prism-dyncc
XLIBS="libXrandr-1.5.4 libXcomposite-0.4.6 libXdamage-1.1.6 libXinerama-1.1.5 libXres-1.2.2"
EPOXY=libepoxy-1.5.10
PIXBUF=gdk-pixbuf-2.42.12
ATSPI=at-spi2-core-2.54.1
GTK=gtk+-3.24.43
FONTS=dejavu-fonts-ttf-2.37
say() { printf '[gtk3/%s] %s\n' "$1" "$2"; }
die() { echo "ports/gtk3: $*" >&2; exit 1; }

export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
export PATH="$PREFIX/bin:$PATH"
unset PKG_CONFIG_PATH
export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
export PKG_CONFIG_LIBDIR=$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig
[ -x "$PREFIX/bin/$TARGET-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
[ -f "$SYSROOT/usr/lib/libpangocairo-1.0.so" ] || die "no Pango in $SYSROOT -- run \`make gtk-deps\` first"

# ---- stage: fetch -------------------------------------------------------------
fetch() { # sha256 archive url
	f=$SRC/$2
	if [ ! -f "$f" ]; then
		say fetch "$2"
		curl -sS -fL --retry 3 -o "$f.part" "$3" || die "cannot download $3"
		mv "$f.part" "$f"
	fi
	echo "$1  $f" | sha256sum -c --quiet - || die "$2: wrong sha256, remove it and try again"
	[ -d "$SRC/${2%.tar.*}" ] || (cd "$SRC" && tar xf "$2")
}

do_fetch() {
	x=https://xorg.freedesktop.org/releases/individual/lib
	g=https://download.gnome.org/sources
	mkdir -p "$SRC"
	fetch 1ad5b065375f4a85915aa60611cc6407c060492a214d7f9daf214be752c3b4d3 libXrandr-1.5.4.tar.xz $x/libXrandr-1.5.4.tar.xz
	fetch fe40bcf0ae1a09070eba24088a5eb9810efe57453779ec1e20a55080c6dc2c87 libXcomposite-0.4.6.tar.xz $x/libXcomposite-0.4.6.tar.xz
	fetch 52733c1f5262fca35f64e7d5060c6fcd81a880ba8e1e65c9621cf0727afb5d11 libXdamage-1.1.6.tar.xz $x/libXdamage-1.1.6.tar.xz
	fetch 5094d1f0fcc1828cb1696d0d39d9e866ae32520c54d01f618f1a3c1e30c2085c libXinerama-1.1.5.tar.xz $x/libXinerama-1.1.5.tar.xz
	fetch 9a7446f3484b9b7538ac5ee30d2c1ce9e5b7fbbaf1440e02f6cca186a1fa745f libXres-1.2.2.tar.xz $x/libXres-1.2.2.tar.xz
	fetch 072cda4b59dd098bba8c2363a6247299db1fa89411dc221c8b81b8ee8192e623 $EPOXY.tar.xz $g/libepoxy/1.5/$EPOXY.tar.xz
	fetch b9505b3445b9a7e48ced34760c3bcb73e966df3ac94c95a148cb669ab748e3c7 $PIXBUF.tar.xz $g/gdk-pixbuf/2.42/$PIXBUF.tar.xz
	fetch f0729e5c8765feb1969bb6c1fba18afa2582126b0359aa75a173fda1acf93c4c $ATSPI.tar.xz $g/at-spi2-core/2.54/$ATSPI.tar.xz
	fetch 7e04f0648515034b806b74ae5d774d87cffb1a2a96c468cb5be476d51bf2f3c7 $GTK.tar.xz $g/gtk%2B/3.24/gtk%2B-3.24.43.tar.xz
	fetch fa9ca4d13871dd122f61258a80d01751d603b4d3ee14095d65453b4e846e17d7 $FONTS.tar.bz2 \
		https://github.com/dejavu-fonts/dejavu-fonts/releases/download/version_2_37/$FONTS.tar.bz2
	say fetch "sources ready"
}

# ---- the two ways to build ----------------------------------------------------
run() { # name step command...
	n=$1; st=$2; shift 2
	"$@" > "$WORK/$n-$st.log" 2>&1 \
		|| { tail -n 60 "$WORK/$n-$st.log" >&2; die "$n: $st failed (log: $WORK/$n-$st.log)"; }
}

auto_pkg() { # source-dir: a libX* library
	n=${1%-*}
	rm -rf "${WORK:?}/$n"
	mkdir -p "$WORK"
	cp -Rp "$SRC/$1" "$WORK/$n"	# -p: a newer aclocal.m4 would ask for automake
	chmod -R u+w "$WORK/$n"
	# config.sub and libtool learn prismos, as in the other X ports
	for sub in $(find "$WORK/$n" -name config.sub); do
		cp "$SRC/libX11-1.8.10/config.sub" "$sub"
	done
	sed -i -e 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g' \
		-e '/prismos/!s/linux\*)/linux*|prismos*)/g' \
		-e '/prismos/!s/linux\* |/linux* | prismos* |/g' "$WORK/$n/configure"
	cd "$WORK/$n"
	say xlibs "$1"
	run "$n" configure env CC="$DYNCC" AR="$TARGET-ar" RANLIB="$TARGET-ranlib" \
		NM="$TARGET-nm" STRIP="$TARGET-strip" CFLAGS="-O2 -fPIC" \
		CPPFLAGS="-I$SYSROOT/usr/include" LDFLAGS="-L$SYSROOT/usr/lib" \
		./configure --build="$(sh "$REPO/usr/ports/toolchain/guess.sh" ./config.guess)" --host=$TARGET --prefix=/usr \
		--enable-shared --enable-static --disable-dependency-tracking \
		--enable-malloc0returnsnull=no
	run "$n" build make -j"$JOBS"
	run "$n" install make install DESTDIR="$SYSROOT"
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} +
}

meson_pkg() { # name source-dir option...
	n=$1; sd=$2; shift 2
	mkdir -p "$WORK"
	cat > "$WORK/$n-cross.txt" <<EOF
[binaries]
c = '$DYNCC'
cpp = '$CC'
ar = '$PREFIX/bin/$TARGET-ar'
ranlib = '$PREFIX/bin/$TARGET-ranlib'
strip = '$PREFIX/bin/$TARGET-strip'
nm = '$PREFIX/bin/$TARGET-nm'
pkg-config = 'pkg-config'
# the scripts of our GLib, and the host's build of the two that are programs
glib-mkenums = '$SYSROOT/usr/bin/glib-mkenums'
glib-genmarshal = '$SYSROOT/usr/bin/glib-genmarshal'
gdbus-codegen = '$SYSROOT/usr/bin/gdbus-codegen'
glib-compile-resources = '$(command -v glib-compile-resources)'
glib-compile-schemas = '$(command -v glib-compile-schemas)'

[host_machine]
system = 'prismos'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'

[properties]
needs_exe_wrapper = true
sys_root = '$SYSROOT'
pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']

[built-in options]
c_args = ['-I$SYSROOT/usr/include']
c_link_args = ['-L$SYSROOT/usr/lib']
EOF
	rm -rf "${WORK:?}/$n-build"
	# prism-dyncc does not read @response files: keep libgtk's long link on
	# the command line (one argument of sh -c may have 128 KiB)
	export MESON_RSP_THRESHOLD=120000
	say "$n" "$sd"
	run "$n" setup meson setup "$WORK/$n-build" "$SRC/$sd" --cross-file "$WORK/$n-cross.txt" \
		--prefix=/usr --libdir=lib --sysconfdir=/etc --localstatedir=/var \
		--buildtype=release --wrap-mode=nodownload -Ddefault_library=shared "$@"
	run "$n" build ninja -C "$WORK/$n-build" -j"$JOBS"
	run "$n" install env DESTDIR="$SYSROOT" meson install -C "$WORK/$n-build" --no-rebuild
}

# ---- stages -------------------------------------------------------------------
do_xlibs() {
	for l in $XLIBS; do auto_pkg "$l"; done
}

do_epoxy() {
	meson_pkg epoxy $EPOXY -Ddocs=false -Dtests=false -Dglx=yes -Degl=no -Dx11=true
}

do_pixbuf() {
	meson_pkg pixbuf $PIXBUF -Dbuiltin_loaders=all -Dpng=enabled -Djpeg=enabled \
		-Dgif=enabled -Dtiff=disabled -Dothers=disabled -Dgio_sniffing=false \
		-Dintrospection=disabled -Dman=false -Dgtk_doc=false \
		-Dtests=false -Dinstalled_tests=false
}

do_atspi() {
	meson_pkg atspi $ATSPI -Dintrospection=disabled -Ddocs=false -Dx11=enabled \
		-Duse_systemd=false -Dgtk2_atk_adaptor=false \
		-Ddefault_bus=dbus-daemon -Ddbus_daemon=/usr/bin/dbus-daemon
}

do_gtk() {
	meson_pkg gtk $GTK -Dx11_backend=true -Dwayland_backend=false \
		-Dbroadway_backend=false -Dintrospection=false -Dman=false -Dgtk_doc=false \
		-Dtests=false -Dinstalled_tests=false -Dexamples=false -Ddemos=true \
		-Dprint_backends=file -Dcolord=no -Dcloudproviders=false -Dtracker3=false \
		-Dprofiler=false -Dbuiltin_immodules=yes
	# a cross build skips the post-install script; the compiled schemas are
	# the same for every machine
	glib-compile-schemas "$SYSROOT/usr/share/glib-2.0/schemas"
}

do_fonts() {
	d=$OUT/root/usr/share/fonts/dejavu
	mkdir -p "$d"
	for f in Sans Sans-Bold Sans-Oblique Sans-BoldOblique SansMono SansMono-Bold Serif Serif-Bold; do
		cp "$SRC/$FONTS/ttf/DejaVu$f.ttf" "$d/"
	done
	cp "$SRC/$FONTS/LICENSE" "$d/"
	say fonts "DejaVu -> $d"
}

do_verify() {
	for mod in xrandr xcomposite xdamage xinerama xres epoxy gdk-pixbuf-2.0 atk \
		   atspi-2 atk-bridge-2.0 gdk-x11-3.0 gtk+-3.0 gail-3.0; do
		v=$(pkg-config --modversion "$mod") || die "verify: no $mod.pc"
		say verify "$mod $v"
	done
	# the libraries must share one GLib and one GTK: every library a program
	# or a DSO asks for has to be a file of the sysroot (or of the libc)
	for f in "$SYSROOT/usr/lib/libgtk-3.so" "$SYSROOT/usr/lib/libgdk-3.so" \
		 "$SYSROOT/usr/bin/gtk3-widget-factory"; do
		"$TARGET-readelf" -d "$f" > "$WORK/needed.txt"
		grep -q 'NEEDED.*libglib-2.0.so.0' "$WORK/needed.txt" || die "verify: $f has its own GLib"
	done
	[ -f "$SYSROOT/usr/share/glib-2.0/schemas/gschemas.compiled" ] || die "verify: no compiled schemas"
	say verify "libraries, shared GLib and schemas are in place"
}

do_test() {
	mkdir -p "$OUT"
	# shellcheck disable=SC2046
	"$CC" -O2 -Wall $(pkg-config --cflags gtk+-3.0) \
		-c "$PORT/gtktest/gtktest.c" -o "$OUT/gtktest.o" || die "gtktest.c does not compile"
	set --
	for l in gtk-3 gdk-3 gdk_pixbuf-2.0 atk-1.0 cairo gobject-2.0 glib-2.0 Xtst X11; do
		set -- "$@" "$SYSROOT/usr/lib/lib$l.so"
	done
	"$DYNCC" -o "$OUT/gtktest" "$OUT/gtktest.o" "$@" || die "gtktest does not link"
	"$TARGET-strip" "$OUT/gtktest"
	say test "$OUT/gtktest -- copy it into the image and run it with DISPLAY=:0"
}

case "$STAGE" in
	all) for s in fetch xlibs epoxy pixbuf atspi gtk fonts verify test; do (do_$s); done ;;
	fetch|xlibs|epoxy|pixbuf|atspi|gtk|fonts|verify|test) do_$STAGE ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
