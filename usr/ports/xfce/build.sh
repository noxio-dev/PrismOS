#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# XFCE's desktop on top of `make xfwm4`: the panel, the settings, the menu.
#
#   garcon     4.20.0   the applications menu
#   exo        4.20.0   XFCE's older widgets, exo-open
#   display    libdisplay-info 0.2.0      reads what a monitor says of itself
#   windowing  libxfce4windowing 4.20.7   windows and workspaces (X11 only)
#   panel      xfce4-panel 4.20.9
#   settings   xfce4-settings 4.20.5      xfsettingsd and the settings windows
#   wallpaper  xfce-x, from xfdesktop 4.20.3 (which is not built)
#   icons      hicolor 0.18, elementary-xfce 0.23 (drawn as PNG: no SVG here)
#
# Everything installs with --prefix=/usr into the shared port sysroot,
# build/xorg-native/sysroot; build/xfce-out/root is what the image takes from
# it, with the icons and usr/ports/xfce/root.
#
# Usage:
#   sh usr/ports/xfce/build.sh               # every stage, in order
#   sh usr/ports/xfce/build.sh stage <name>  # one stage
#   sh usr/ports/xfce/build.sh list
#
# Host tools: those of usr/ports/xfwm4, rsvg-convert,
# gtk-encode-symbolic-svg and gtk-update-icon-cache.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
TARGET=x86_64-prismos
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/xfce-native
OUT=$REPO/build/xfce-out/root
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "fetch garcon exo display windowing panel settings icons image verify"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

DYNCC=$WORK/hostbin/cc	# shared-cc of xfwm4, see below
GARCON=garcon-4.20.0
EXO=exo-4.20.0
DISPLAYINFO=libdisplay-info-0.2.0
WINDOWING=libxfce4windowing-4.20.7
PANEL=xfce4-panel-4.20.9
XFDESKTOP=xfdesktop-4.20.3
SETTINGS=xfce4-settings-4.20.5
HICOLOR=hicolor-icon-theme-0.18
ICONS=elementary-xfce-0.23
say() { printf '[xfce/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xfce: $*" >&2; exit 1; }

[ -x "$PREFIX/bin/$TARGET-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
[ -f "$SYSROOT/usr/lib/libxfce4ui-2.so" ] || die "no libxfce4ui in $SYSROOT -- run \`make xfwm4\` first"

# the scripts of our GLib, before the host's
mkdir -p "$WORK/hostbin"
for t in glib-mkenums glib-genmarshal gdbus-codegen; do
	rm -f "$WORK/hostbin/$t"	# not a link: gdbus-codegen finds its modules by its path
	printf '#!/bin/sh\nexec python3 "%s" "$@"\n' "$SYSROOT/usr/bin/$t" > "$WORK/hostbin/$t"
	chmod +x "$WORK/hostbin/$t"
done
# without -lm: it is in our libc, and a plugin would find the host's libm.so.6
cat > "$WORK/hostbin/cc" <<EOF
#!/bin/sh
n=\$#
while [ "\$n" -gt 0 ]; do
	a=\$1; shift; n=\$((n - 1))
	[ "\$a" = -lm ] || set -- "\$@" "\$a"
done
exec "$REPO/usr/ports/xfwm4/shared-cc" "\$@"
EOF
chmod +x "$WORK/hostbin/cc"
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
	fetch 7fb8517c12309ca4ddf8b42c34bc0c315e38ea077b5442bfcc4509415feada8f $GARCON.tar.bz2 $x/garcon/4.20/$GARCON.tar.bz2
	fetch 4277f799245f1efde01cd917fd538ba6b12cf91c9f8a73fe2035fd5456ec078d $EXO.tar.bz2 $x/exo/4.20/$EXO.tar.bz2
	fetch 01320b279648ab5b13263f8d260bc5958be599e1eaac77c4503598dfcf96c8bb $WINDOWING.tar.bz2 $x/libxfce4windowing/4.20/$WINDOWING.tar.bz2
	fetch eb73df143602e8694c40b75bf7161427803d417b15e7503d894b6370c71b0421 $PANEL.tar.bz2 $x/xfce4-panel/4.20/$PANEL.tar.bz2
	fetch 165a986bb2f6efa25a3829f01ab6e9e92fe1b82dad141844adc18eb05f8d5c38 $XFDESKTOP.tar.bz2 $x/xfdesktop/4.20/$XFDESKTOP.tar.bz2
	fetch a5fbe0e511cce29d603320ade575ad4001bd570e60f37760233237ba478affe8 $SETTINGS.tar.bz2 $x/xfce4-settings/4.20/$SETTINGS.tar.bz2
	fetch 5a2f002a16f42dd3540c8846f80a90b8f4bdcd067a94b9d2087bc2feae974176 $DISPLAYINFO.tar.xz \
		https://gitlab.freedesktop.org/emersion/libdisplay-info/-/releases/0.2.0/downloads/$DISPLAYINFO.tar.xz
	fetch db0e50a80aa3bf64bb45cbca5cf9f75efd9348cf2ac690b907435238c3cf81d7 $HICOLOR.tar.xz \
		https://icon-theme.freedesktop.org/releases/$HICOLOR.tar.xz
	fetch 2f4e6b6e4e46692c18c2f41cf7b7c9a2bac4433d5528e98c8a301631c5b285d2 $ICONS.tar.gz \
		https://github.com/shimmerproject/elementary-xfce/archive/refs/tags/v${ICONS##*-}.tar.gz
	say fetch "sources ready"
}

# ---- building -----------------------------------------------------------------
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
		GDBUS_CODEGEN="$WORK/hostbin/gdbus-codegen" GLIB_GENMARSHAL="$WORK/hostbin/glib-genmarshal" \
		GLIB_MKENUMS="$WORK/hostbin/glib-mkenums" \
		GLIB_COMPILE_RESOURCES="$(command -v glib-compile-resources)" \
		./configure --build="$(sh "$REPO/usr/ports/toolchain/guess.sh" ./config.guess)" --host=$TARGET --prefix=/usr \
		--sysconfdir=/etc --localstatedir=/var --libexecdir=/usr/libexec \
		--enable-shared --disable-static --disable-dependency-tracking \
		--disable-nls --disable-linker-opts --enable-introspection=no --enable-vala=no "$@"
	# prism-cc puts --whole-archive after the archives (see ports/xcore)
	sed -i 's/^whole_archive_flag_spec=.*/whole_archive_flag_spec=""/' libtool
	# glib-2.0.pc names the tool of the sysroot, a PrismOS program
	set -- GLIB_COMPILE_RESOURCES="$(command -v glib-compile-resources)"
	run "$n" build make -j"$JOBS" "$@"
	run "$n" install make install DESTDIR="$SYSROOT" "$@"
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} +
}

do_garcon() { auto_pkg $GARCON; }
do_exo() { auto_pkg $EXO; }
do_display() {
	cat > "$WORK/cross.txt" <<EOF
[binaries]
c = '$DYNCC'
ar = '$PREFIX/bin/$TARGET-ar'
strip = '$PREFIX/bin/$TARGET-strip'
pkg-config = 'pkg-config'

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
	rm -rf "$WORK/display-build"
	say display "$DISPLAYINFO"
	# the table of the makers of monitors: hwdata's, kept here
	sed -i -e "s|files('[^']*pnp.ids')|files('$REPO/usr/ports/xfce/pnp.ids')|" \
		-e "s|^dep_hwdata = .*|dep_hwdata = disabler()|" -e "s|^if dep_hwdata.found()|if false|" \
		"$SRC/$DISPLAYINFO/meson.build"
	run display setup meson setup "$WORK/display-build" "$SRC/$DISPLAYINFO" --cross-file "$WORK/cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release
	run display build ninja -C "$WORK/display-build" -j"$JOBS"
	run display install env DESTDIR="$SYSROOT" meson install -C "$WORK/display-build" --no-rebuild
}

do_windowing() { auto_pkg $WINDOWING --enable-x11 --disable-wayland; }
do_panel() { auto_pkg $PANEL --enable-x11 --disable-wayland --disable-gtk-layer-shell --disable-dbusmenu-gtk3; }

do_settings() {
	auto_pkg $SETTINGS --enable-x11 --disable-wayland --enable-xrandr --enable-xcursor \
		--disable-xorg-libinput --disable-libxklavier --disable-libnotify \
		--disable-gtk-layer-shell --disable-upower-glib --disable-colord
}

do_icons() {
	i=$OUT/usr/share/icons
	mkdir -p "$i/hicolor"
	cp "$SRC/$HICOLOR/index.theme" "$i/hicolor/"
	say icons "$ICONS: $(python3 "$REPO/usr/ports/xfce/icons.py" "$SRC/$ICONS/elementary-xfce" "$i/elementary-xfce")"
	cp "$SRC/$ICONS/LICENSE" "$SRC/$ICONS/AUTHORS" "$i/elementary-xfce/"
	gtk-update-icon-cache -q -f "$i/elementary-xfce"
}

do_image() {
	mkdir -p "$OUT/usr/bin" "$OUT/usr/lib/gtk-3.0/modules" "$OUT/usr/share" "$OUT/etc/xdg"
	for p in exo-open exo-desktop-item-edit xfce4-panel xfce4-popup-applicationsmenu xfce4-popup-windowmenu \
		 xfce4-popup-directorymenu xfsettingsd xfce4-settings-manager xfce4-settings-editor \
		 xfce4-appearance-settings xfce4-display-settings xfce4-keyboard-settings \
		 xfce4-mouse-settings xfce4-accessibility-settings xfce4-mime-settings \
		 xfce4-mime-helper xfce4-find-cursor; do
		cp "$SYSROOT/usr/bin/$p" "$OUT/usr/bin/"
	done
	cp "$SYSROOT/usr/lib/gtk-3.0/modules/libxfsettingsd-gtk-settings-sync.so" "$OUT/usr/lib/gtk-3.0/modules/"
	for d in applications desktop-directories pixmaps xfce4; do
		rm -rf "$OUT/usr/share/$d"
		cp -a "$SYSROOT/usr/share/$d" "$OUT/usr/share/"
	done
	# launchers of programs that are not here
	for d in mail-reader web-browser file-manager; do
		rm -f "$OUT/usr/share/applications/xfce4-$d.desktop"
	done
	cp -a "$SYSROOT/etc/xdg/menus" "$SYSROOT/etc/xdg/xfce4" "$OUT/etc/xdg/"
	sed -i 's/\(name="IconThemeName".*value="\)[^"]*/\1elementary-xfce/' \
		"$OUT/etc/xdg/xfce4/xfconf/xfce-perchannel-xml/xsettings.xml"
	# XFCE's default wallpaper, all we take from xfdesktop for now
	rm -rf "$OUT/usr/share/backgrounds"
	mkdir -p "$OUT/usr/share/backgrounds/xfce"
	rsvg-convert -w 1920 -o "$OUT/usr/share/backgrounds/xfce/xfce-x.png" "$SRC/$XFDESKTOP/backgrounds/xfce-x.svg"
	cp -a "$REPO/usr/ports/xfce/root/." "$OUT/"
	say image "$(du -sh "$OUT" | cut -f1) in build/xfce-out/root"
}

do_verify() {
	for mod in garcon-1 garcon-gtk3-1 exo-2 libxfce4windowing-0 libxfce4windowingui-0 libxfce4panel-2.0; do
		v=$(pkg-config --modversion "$mod") || die "verify: no $mod.pc"
		say verify "$mod $v"
	done
	for f in $(find "$SYSROOT/usr/lib/xfce4" "$OUT/usr/bin" "$OUT/usr/lib" "$SYSROOT/usr/lib/libdisplay-info.so" \
		"$SYSROOT/usr/lib/libexo-2.so" "$SYSROOT"/usr/lib/libgarcon*.so "$SYSROOT"/usr/lib/libxfce4*.so -type f -o -name '*.so'); do
		if "$TARGET-readelf" -V "$f" 2>/dev/null | grep -q GLIBC_; then die "verify: $f uses a library of the host"; fi
	done
	for f in applicationsmenu tasklist clock pager launcher systray; do
		[ -f "$SYSROOT/usr/lib/xfce4/panel/plugins/lib$f.so" ] || die "verify: no panel plugin $f"
	done
	for f in usr/bin/xfce4-panel usr/bin/xfsettingsd usr/bin/xfce-session \
		 etc/xdg/menus/xfce-applications.menu usr/share/icons/elementary-xfce/icon-theme.cache; do
		[ -e "$OUT/$f" ] || die "verify: $OUT/$f is missing"
	done
	for f in usr/bin/xfce4-panel usr/bin/xfsettingsd; do
		"$TARGET-readelf" -d "$OUT/$f" | grep -q 'NEEDED.*libglib-2.0.so' || die "verify: $f has no shared GLib"
	done
}

case "$STAGE" in
	all) for s in fetch garcon exo display windowing panel settings icons image verify; do (do_$s); done ;;
	fetch|garcon|exo|display|windowing|panel|settings|icons|image|verify) do_$STAGE ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
