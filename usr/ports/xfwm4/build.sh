#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# xfwm4, XFCE's window manager, on top of `make gtk3`.
#
#   util    libxfce4util 4.20.1
#   xfconf  4.20.0   the settings: libxfconf, xfconfd (a D-Bus service),
#                    xfconf-query
#   ui      libxfce4ui 4.20.3   (and libxfce4kbd-private)
#   wnck    libwnck 43.3
#   xfwm4   4.20.0   with its compositor, drawn with XRender: no GLX (Mesa is
#                    software here) and no startup notification
#
# Everything installs with --prefix=/usr into the shared port sysroot,
# build/xorg-native/sysroot.
#
# Usage:
#   sh usr/ports/xfwm4/build.sh               # every stage, in order
#   sh usr/ports/xfwm4/build.sh stage <name>  # one stage
#   sh usr/ports/xfwm4/build.sh list
#
# Host tools: those of usr/ports/gtk3, and gdk-pixbuf-csource.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
TARGET=x86_64-prismos
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/xfwm4-native
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "fetch util xfconf ui wnck xfwm4 verify"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

DYNCC=$REPO/usr/ports/xfwm4/shared-cc
UTIL=libxfce4util-4.20.1
XFCONF=xfconf-4.20.0
UI=libxfce4ui-4.20.3
WNCK=libwnck-43.3
XFWM=xfwm4-4.20.0
say() { printf '[xfwm4/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xfwm4: $*" >&2; exit 1; }

[ -x "$PREFIX/bin/$TARGET-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
[ -f "$SYSROOT/usr/lib/libgtk-3.so" ] || die "no GTK3 in $SYSROOT -- run \`make gtk3\` first"

# the scripts of our GLib, before the host's
mkdir -p "$WORK/hostbin"
for t in glib-mkenums glib-genmarshal gdbus-codegen; do
	rm -f "$WORK/hostbin/$t"	# not a link: gdbus-codegen finds its modules by its path
	printf '#!/bin/sh\nexec python3 "%s" "$@"\n' "$SYSROOT/usr/bin/$t" > "$WORK/hostbin/$t"
	chmod +x "$WORK/hostbin/$t"
done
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
	x=https://archive.xfce.org/src/xfce
	mkdir -p "$SRC"
	fetch 84bfc4daab9e466193540c3665eee42b2cf4d24e3f38fc3e8d1e0a2bebe3b8f1 $UTIL.tar.bz2 $x/libxfce4util/4.20/$UTIL.tar.bz2
	fetch 8bc43c60f1716b13cf35fc899e2a36ea9c6cdc3478a8f051220eef0f53567efd $XFCONF.tar.bz2 $x/xfconf/4.20/$XFCONF.tar.bz2
	fetch 86cd6de5d2096887115dbe1e3fb1f678566f577f3393e6788f17e90eef91b620 $UI.tar.bz2 $x/libxfce4ui/4.20/$UI.tar.bz2
	fetch a58b63e49397aa0d8d1dcf0636be93c8bb5926779aef5165e0852890190dcf06 $XFWM.tar.bz2 $x/xfwm4/4.20/$XFWM.tar.bz2
	fetch 6af8ac41a8f067ade1d3caaed254a83423b5f61ad3f7a460fcacbac2e192bdf7 $WNCK.tar.xz \
		https://download.gnome.org/sources/libwnck/43/$WNCK.tar.xz
	say fetch "sources ready"
}

# ---- the two ways to build ----------------------------------------------------
run() { # name step command...
	n=$1; st=$2; shift 2
	"$@" > "$WORK/$n-$st.log" 2>&1 \
		|| { tail -n 60 "$WORK/$n-$st.log" >&2; die "$n: $st failed (log: $WORK/$n-$st.log)"; }
}

auto_pkg() { # source-dir configure-option...
	d=$1; n=${1%-*}; shift
	rm -rf "${WORK:?}/$n"
	cp -Rp "$SRC/$d" "$WORK/$n"	# -p: a newer aclocal.m4 would ask for automake
	chmod -R u+w "$WORK/$n"
	if [ -f "$REPO/usr/ports/xfwm4/$d.patch" ]; then
		run "$n" patch patch -d "$WORK/$n" -p1 -i "$REPO/usr/ports/xfwm4/$d.patch"
	fi
	# config.sub and libtool learn prismos, as in the X ports
	for sub in $(find "$WORK/$n" -name config.sub); do
		cp "$SRC/libX11-1.8.10/config.sub" "$sub"
	done
	sed -i -e 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g' \
		-e '/prismos/!s/linux\*)/linux*|prismos*)/g' \
		-e '/prismos/!s/linux\* |/linux* | prismos* |/g' "$WORK/$n/configure"
	cd "$WORK/$n"
	say "$n" "$d"
	run "$n" configure env CC="$DYNCC" AR="$TARGET-ar" RANLIB="$TARGET-ranlib" \
		NM="$TARGET-nm" STRIP="$TARGET-strip" CFLAGS="-O2 -fPIC" \
		CPPFLAGS="-I$SYSROOT/usr/include" LDFLAGS="-L$SYSROOT/usr/lib" \
		GDBUS_CODEGEN="$WORK/hostbin/gdbus-codegen" \
		./configure --build="$(sh "$REPO/usr/ports/toolchain/guess.sh" ./config.guess)" --host=$TARGET --prefix=/usr \
		--sysconfdir=/etc --localstatedir=/var --libexecdir=/usr/libexec \
		--enable-shared --disable-static --disable-dependency-tracking \
		--disable-nls --disable-linker-opts --enable-introspection=no --enable-vala=no "$@"
	# prism-cc puts --whole-archive after the archives (see ports/xcore)
	sed -i 's/^whole_archive_flag_spec=.*/whole_archive_flag_spec=""/' libtool
	run "$n" build make -j"$JOBS"
	run "$n" install make install DESTDIR="$SYSROOT"
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} +
}

do_util() { auto_pkg $UTIL; }

do_xfconf() { auto_pkg $XFCONF --disable-gsettings-backend; }

do_ui() {
	auto_pkg $UI --enable-x11 --disable-wayland --disable-libsm --disable-startup-notification \
		--disable-glibtop --disable-epoxy --disable-gudev --disable-gladeui2 \
		--with-vendor-info=PrismOS
}

do_wnck() {
	cat > "$WORK/wnck-cross.txt" <<EOF
[binaries]
c = '$DYNCC'
ar = '$PREFIX/bin/$TARGET-ar'
ranlib = '$PREFIX/bin/$TARGET-ranlib'
strip = '$PREFIX/bin/$TARGET-strip'
nm = '$PREFIX/bin/$TARGET-nm'
pkg-config = 'pkg-config'
glib-mkenums = '$SYSROOT/usr/bin/glib-mkenums'
glib-genmarshal = '$SYSROOT/usr/bin/glib-genmarshal'
glib-compile-resources = '$(command -v glib-compile-resources)'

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
	rm -rf "$WORK/wnck-build"
	say wnck "$WNCK"
	run wnck setup meson setup "$WORK/wnck-build" "$SRC/$WNCK" --cross-file "$WORK/wnck-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release --wrap-mode=nodownload \
		-Ddefault_library=shared -Dstartup_notification=disabled \
		-Dintrospection=disabled -Dgtk_doc=false -Dinstall_tools=false
	run wnck build ninja -C "$WORK/wnck-build" -j"$JOBS"
	run wnck install env DESTDIR="$SYSROOT" meson install -C "$WORK/wnck-build" --no-rebuild
}

do_xfwm4() {
	auto_pkg $XFWM --enable-compositor --enable-xi2 --enable-randr --enable-render \
		--enable-xsync --disable-xpresent --disable-epoxy --disable-startup-notification
	python3 "$REPO/usr/ports/xfwm4/defaults.py" \
		"$SYSROOT/etc/xdg/xfce4/xfconf/xfce-perchannel-xml" \
		"$SYSROOT/usr/share/xfwm4/defaults" "$SRC/$XFWM/src/settings.c"
}

do_verify() {
	for mod in libxfce4util-1.0 libxfconf-0 libxfce4ui-2 libxfce4kbd-private-3 libwnck-3.0; do
		v=$(pkg-config --modversion "$mod") || die "verify: no $mod.pc"
		say verify "$mod $v"
	done
	for f in usr/bin/xfwm4 usr/bin/xfwm4-settings usr/bin/xfconf-query \
		 usr/lib/xfce4/xfconf/xfconfd usr/share/xfwm4/defaults \
		 etc/xdg/xfce4/xfconf/xfce-perchannel-xml/xfwm4.xml \
		 usr/share/dbus-1/services/org.xfce.Xfconf.service; do
		[ -e "$SYSROOT/$f" ] || die "verify: $SYSROOT/$f is missing"
	done
	"$TARGET-readelf" -d "$SYSROOT/usr/bin/xfwm4" > "$WORK/needed.txt"
	for l in libglib-2.0 libgtk-3 libxfconf-0; do
		grep -q "NEEDED.*$l.so" "$WORK/needed.txt" || die "verify: xfwm4 has no shared $l"
	done
	say verify "xfwm4, xfconfd and their data are in place"
}

case "$STAGE" in
	all) for s in fetch util xfconf ui wnck xfwm4 verify; do (do_$s); done ;;
	fetch|util|xfconf|ui|wnck|xfwm4|verify) do_$STAGE ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
