#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The programs of the desktop, on top of `make xfce`:
#
#   vte          0.76.6   the terminal widget (with lz4 1.10.0), C++
#   terminal     xfce4-terminal 1.1.5
#   mime         shared-mime-info 2.4: which file is of which type
#   thunar       4.20.11  the file manager
#   xfdesktop    4.20.3   the wallpaper and the icons on it (with libyaml 0.2.5)
#   sourceview   gtksourceview 4.8.4, the text widget that colours code
#   mousepad     0.6.5    the text editor
#   geany        2.1      the code editor
#   taskmanager  xfce4-taskmanager 1.5.8
#   ristretto    0.13.4   the picture viewer (with libexif 0.6.25)
#   tumbler      4.20.2   makes the thumbnails, for ristretto and thunar
#
# Everything installs with --prefix=/usr into the shared port sysroot;
# build/xfce-apps-out/root is what the image takes, with usr/ports/xfce-apps/root.
#
# Usage:
#   sh usr/ports/xfce-apps/build.sh               # every stage, in order
#   sh usr/ports/xfce-apps/build.sh stage <name>  # one stage
#   sh usr/ports/xfce-apps/build.sh list
#
# Host tools: those of usr/ports/xfce, meson, ninja, msgfmt, xmllint,
# update-mime-database (PrismOS builds it).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PORT=$REPO/usr/ports/xfce-apps
TARGET=x86_64-prismos
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/xfce-apps-native
OUT=$REPO/build/xfce-apps-out/root
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
STAGE=all
FIX=
STAGES="fetch vte terminal mime thunar xfdesktop sourceview mousepad geany taskmanager ristretto tumbler image verify"

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "$STAGES"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

LZ4=lz4-1.10.0
VTE=vte-0.76.6
TERMINAL=xfce4-terminal-1.1.5
MIME=shared-mime-info-2.4
THUNAR=thunar-4.20.11
YAML=yaml-0.2.5
XFDESKTOP=xfdesktop-4.20.3
SOURCEVIEW=gtksourceview-4.8.4
MOUSEPAD=mousepad-0.6.5
GEANY=geany-2.1
TASKMANAGER=xfce4-taskmanager-1.5.8
LIBEXIF=libexif-0.6.25
RISTRETTO=ristretto-0.13.4
TUMBLER=tumbler-4.20.2
say() { printf '[xfce-apps/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xfce-apps: $*" >&2; exit 1; }

[ -x "$PREFIX/bin/$TARGET-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
[ -f "$SYSROOT/usr/lib/libexo-2.so" ] || die "no libexo in $SYSROOT -- run \`make xfce\` first"

# the scripts of our GLib before the host's, and the compiler
mkdir -p "$WORK/hostbin"
for t in glib-mkenums glib-genmarshal gdbus-codegen; do
	printf '#!/bin/sh\nexec python3 "%s" "$@"\n' "$SYSROOT/usr/bin/$t" > "$WORK/hostbin/$t"
	chmod +x "$WORK/hostbin/$t"
done
ln -sf "$PORT/cc" "$WORK/hostbin/cc"
ln -sf "$PORT/cc" "$WORK/hostbin/c++"
export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
export PATH="$WORK/hostbin:$PREFIX/bin:$PATH"
unset PKG_CONFIG_PATH
export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
export PKG_CONFIG_LIBDIR=$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig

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
	x=https://archive.xfce.org/src
	g=https://download.gnome.org/sources
	mkdir -p "$SRC"
	fetch 537512904744b35e232912055ccf8ec66d768639ff3abe5788d90d792ec5f48b $LZ4.tar.gz \
		https://github.com/lz4/lz4/releases/download/v${LZ4#*-}/$LZ4.tar.gz
	fetch 9ac739ad73b63e109269088a6d27029b6d45700b0993977c1e00ed1bcb1a3d39 $VTE.tar.xz $g/vte/0.76/$VTE.tar.xz
	fetch 3c5b1d3a01a9a113852ac0f77d1c85bf3a356b43de33ec805b21ceca7d6f0a63 $TERMINAL.tar.xz $x/apps/xfce4-terminal/1.1/$TERMINAL.tar.xz
	fetch 32dc32ae39ff1c1bf8434dd3b36770b48538a1772bc0298509d034f057005992 $MIME.tar.bz2 \
		https://gitlab.freedesktop.org/xdg/shared-mime-info/-/archive/${MIME##*-}/$MIME.tar.bz2
	fetch fcd1f843f2d7eb3b0cd78dbf08fde6ce7f3b637472ed48a091a865e44b799c89 $THUNAR.tar.bz2 $x/xfce/thunar/4.20/$THUNAR.tar.bz2
	fetch 165a986bb2f6efa25a3829f01ab6e9e92fe1b82dad141844adc18eb05f8d5c38 $XFDESKTOP.tar.bz2 $x/xfce/xfdesktop/4.20/$XFDESKTOP.tar.bz2
	fetch c642ae9b75fee120b2d96c712538bd2cf283228d2337df2cf2988e3c02678ef4 $YAML.tar.gz https://pyyaml.org/download/libyaml/$YAML.tar.gz
	fetch 7ec9d18fb283d1f84a3a3eff3b7a72b09a10c9c006597b3fbabbb5958420a87d $SOURCEVIEW.tar.xz $g/gtksourceview/4.8/$SOURCEVIEW.tar.xz
	fetch 21762bc8c3c4f120a4a509ce39f4a5a58dbc10e3f0da66cdc6d9a8c735fff2ac $MOUSEPAD.tar.xz $x/apps/mousepad/0.6/$MOUSEPAD.tar.xz
	fetch 6b96a8844463300c10b9692a0a5edad8236eec9e84342f575f83d4fc89331228 $GEANY.tar.bz2 https://download.geany.org/$GEANY.tar.bz2
	fetch 14b9d68b8feb88a642a9885b8549efe7fc9e6c155f638003f2a4a58d9eb2baab $TASKMANAGER.tar.bz2 $x/apps/xfce4-taskmanager/1.5/$TASKMANAGER.tar.bz2
	fetch 62f74cf3bf673a6e24d2de68f6741643718541f83aca5947e76e3978c25dce83 $LIBEXIF.tar.xz \
		https://github.com/libexif/libexif/releases/download/v${LIBEXIF#*-}/$LIBEXIF.tar.xz
	fetch a84ef8cb80638681d9b9ef09cddff86a5d7a0e028603b4a601cf0ff6c2869ce8 $RISTRETTO.tar.xz $x/apps/ristretto/0.13/$RISTRETTO.tar.xz
	fetch aa77fd90a88b83467cd8d2b39d80e4518ba2903d2e4ca50d32d1b96996685015 $TUMBLER.tar.bz2 $x/xfce/tumbler/4.20/$TUMBLER.tar.bz2
	say fetch "sources ready"
}

# ---- building -----------------------------------------------------------------
run() { # name step command...
	n=$1; st=$2; shift 2
	"$@" > "$WORK/$n-$st.log" 2>&1 \
		|| { tail -n 60 "$WORK/$n-$st.log" >&2; die "$n: $st failed (log: $WORK/$n-$st.log)"; }
}

tree() { # source-dir: a fresh copy in $WORK/$n, with our patch
	n=${1%-*}
	rm -rf "${WORK:?}/$n"
	cp -Rp "$SRC/$1" "$WORK/$n"	# -p: a newer aclocal.m4 would ask for automake
	chmod -R u+w "$WORK/$n"
	if [ -f "$PORT/$1.patch" ]; then
		(cd "$WORK/$n" && patch -s -p1 < "$PORT/$1.patch") || die "$1: the patch does not apply"
	fi
	# no DocBook here, so no manual page
	[ ! -f "$WORK/$n/doc/xfce4-terminal.xml" ] || sed -i -e "/^subdir('doc')/d" -e "/^xsltproc = /d" "$WORK/$n/meson.build"
	[ -z "$FIX" ] || sed -i "$FIX" "$WORK/$n/meson.build"
	say "$n" "$1"
}

# (g_variant_builder_init_static: the D-Bus code in the archives was generated
# by a GLib newer than ours)
auto_pkg() { # source-dir configure-option...
	d=$1; shift
	tree "$d"
	# mlibc's struct stat has a field of that name
	[ "$n" != xfce4-taskmanager ] || sed -i 's/__unused/G_GNUC_UNUSED/g' "$WORK/$n"/src/*.[ch]
	# config.sub and libtool learn prismos, as in the X ports
	for sub in $(find "$WORK/$n" -name config.sub); do
		cp "$SRC/libX11-1.8.10/config.sub" "$sub"
	done
	for conf in $(find "$WORK/$n" -name configure); do
		sed -i -e 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g' \
			-e '/prismos/!s/linux\*)/linux*|prismos*)/g' \
			-e '/prismos/!s/linux\* |/linux* | prismos* |/g' "$conf"
	done
	cd "$WORK/$n"
	run "$n" configure env CC=cc CXX=c++ AR="$TARGET-ar" RANLIB="$TARGET-ranlib" \
		NM="$TARGET-nm" STRIP="$TARGET-strip" LD="$TARGET-ld" CFLAGS=-O2 CXXFLAGS=-O2 \
		CPPFLAGS=-Dg_variant_builder_init_static=g_variant_builder_init \
		GDBUS_CODEGEN="$WORK/hostbin/gdbus-codegen" GLIB_GENMARSHAL="$WORK/hostbin/glib-genmarshal" \
		GLIB_MKENUMS="$WORK/hostbin/glib-mkenums" \
		GLIB_COMPILE_RESOURCES="$(command -v glib-compile-resources)" \
		./configure --build="$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(find . -name config.guess | head -n 1)")" --host=$TARGET --prefix=/usr \
		--sysconfdir=/etc --localstatedir=/var --libexecdir=/usr/libexec \
		--enable-shared --disable-static --disable-dependency-tracking --disable-nls "$@"
	# glib-2.0.pc names the tool of the sysroot, a PrismOS program
	set -- GLIB_COMPILE_RESOURCES="$(command -v glib-compile-resources)"
	run "$n" build make -j"$JOBS" "$@"
	run "$n" install make install DESTDIR="$SYSROOT" "$@"
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} +
}

meson_pkg() { # source-dir meson-option...
	d=$1; shift
	tree "$d"
	cat > "$WORK/cross.txt" <<EOF
[binaries]
c = '$WORK/hostbin/cc'
cpp = '$WORK/hostbin/c++'
ar = '$PREFIX/bin/$TARGET-ar'
strip = '$PREFIX/bin/$TARGET-strip'
pkg-config = 'pkg-config'
glib-compile-resources = '$(command -v glib-compile-resources)'
glib-compile-schemas = '$(command -v glib-compile-schemas)'
glib-mkenums = '$WORK/hostbin/glib-mkenums'
glib-genmarshal = '$WORK/hostbin/glib-genmarshal'
gdbus-codegen = '$WORK/hostbin/gdbus-codegen'

[host_machine]
system = 'prismos'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'

[properties]
needs_exe_wrapper = true
sys_root = '$SYSROOT'
pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']
EOF
	run "$n" setup meson setup "$WORK/$n/_build" "$WORK/$n" --cross-file "$WORK/cross.txt" \
		--prefix=/usr --libdir=lib --sysconfdir=/etc --localstatedir=/var --buildtype=release "$@"
	run "$n" build ninja -C "$WORK/$n/_build" -j"$JOBS"
	run "$n" install env DESTDIR="$SYSROOT" meson install -C "$WORK/$n/_build" --no-rebuild
}

do_vte() {
	tree $LZ4
	l=$WORK/$n/lib
	run "$n" build cc -shared -Wl,-soname,liblz4.so.1 -o "$l/liblz4.so.${LZ4#*-}" \
		"$l/lz4.c" "$l/lz4hc.c" "$l/lz4frame.c" "$l/xxhash.c"
	cp "$l/liblz4.so.${LZ4#*-}" "$SYSROOT/usr/lib/"
	ln -sf "liblz4.so.${LZ4#*-}" "$SYSROOT/usr/lib/liblz4.so.1"
	ln -sf liblz4.so.1 "$SYSROOT/usr/lib/liblz4.so"
	cp "$l/lz4.h" "$l/lz4hc.h" "$l/lz4frame.h" "$SYSROOT/usr/include/"
	sed -e 's|@PREFIX@|/usr|;s|@LIBDIR@|/usr/lib|;s|@INCLUDEDIR@|/usr/include|' \
		-e "s|@VERSION@|${LZ4#*-}|" "$l/liblz4.pc.in" > "$SYSROOT/usr/lib/pkgconfig/liblz4.pc"
	meson_pkg $VTE -Dgir=false -Dvapi=false -Dgnutls=false -Dicu=false -D_systemd=false \
		-Dgtk3=true -Dgtk4=false -Ddocs=false
}
do_terminal() { meson_pkg $TERMINAL -Dx11=enabled -Dwayland=disabled -Dgtk-layer-shell=disabled -Dlibutempter=disabled; }

do_mime() {
	rm -rf "$OUT/usr/share/mime"
	mkdir -p "$OUT/usr/share/mime/packages"
	cp "$SRC/$MIME/data/freedesktop.org.xml.in" "$OUT/usr/share/mime/packages/freedesktop.org.xml"
	update=update-mime-database
	if ! command -v $update > /dev/null && [ "$(uname -s)" = PrismOS ]; then
		update=$WORK/mime/$update
		mkdir -p "$WORK/mime"
		printf '#define PACKAGE "%s"\n#define VERSION "%s"\n' "${MIME%-*}" "${MIME##*-}" > "$WORK/mime/config.h"
		# shellcheck disable=SC2046
		run mime build c++ -std=c++17 -O2 -I"$WORK/mime" "$SRC/$MIME/src/update-mime-database.cpp" -o "$update" \
			$(pkg-config --cflags --libs glib-2.0 libxml-2.0)
	fi
	run mime update "$update" "$OUT/usr/share/mime"
	say mime "$MIME: $(wc -l < "$OUT/usr/share/mime/types") types"
}

do_thunar() {
	auto_pkg $THUNAR --enable-introspection=no --disable-gudev --disable-notifications \
		--enable-exif=no --enable-pcre2=yes --disable-gtk-doc
}
do_xfdesktop() {
	auto_pkg $YAML
	auto_pkg $XFDESKTOP --enable-file-icons --enable-x11 --disable-wayland --enable-thunarx --disable-notifications \
		--with-default-backdrop-filename=/usr/share/backgrounds/xfce/xfce-x.png
}
do_sourceview() { meson_pkg $SOURCEVIEW -Dgir=false -Dvapi=false; }
do_mousepad() {
	# compiled in: the path in the image, not the one in the sysroot
	export FIX="/^gio_schemasdir = /,/^)/c\\gio_schemasdir = '/usr/share/glib-2.0/schemas'"
	meson_pkg $MOUSEPAD -Dgtksourceview4=enabled -Dpolkit=disabled -Dgspell-plugin=disabled \
		-Dshortcuts-plugin=enabled -Dtest-plugin=disabled
}
do_geany() { auto_pkg $GEANY --enable-vte --disable-html-docs --disable-pdf-docs; }
do_taskmanager() { auto_pkg $TASKMANAGER --enable-wnck3; }
do_ristretto() {
	auto_pkg $LIBEXIF --disable-docs
	meson_pkg $RISTRETTO -Dlibx11=enabled
}
do_tumbler() {
	auto_pkg $TUMBLER --disable-gtk-doc --disable-cover-thumbnailer --disable-desktop-thumbnailer \
		--disable-ffmpeg-thumbnailer --disable-gepub-thumbnailer --disable-gstreamer-thumbnailer \
		--disable-odf-thumbnailer --disable-poppler-thumbnailer --disable-raw-thumbnailer
}

PROGRAMS="xfce4-terminal thunar Thunar thunar-settings xfdesktop xfdesktop-settings mousepad geany xfce4-taskmanager ristretto"

do_image() {
	s=$SYSROOT/usr
	mkdir -p "$OUT/usr/bin" "$OUT/usr/lib" "$OUT/usr/share/applications" \
		"$OUT/usr/share/dbus-1/services" "$OUT/usr/share/glib-2.0/schemas" "$OUT/etc/xdg"
	for p in $PROGRAMS; do cp "$s/bin/$p" "$OUT/usr/bin/"; done
	# the libraries themselves come with every *.so* of the sysroot (image.mk)
	for d in geany mousepad thunarx-3 Thunar tumbler-1; do
		rm -rf "$OUT/usr/lib/$d"; cp -a "$s/lib/$d" "$OUT/usr/lib/"
	done
	# GLib starts the program of a file through it
	mkdir -p "$OUT/usr/libexec"
	cp "$s/libexec/gio-launch-desktop" "$OUT/usr/libexec/"
	cp "$s/bin/gio" "$OUT/usr/bin/"
	for d in geany gtksourceview-4 xfce4/terminal pixmaps/xfdesktop; do
		[ -d "$s/share/$d" ] || continue
		rm -rf "$OUT/usr/share/$d"; mkdir -p "$(dirname "$OUT/usr/share/$d")"
		cp -a "$s/share/$d" "$OUT/usr/share/$d"
	done
	for f in xfce4-terminal xfce4-terminal-settings thunar thunar-settings thunar-bulk-rename \
		 xfce-backdrop-settings org.xfce.mousepad org.xfce.mousepad-settings geany \
		 xfce4-taskmanager org.xfce.ristretto; do
		cp "$s/share/applications/$f.desktop" "$OUT/usr/share/applications/"
	done
	cp "$s/share/glib-2.0/schemas/org.xfce.mousepad.gschema.xml" "$OUT/usr/share/glib-2.0/schemas/"
	cp "$PORT/root/usr/share/glib-2.0/schemas"/*.override "$s/share/glib-2.0/schemas/"
	glib-compile-schemas --targetdir="$OUT/usr/share/glib-2.0/schemas" "$s/share/glib-2.0/schemas"
	cp "$s/share/dbus-1/services/org.xfce.FileManager.service" "$s"/share/dbus-1/services/org.xfce.Thunar*.service "$s"/share/dbus-1/services/org.xfce.Tumbler*.service \
		"$OUT/usr/share/dbus-1/services/"
	sed -i '/^SystemdService/d' "$OUT"/usr/share/dbus-1/services/*.service
	cp -a "$SYSROOT/etc/xdg/Thunar" "$SYSROOT/etc/xdg/tumbler" "$OUT/etc/xdg/"
	cp -a "$PORT/root/." "$OUT/"
	# mimeinfo.cache, as update-desktop-database writes it
	(cd "$OUT/usr/share/applications" && awk -F= 'FNR == 1 { main = 0 }
			/^\[/ { main = $0 == "[Desktop Entry]" }
			main && $1 == "MimeType" {
				n = split($2, t, ";")
				for (i = 1; i <= n; i++) if (t[i] != "") print t[i], FILENAME
			}' *.desktop | LC_ALL=C sort -u | awk 'BEGIN { printf "[MIME Cache]" }
			$1 != last { printf "\n%s=", $1; last = $1 }
			{ printf "%s;", $2 }
			END { print "" }' > mimeinfo.cache)
	say image "$(du -sh "$OUT" | cut -f1) in build/xfce-apps-out/root"
}

do_verify() {
	for mod in vte-2.91 gtksourceview-4 thunarx-3 libexif; do
		v=$(pkg-config --modversion "$mod") || die "verify: no $mod.pc"
		say verify "$mod $v"
	done
	for f in $(cd "$OUT/usr/bin" && ls | sed "s|^|$OUT/usr/bin/|") \
		 $(find "$OUT/usr/lib" "$SYSROOT/usr/lib/libvte-2.91.so.0" "$SYSROOT/usr/lib/libgtksourceview-4.so.0" \
			"$SYSROOT/usr/lib/libgeany.so.0" "$SYSROOT/usr/lib/libthunarx-3.so.0" -name '*.so*'); do
		! "$TARGET-readelf" -V "$f" 2>/dev/null | grep -q GLIBC_ || die "verify: $f uses a library of the host"
		for l in $("$TARGET-readelf" -d "$f" 2>/dev/null | sed -n 's/.*NEEDED.*\[\(.*\)\]/\1/p'); do
			[ -e "$SYSROOT/usr/lib/$l" ] || [ -e "$PREFIX/$TARGET/usr/lib/$l" ] || [ -e "$PREFIX/$TARGET/lib/$l" ] \
				|| die "verify: $f needs $l, which is nowhere"
		done
	done
	for f in usr/share/mime/mime.cache usr/share/applications/mimeinfo.cache usr/share/geany/filetype_extensions.conf \
		 usr/share/gtksourceview-4/language-specs/c.lang usr/lib/thunarx-3/thunar-uca.so usr/libexec/gio-launch-desktop; do
		[ -s "$OUT/$f" ] || die "verify: $OUT/$f is missing"
	done
}

case " all $STAGES " in *" $STAGE "*) ;; *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;; esac
[ "$STAGE" != all ] || STAGE=$STAGES
for s in $STAGE; do ("do_$s"); done
