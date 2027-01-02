#- Disk images (ESP, ext4 root, dev, data, ISO)

# ---- P1 (ESP) and P3 (ext4 root) trees -------------------------------------------

# P1: minimal FAT ESP - only the UEFI stub the firmware launches.
esp: $B/esp.stamp
$B/esp.stamp: $B/loader.efi
	rm -rf $B/esp
	mkdir -p $B/esp/EFI/BOOT
	cp $B/loader.efi $B/esp/EFI/BOOT/BOOTX64.EFI
	touch $@

TERMINFO_SRC := $B/ncurses-src/ncurses-6.6/misc/terminfo.src
TERMINFO_ENTRIES := xterm,xterm-256color,xterm-color,linux,screen,screen-256color,tmux,tmux-256color,vt100,vt220,ansi,dumb

# P3: ext4 root, read by the loader (boot tree) and the kernel (root fs).
root: $B/root.stamp
# The root tree is usr-merged (phase 3.3): the binaries live in /usr/bin
# -- the packages (tools/prism.py installs them, stripped from
# build/pkg-out, at each manifest's [install] path) plus the dynamic
# proof hello-dyn and the not-an-ELF sample -- and the shared half in
# /usr/lib: ld.so (the interpreter the kernel's PT_INTERP handling loads
# at USER_INTERP_BASE) and libc.so (the library ld.so maps with file
# mmap).  The root carries the four /usr-merge symlinks -- bin and sbin
# -> usr/bin, lib and lib64 -> usr/lib -- and the kernel's path walk
# follows symlinks end to end, so the /bin/<prog> of `exec` and the
# /lib/ld.so of PT_INTERP change nothing but their spelling.  /tmp is
# here as well: the tmpfs the kernel mounts on it at boot needs an
# existing directory (1777, the classic /tmp).  Stripped: the kernel
# reads whole files (MAX_ELF_FILE is 4 MiB) and the debug sections buy
# it nothing.
ROOTFS_FILES := $(shell find usr/rootfs -type f | sort)
# The root state records the WAD spell-out: a 1995-vintage IWAD (the
# zip carries its own date) reads older than this stamp, so a first
# `make DOOM_WAD=...` would otherwise look up to date without ever
# copying.  The file holds the last value; a change re-runs the root.
$B/root.wad: FORCE
	@echo '$(DOOM_WAD)' > $@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
# The OpenSSH opt-in is recorded the same way: toggling WITH_OPENSSH must
# re-run the root, not keep whatever the previous run happened to copy.
$B/root.curl: FORCE
	@echo 'WITH_CURL=$(WITH_CURL)' > $@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
$B/root.git: FORCE
	@echo 'WITH_GIT=$(WITH_GIT)' > $@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
$B/root.openssh: FORCE
	@echo 'WITH_OPENSSH=$(WITH_OPENSSH)' > $@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
.PHONY: FORCE
FORCE:

$B/root.stamp: $B/kernel $(KMODS) sys/modules/include/prismos/module.h $(wildcard sys/boot/lua/*.lua) $(wildcard sys/boot/conf/*) \
	$(HELLO_DYN) $(DLTEST) $(DLPLUG_SO) $B/pkgs.stamp $B/binutils.stamp $B/busybox.stamp $B/nano.stamp $B/htop.stamp $B/btop.stamp $B/cxx.stamp $B/userland.stamp $B/bash.stamp $B/gcc-native.stamp $B/cpython.stamp \
	$(DOOM_WAD) $B/root.wad $(ROOTFS_FILES) $B/linux-rootfs.stamp tools/gcc-specs.sh tools/rcrt1.S tools/prkg.py
	rm -rf $B/root
	mkdir -p $B/root/boot/lua $B/root/boot/defaults $B/root/boot/kernel \
                 $B/root/dev $B/root/etc $B/root/proc $B/root/sys $B/root/tmp \
                 $B/root/usr/bin $B/root/usr/lib
	chmod 1777 $B/root/tmp
	# The hand-edited files live in usr/rootfs/ and are copied verbatim, before
	# the packages land on top: /etc/passwd + group (the identity lookups a
	# libc's getpwnam serves, root only), the motd, the profile a login ash
	# reads (the PATH walks the usr-merge first, the prompt is the session's
	# own spelling), /etc/rc (the start-up script init runs) and the notelf
	# sample.  /proc is created above: the procfs the kernel mounts on it
	# needs the directory.  usr/rootfs/README.md documents the directory and
	# stays out of the image.
	cp -a usr/rootfs/. $B/root/
	rm -f $B/root/README.md
	cp sys/boot/lua/*.lua $B/root/boot/lua/
	cp sys/boot/conf/defaults-loader.conf $B/root/boot/defaults/loader.conf
	cp sys/boot/conf/loader.conf $B/root/boot/loader.conf
	cp $B/kernel $B/root/boot/kernel/kernel
	$(PYTHON) tools/prism.py install --all --dest $B/root
	# The kernel modules, by kernel version, and the names of their tool.
	mkdir -p $B/root/usr/lib/modules/$(KVERSION)
	cp $(KMODS) $B/root/usr/lib/modules/$(KVERSION)/
	for a in insmod rmmod lsmod modprobe modinfo; do ln -sf kmod $B/root/usr/bin/$$a; done
	cp $(HELLO_DYN) $B/root/usr/bin/hello-dyn
	# dlopen proof: the host program and the plug-in it loads by path
	# (/usr/lib is where the rtld's default search path looks, too).
	cp $(DLTEST) $B/root/usr/bin/dltest
	cp $(DLPLUG_SO) $B/root/usr/lib/libdlplug.so
	# Phase 4.1: the binutils utilities, cross-built for x86_64-prismos --
	# the first tools the target itself owns, the seed of phase 5's
	# self-hosting.  Phase 5.1 adds `as` and `ld`: with them the target
	# assembles and links a program itself (tests/selfhost_test.py).
	# Stripped already: the cross strip did it at staging.
	cp $B/binutils-out/ar $B/binutils-out/ranlib $B/binutils-out/nm \
	   $B/binutils-out/objdump $B/binutils-out/strip \
	   $B/binutils-out/as $B/binutils-out/ld \
	   $B/binutils-out/readelf $B/binutils-out/objcopy $B/root/usr/bin/
	# Phase 5.1: the proof's inputs (an assembly source, a libc-linked object)
	mkdir -p $B/root/usr/share/prismos/selfhost
	cp $B/binutils-out/selfhost/* $B/root/usr/share/prismos/selfhost/
	# Phase 4.4: the build tools, straight into /usr/bin like on Linux: make,
	# pkg-config, the GNU diffutils / findutils, and coreutils as one binary
	# + a symlink per program.  They land BEFORE the busybox links below,
	# which skip every name already taken.
	cp $B/userland-out/make $B/userland-out/pkg-config $B/root/usr/bin/
	cp $B/userland-out/gnu/* $B/root/usr/bin/
	for a in $$(cat $B/userland-out/coreutils.list); do \
		ln -sf coreutils $B/root/usr/bin/$$a; \
	done
	# Phase 3.4: busybox, one static PIE, and the applets as symlinks --
	# `sh` among them, the name ash owns now (usr/pkg/sh stays as the
	# /usr/bin/minish test rig).  argv[0] is the whole dispatch: a
	# symlink called `ls` runs ls, one called `sh` runs ash.
	cp $B/busybox-out/busybox $B/root/usr/bin/busybox
	for a in $(BUSYBOX_APPLETS); do \
		[ -e $B/root/usr/bin/$$a ] || ln -s busybox $B/root/usr/bin/$$a; \
	done
	# Phase 4.2: nano on ncurses, the image's full-screen editor -- a
	# dynamic PIE: the curses layer travels with it as /usr/lib/
	# libncursesw.so.6, the image's first own DSO beside ld.so and
	# libc.so (the rtld's default paths look there), its file name
	# exactly the SONAME its DT_NEEDED record says.  The terminfo entry
	# (TERM=prism) travels beside it: ncurses looks the console up in
	# /usr/share/terminfo/<letter>/<name>.
	# Phase 4.3: C++.  cxxtest is a dynamic PIE needing three DSOs, all
	# in /usr/lib where the rtld's default paths look -- each file named
	# exactly the SONAME its DT_NEEDED record says: libstdc++.so.6 (the
	# C++ runtime, threads included), libgcc_s.so.1 (the ONE unwinder,
	# shared by the program and libstdc++ so exceptions cross them) and
	# libc.so beside them already.
	cp $B/cxx-out/cxxtest $B/root/usr/bin/cxxtest
	cp $B/cxx-out/libstdc++.so.6 $B/cxx-out/libgcc_s.so.1 $B/cxx-out/libm.so $B/root/usr/lib/
	# mlibc's real pthread/rt/dl code lives in libc.so; these DSOs are
	# empty compatibility stubs, but DSOs linked against -lpthread/-lrt
	# (libxshmfence, libevdev) record them in DT_NEEDED.
	cp $B/mlibc-shared/libpthread.so $B/mlibc-shared/librt.so $B/mlibc-shared/libdl.so $B/root/usr/lib/
	cp $B/ncurses-out/tic $B/root/usr/bin/tic
	cp $B/nano-out/nano $B/root/usr/bin/nano
	cp $B/nano-out/libncursesw.so.6 $B/root/usr/lib/libncursesw.so.6
	mkdir -p $B/root/usr/share/terminfo/p
	cp $B/nano-out/terminfo/p/prism $B/root/usr/share/terminfo/p/prism
	# Upstream process viewers: htop 3.5.3 and btop 1.4.8 as dynamic PIEs
	# on the same libncursesw.so.6 / libstdc++.so.6 already in /usr/lib.
	cp $B/htop-out/htop $B/root/usr/bin/htop
	cp $B/btop-out/btop $B/root/usr/bin/btop
	# The bash port: the real shell in /usr/bin/bash (the login shell
	# stays ash, /usr/bin/sh), and the termcap database its bundled
	# readline / termcap link reads for the prism console.
	cp $B/bash-out/bash $B/root/usr/bin/bash
	cp $B/bash-out/termcap $B/root/etc/termcap
	# The usual terminals beside the console's "prism": without them xterm
	# keeps TERM=prism (htop comes out garbled) and an ssh session from
	# elsewhere has no terminal at all.  bash reads the termcap copy.
	tic -x -o $B/root/usr/share/terminfo -e $(TERMINFO_ENTRIES) $(TERMINFO_SRC)
	for t in xterm xterm-256color linux screen-256color tmux-256color; do \
		infocmp -C -T -A $B/root/usr/share/terminfo $$t || exit 1; \
	done | grep -v '^#' >> $B/root/etc/termcap

	# CPython: the interpreter in /usr/bin, its stdlib in /usr/lib/python3.x
	# (prefix=/usr: getpath finds it from the executable's own directory).
	cp $B/cpython-out/python3 $B/root/usr/bin/python3
	ln -sf python3 $B/root/usr/bin/python
	cp -a $B/cpython-out/usr/lib/. $B/root/usr/lib/
	# The package manager, in Python (docs/PRKG.md).
	cp tools/prkg.py $B/root/usr/bin/prkg

	# Phase 5.2: native GCC compiler, drivers, libraries and headers.
	mkdir -p $B/root/usr
	cp -a $B/gcc-native-out/usr/. $B/root/usr/
	# ... and the sysroot it compiles against, in the NORMAL root too (what
	# the installer flashes is build/root, not build/root-dev): without
	# /usr/include, the crt sandwich, libc.a and libgcc the native gcc is
	# there but `#include <stdio.h>` fails.  Same content as devroot.sh's
	# header / libc / libgcc steps, ending with the native driver's specs.
	set -e; \
	CCX=$(TOOLCHAIN)/bin/x86_64-prismos-gcc; \
	GCCDIR=$$(dirname "$$($$CCX -print-libgcc-file-name)"); \
	GCCVER=$$($$CCX -dumpversion); \
	GCCDEV=$B/root/usr/lib/gcc/x86_64-prismos/$$GCCVER; \
	mkdir -p $B/root/usr/include $$GCCDEV; \
	cp -a $(SYSROOT)/usr/include/. $B/root/usr/include/; \
	cp sys/modules/include/prismos/module.h $B/root/usr/include/prismos/; \
	for f in Scrt1.o crt1.o rcrt1.o crti.o crtn.o libc.a libm.a libpthread.a \
	         libdl.a librt.a libutil.a libcrypt.a libresolv.a; do \
		[ -f $(SYSROOT)/usr/lib/$$f ] && cp -a $(SYSROOT)/usr/lib/$$f $B/root/usr/lib/$$f; \
	done; \
	for f in libgcc.a libgcc_eh.a libgcov.a crtbegin.o crtbeginS.o crtbeginT.o \
	         crtend.o crtendS.o crtfastmath.o; do \
		[ -f $$GCCDIR/$$f ] && cp -a $$GCCDIR/$$f $$GCCDEV/$$f; \
	done; \
	[ -d $$GCCDIR/include ] && cp -a $$GCCDIR/include $$GCCDEV/ || true; \
	for f in libstdc++.a libsupc++.a libstdc++.so libgcc_s.so; do \
		for d in $$GCCDIR $$GCCDIR/.. $(SYSROOT)/usr/lib $(TOOLCHAIN)/x86_64-prismos/lib; do \
			[ -f $$d/$$f ] && { cp -a $$d/$$f $B/root/usr/lib/$$f; break; }; \
		done; \
	done; \
	sh tools/gcc-specs.sh $$CCX $B/root; \
	for a in $B/root/usr/lib/*.a $$GCCDEV/*.a; do \
		[ -f $$a ] && $(TOOLCHAIN)/bin/x86_64-prismos-strip --strip-debug $$a 2>/dev/null || true; \
	done; \
	[ -f $B/root/usr/include/stdio.h ] || { echo "root: stdio.h missing from the sysroot (run make mlibc)"; exit 1; }; \
	mkdir -p $B/root/usr/share/prismos; \
	printf 'sysroot=/\ntarget=x86_64-prismos\ngcc=%s\nnative-gcc=yes\n' $$GCCVER > $B/root/usr/share/prismos/dev-image; \
	echo "  sysroot /usr/include + crt + libc.a + libgcc ($$GCCVER) in the root"

	# doom: the game lands in /usr/bin through usr/pkg/doom's manifest; its
	# data does not ride in the package -- the shareware IWAD is the
	# user's to supply (see DOOM_WAD above).  The port chdir()s to the
	# directory the copy lands in, which is where d_iwad.c's search
	# starts, and where the game's own saves land beside it.
	mkdir -p $B/root/usr/share/games/doom
	if [ -n "$(DOOM_WAD)" ]; then \
		cp "$(DOOM_WAD)" $B/root/usr/share/games/doom/doom1.wad; \
		echo "  doom   $(DOOM_WAD) -> /usr/share/games/doom/doom1.wad"; \
	else \
		echo "  doom   no IWAD in the tree: /usr/bin/doom runs without data"; \
		echo "         (drop doom1.wad here, or make DOOM_WAD=... root)"; \
	fi
	# OpenSSH (opt-in, make WITH_OPENSSH=1): the clients in /usr/bin, sshd in
	# /usr/sbin, its re-exec'd halves and sftp-server in /usr/libexec, the
	# `sshd` privsep account (uid 74, home /var/empty -- the empty directory
	# the pre-auth child is chrooted into) and a public-key-only sshd_config.
	# Appended here, not in usr/rootfs, so the default image and the tests
	# that read /etc/passwd are untouched.
	if [ "$(WITH_OPENSSH)" = 1 ]; then \
		mkdir -p $B/root/usr/sbin $B/root/usr/libexec $B/root/etc/ssh \
			$B/root/var/empty $B/root/var/run; \
		chmod 755 $B/root/var/empty; \
		cp $B/openssh-out/bin/* $B/root/usr/bin/; \
		cp $B/openssh-out/sbin/* $B/root/usr/sbin/; \
		cp $B/openssh-out/libexec/* $B/root/usr/libexec/; \
		chmod 755 $B/root/usr/sbin/sshd \
			$B/root/usr/libexec/sshd-session \
			$B/root/usr/libexec/sshd-auth \
			$B/root/usr/libexec/sftp-server; \
		cp usr/ports/openssh/sshd_config usr/ports/openssh/ssh_config $B/root/etc/ssh/; \
		echo 'sshd:x:74:74:sshd privsep:/var/empty:/usr/bin/false' >> $B/root/etc/passwd; \
		echo 'sshd:x:74:' >> $B/root/etc/group; \
		echo "  ssh    OpenSSH in /usr/{bin,sbin,libexec}, sshd user 74"; \
	fi
	# curl and the CA certificates (/usr/bin/curl, /etc/ssl), see mk/ports.mk.
	if [ "$(WITH_CURL)" = 1 ]; then \
		cp -a $B/curl-out/root/. $B/root/; \
		echo "  curl   /usr/bin/curl, /etc/ssl/certs/ca-certificates.crt"; \
	fi
	# git (/usr/bin/git, /usr/libexec/git-core), see mk/ports.mk.
	if [ "$(WITH_GIT)" = 1 ]; then \
		cp -a $B/git-out/root/. $B/root/; \
		echo "  git    /usr/bin/git"; \
	fi
	# Xorg (opt-in, make WITH_XORG=1 root): the server, its modules, libdrm.so.2
	# and xorg.conf from build/xserver-out/root, xkbcomp and the xkb data from
	# build/xkbcomp-out/root.  The server execs xkbcomp at start-up and writes
	# the compiled keymaps into /var/lib/xkb.  Without libX11's locale data
	# (/usr/share/X11/locale) no accented letter reaches a program;
	# our C locale is UTF-8 (mlibc), so libX11 must read "C" as a UTF-8 locale
	# too, or dead keys do not compose.  /tmp/.X11-unix is not created
	# here: /tmp is the tmpfs the kernel mounts over this directory, the server
	# makes the socket directory itself.
	if [ "$(WITH_XORG)" = 1 ]; then \
		cp -a $B/xserver-out/root/usr/. $B/root/usr/; \
		cp -a $B/xserver-out/root/etc/. $B/root/etc/; \
		cp -a $B/xkbcomp-out/root/usr/. $B/root/usr/; \
		mkdir -p $B/root/usr/lib/xorg/modules/input $B/root/usr/share/X11/xorg.conf.d; \
		cp -a $B/xorg-native/sysroot/usr/lib/xorg/modules/input/evdev_drv.so $B/root/usr/lib/xorg/modules/input/; \
		cp -a $B/xorg-native/sysroot/usr/share/X11/xorg.conf.d/10-evdev.conf $B/root/usr/share/X11/xorg.conf.d/; \
		cp -a $B/xorg-native/sysroot/usr/lib/*.so* $B/root/usr/lib/; \
		cp -a $B/xorg-native/sysroot/usr/share/X11/locale $B/root/usr/share/X11/ || exit 1; \
		sed -i -E 's,^(POSIX:?[[:space:]]+)C$$,\1en_US.UTF-8,' $B/root/usr/share/X11/locale/locale.alias || exit 1; \
		printf 'C\ten_US.UTF-8\nC:\ten_US.UTF-8\n' >> $B/root/usr/share/X11/locale/locale.alias; \
		if [ -d $B/xorg-native/sysroot/usr/lib/imlib2 ]; then \
			mkdir -p $B/root/usr/lib/imlib2; \
			cp -a $B/xorg-native/sysroot/usr/lib/imlib2/. $B/root/usr/lib/imlib2/; \
		fi; \
		: "from make gtk-deps, when built: D-Bus, and fontconfig with one font to find"; \
		if [ -x $B/xorg-native/sysroot/usr/bin/dbus-daemon ]; then \
			mkdir -p $B/root/var/lib/dbus; \
			cp -a $B/xorg-native/sysroot/etc/dbus-1 $B/root/etc/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/share/dbus-1 $B/root/usr/share/ || exit 1; \
			for p in dbus-daemon dbus-run-session dbus-send dbus-monitor dbus-uuidgen gdbus; do \
				cp $B/xorg-native/sysroot/usr/bin/$$p $B/root/usr/bin/ || exit 1; \
			done; \
		fi; \
		if [ -f $B/xorg-native/sysroot/etc/fonts/fonts.conf ]; then \
			mkdir -p $B/root/usr/share/fonts $B/root/var/cache/fontconfig; \
			cp -a $B/xorg-native/sysroot/etc/fonts $B/root/etc/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/share/fontconfig $B/root/usr/share/ || exit 1; \
			ln -sfn ../feh/fonts/yudit.ttf $B/root/usr/share/fonts/yudit.ttf; \
		fi; \
		: "from make gtk3, when built: its data, the demos, and DejaVu instead of that font"; \
		if [ -d $B/gtk3-out/root ]; then \
			rm -f $B/root/usr/share/fonts/yudit.ttf; \
			cp -a $B/gtk3-out/root/. $B/root/ || exit 1; \
			mkdir -p $B/root/usr/share/glib-2.0 $B/root/usr/share/icons $B/root/usr/share/themes $B/root/usr/libexec; \
			cp -a $B/xorg-native/sysroot/etc/gtk-3.0 $B/root/etc/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/share/glib-2.0/schemas $B/root/usr/share/glib-2.0/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/share/icons/. $B/root/usr/share/icons/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/share/themes/. $B/root/usr/share/themes/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/share/defaults $B/root/usr/share/ || exit 1; \
			cp $B/xorg-native/sysroot/usr/libexec/at-spi* $B/root/usr/libexec/ || exit 1; \
			for p in gtk3-demo gtk3-widget-factory gtk3-icon-browser gtk-launch gtk-update-icon-cache; do \
				cp $B/xorg-native/sysroot/usr/bin/$$p $B/root/usr/bin/ || exit 1; \
			done; \
		fi; \
		: "from make xfwm4, when built: its programs, xfconfd, the themes (above) and the session"; \
		if [ -f $B/xfwm4.stamp ]; then \
			for p in xfwm4 xfwm4-settings xfwm4-tweaks-settings xfwm4-workspace-settings xfconf-query; do \
				cp $B/xorg-native/sysroot/usr/bin/$$p $B/root/usr/bin/ || exit 1; \
			done; \
			mkdir -p $B/root/etc/xdg; \
			cp -a $B/xorg-native/sysroot/etc/xdg/xfce4 $B/root/etc/xdg/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/lib/xfce4 $B/root/usr/lib/ || exit 1; \
			cp -a $B/xorg-native/sysroot/usr/share/xfwm4 $B/root/usr/share/ || exit 1; \
			cp -a usr/ports/xfwm4/root/. $B/root/ || exit 1; \
		fi; \
		: "from make xfce, when built: the panel, the settings, the menu and the icons"; \
		if [ -f $B/xfce.stamp ]; then \
			cp -a $B/xfce-out/root/. $B/root/ || exit 1; \
		fi; \
		: "from make xfce-apps, when built: terminal, file manager, desktop icons, editors, task manager"; \
		if [ -f $B/xfce-apps.stamp ]; then \
			cp -a $B/xfce-apps-out/root/. $B/root/ || exit 1; \
		fi; \
		for f in $B/openssl-out/sysroot/usr/lib/*.so*; do \
			[ -e "$$f" ] && cp -a "$$f" $B/root/usr/lib/; \
		done; \
		mkdir -p $B/root/usr/lib/dri; \
		cp -L $B/xorg-native/sysroot/usr/lib/dri/swrast_dri.so $B/root/usr/lib/dri/ || exit 1; \
		cp $B/xeyes-out/usr/bin/xeyes $B/root/usr/bin/; \
		cp $B/xclock-out/usr/bin/xclock $B/root/usr/bin/; \
		cp $B/xcalc-out/usr/bin/xcalc $B/root/usr/bin/; \
		mkdir -p $B/root/etc/X11/app-defaults; \
		cp -a $B/xcalc-out/etc/X11/app-defaults/. $B/root/etc/X11/app-defaults/; \
		cp $B/xsetroot-out/usr/bin/xsetroot $B/root/usr/bin/; \
		cp $B/xkbtools-out/usr/bin/setxkbmap $B/xkbtools-out/usr/bin/xmodmap $B/root/usr/bin/; \
		cp $B/xclip-out/usr/bin/xclip $B/root/usr/bin/; \
		cp $B/feh-out/usr/bin/feh $B/root/usr/bin/; \
		mkdir -p $B/root/usr/share/feh/fonts; \
		cp -a $B/feh-out/usr/share/feh/fonts/. $B/root/usr/share/feh/fonts/; \
		cp $B/twm-out/usr/bin/twm $B/root/usr/bin/; \
		mkdir -p $B/root/etc/X11/app-defaults; \
		cp $B/twm-out/etc/X11/app-defaults/system.twmrc $B/root/etc/X11/app-defaults/system.twmrc; \
		cp $B/xterm-out/usr/bin/xterm $B/root/usr/bin/; \
		cp $B/xdpyinfo-out/usr/bin/xdpyinfo $B/root/usr/bin/; \
		cp $B/xauth-out/usr/bin/xauth $B/root/usr/bin/; \
		cp $B/glxgears-out/usr/bin/glxgears $B/root/usr/bin/; \
		cp $B/xinit-out/usr/bin/xinit $B/xinit-out/usr/bin/startx $B/root/usr/bin/; \
		if [ -f $B/xinit-out/etc/X11/xinit/xinitrc ]; then \
			mkdir -p $B/root/etc/X11/xinit; \
			cp $B/xinit-out/etc/X11/xinit/xinitrc $B/root/etc/X11/xinit/xinitrc; \
		fi; \
		if [ -f $B/xterm-out/etc/X11/app-defaults/XTerm ]; then \
			mkdir -p $B/root/etc/X11/app-defaults; \
			cp $B/xterm-out/etc/X11/app-defaults/XTerm $B/root/etc/X11/app-defaults/XTerm; \
			printf '*termName: xterm-256color\n' >> $B/root/etc/X11/app-defaults/XTerm; \
			if [ -d $B/gtk3-out/root/usr/share/fonts/dejavu ]; then \
				mkdir -p $B/root/usr/share/fonts/dejavu $B/root/usr/share/X11/xorg.conf.d; \
				cp usr/ports/xterm/dejavu/fonts.dir $B/root/usr/share/fonts/dejavu/; \
				cp usr/ports/xterm/dejavu/20-fonts.conf $B/root/usr/share/X11/xorg.conf.d/; \
				cat usr/ports/xterm/dejavu/XTerm.fonts >> $B/root/etc/X11/app-defaults/XTerm; \
			fi; \
		fi; \
		: "libXt looks for app-defaults in /usr/share/X11, not in /etc/X11"; \
		ln -sfn ../../../etc/X11/app-defaults $B/root/usr/share/X11/app-defaults; \
		mkdir -p $B/root/var/lib/xkb $B/root/var/log; \
		echo "  xorg   Xorg + modesetting + evdev + xkbcomp + xkb data + xterm in /usr, xorg.conf in /etc/X11"; \
	fi
	
	# Linux compatibility environment: Alpine rootfs generated with Docker.
	# Kept isolated from the native PrismOS userspace under /usr/linux.
	mkdir -p $B/root/usr/linux
	cp -a $B/linux-rootfs/. $B/root/usr/linux/

	chmod 755 $B/root/usr/bin/* $B/root/usr/lib/libncursesw.so.6
	$(TOOLCHAIN)/bin/x86_64-prismos-strip --strip-all \
		-o $B/root/usr/lib/ld.so $(SYSROOT)/usr/lib/ld.so
	$(TOOLCHAIN)/bin/x86_64-prismos-strip --strip-all \
		-o $B/root/usr/lib/libc.so $(SYSROOT)/usr/lib/libc.so
	chmod 755 $B/root/usr/lib/ld.so $B/root/usr/lib/libc.so
	[ -e $B/root/usr/lib/libdl.so.2 ] || ln -sf libdl.so $B/root/usr/lib/libdl.so.2
	[ -e $B/root/usr/lib/libm.so.6 ]  || ln -sf libm.so  $B/root/usr/lib/libm.so.6
	ln -s usr/bin $B/root/bin
	ln -s usr/sbin $B/root/sbin
	ln -s usr/lib $B/root/lib
	ln -s usr/lib $B/root/lib64
	touch $@

# Xorg is part of the root only when asked for, the way OpenSSH is: the two
# trees come from `make xserver` and `make xkbcomp`, and toggling WITH_XORG on
# the command line re-runs the root.
WITH_XORG ?= 1

# OpenSSH is part of the root only when asked for (see its block above).
$B/root.stamp: $(if $(filter 1,$(WITH_OPENSSH)),$B/openssh.stamp)
$B/root.stamp: $(if $(filter 1,$(WITH_CURL)),$B/curl.stamp)
$B/root.stamp: $(if $(filter 1,$(WITH_GIT)),$B/git.stamp)
$B/root.stamp: $(if $(filter 1,$(WITH_XORG)),$B/xf86-input-evdev.stamp)
# GLib and GTK3's dependencies are optional: in the image once they are built
$B/root.stamp: $(if $(filter 1,$(WITH_XORG)),$(wildcard $B/glib.stamp $B/gtk-deps.stamp $B/gtk3.stamp $B/xfwm4.stamp $B/xfce.stamp $B/xfce-apps.stamp))
# ... and only an explicit WITH_OPENSSH=... on the command line re-runs the
# root when the value changes: a plain `make run` keeps the root it booted
# last time instead of silently dropping (or adding) ssh.
ifeq ($(origin WITH_OPENSSH),command line)
$B/root.stamp: $B/root.openssh
endif
ifeq ($(origin WITH_CURL),command line)
$B/root.stamp: $B/root.curl
endif
ifeq ($(origin WITH_GIT),command line)
$B/root.stamp: $B/root.git
endif

$B/root.xorg: FORCE
	@echo 'WITH_XORG=$(WITH_XORG)' > $@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
$B/root.stamp: $(if $(filter 1,$(WITH_XORG)),$B/xserver.stamp $B/xkbcomp.stamp $B/xkbtools.stamp $B/xclip.stamp $B/mesa.stamp $B/libpng.stamp $B/libjpeg.stamp $B/imlib2.stamp $B/feh.stamp $B/xeyes.stamp $B/xclock.stamp $B/xcalc.stamp $B/xsetroot.stamp $B/twm.stamp $B/xterm.stamp $B/xdpyinfo.stamp $B/xauth.stamp $B/xinit.stamp $B/glxgears.stamp)
ifeq ($(origin WITH_XORG),command line)
$B/root.stamp: $B/root.xorg
endif

$B/$(NAME).img: $B/boot0.bin $B/boot1.bin $B/loader.bin $B/esp.stamp $B/root.stamp tools/mkimage.py sys/include/prism.inc
	$(PYTHON) tools/mkimage.py --boot0 $B/boot0.bin --boot1 $B/boot1.bin \
                --loader $B/loader.bin --esp-dir $B/esp --root-dir $B/root \
                --root-size $(ROOT_SIZE) --swap-size $(SWAP_SIZE) -o $@

# ---- phase 4.5: the "dev" image -- the sysroot embedded in the boot image -------
# The normal image carries programs; the dev image also carries what builds
# them: mlibc's headers in /usr/include, libstdc++'s in /usr/include/c++, the
# static libc + the crt sandwich in /usr/lib, libgcc and crtbegin/crtend in
# /usr/lib/gcc/x86_64-prismos/<ver>, so that on the target the sysroot is
# simply "/" -- what a native gcc (phase 5.2) is configured with, and rustc
# once `sh usr/ports/rustc/build.sh stage rustc` has built it.  It is a
# separate image on purpose: the sysroot is tens of MiB the everyday image
# does not need, and its root partition has its own size, DEV_ROOT_SIZE (MiB).
#
#   make devroot   build/root-dev, the root tree plus the sysroot (verified)
#   make dev       build/prismos-dev.img, boot it with `make run-dev`
#   make devtest   QEMU: the embedded sysroot is there and complete

DEV_ROOT_SIZE ?= 2048
DEVROOT_SCRIPT := usr/ports/toolchain/devroot.sh

devroot: $B/root-dev.stamp
$B/root-dev.stamp: $B/root.stamp $B/cxx.stamp $B/gcc-native.stamp $B/imgtools.stamp $B/meson.stamp $B/cmake.stamp $B/perl.stamp $B/devtools.stamp $(DEVROOT_SCRIPT) tools/gcc-specs.sh tools/rcrt1.S $(wildcard $B/rustc-prismos/dist/usr/bin/*)
	sh $(DEVROOT_SCRIPT) $(abspath $(TOOLCHAIN)) $(abspath $B/root) $(abspath $B/root-dev) $(abspath $B/gcc-native-out) \
                $(abspath $B/rustc-prismos/dist) $(abspath $B/imgtools-out) $(abspath $B/meson-out) \
                $(abspath $B/perl-out/root)
	cp -a $B/devtools-out/. $B/root-dev/
	cp -a $B/cmake-out/. $B/root-dev/
	touch $@

dev: $B/$(NAME)-dev.img
$B/$(NAME)-dev.img: $B/boot0.bin $B/boot1.bin $B/loader.bin $B/esp.stamp $B/root-dev.stamp tools/mkimage.py sys/include/prism.inc
	$(PYTHON) tools/mkimage.py --boot0 $B/boot0.bin --boot1 $B/boot1.bin \
	        --loader $B/loader.bin --esp-dir $B/esp --root-dir $B/root-dev \
	        --root-size $(DEV_ROOT_SIZE) --swap-size $(SWAP_SIZE) -o $@

run-dev: $B/$(NAME)-dev.img $(DATA_IMG)
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) $(call qemu_boot_drive,$<) -serial stdio

run-dev-kvm: $B/$(NAME)-dev.img $(DATA_IMG)
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) -enable-kvm -cpu qemu64,+rdrand $(call qemu_boot_drive,$<) -serial stdio
	
devtest: $B/$(NAME)-dev.img
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/dev_test.py $< "$(QEMU)"

# git in the guest.  ONLINE=1 adds clones over HTTPS from GitHub.
gittest: $B/$(NAME)-dev.img
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) ONLINE=$(ONLINE) $(PYTHON) -u tests/git_test.py $< "$(QEMU)"

# A Rust program in the guest (after `make rustc` and its test stage).
rusttest: $B/$(NAME)-dev.img
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/rust_test.py $< "$(QEMU)"

# A program of a few hundred MiB on build/kernel: the file cache, the swap.
bigmaptest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/bigmap_test.py $< "$(QEMU)"

# What a JVM asks of the kernel: large reservations, guard pages, signals, waits.
jvmneedstest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/jvm_needs_test.py $< "$(QEMU)"

# OpenJDK 17 (after `make openjdk`), on the packages of `make prkgimage`: javac
# there compiles a program that checks the rest.
javatest: $B/kernel
	$(PYTHON) -u tests/java_test.py "$(QEMU)"

# PrismOS builds OpenJDK with that one (hours); TEST_MEM is its memory.
selfjdktest: $B/kernel
	$(PYTHON) -u tests/jdk_on_prismos_test.py "$(QEMU)"

# LLVM on PrismOS (after the port's llvm and llvmtest stages): it compiles a
# program there, the native ld links it, it runs.
llvmtest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/llvm_test.py $< "$(QEMU)"

# The kernel mounts the volume it came from, next to the disk of another Linux.
roottest: $B/$(NAME)-dev.img
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/root_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# rustc on PrismOS (after the port's rustc stage): it compiles, links and runs
# a Rust program there.
rustctest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/rustc_test.py $< "$(QEMU)"

# cargo on PrismOS (after the port's cargo stage).  ONLINE=1 adds crates.io.
cargotest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) ONLINE=$(ONLINE) $(PYTHON) -u tests/cargo_test.py $< "$(QEMU)"

# PrismOS builds its own kernel (`make kernel` in the guest) and reboots on it.
selfkerneltest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/kernel_on_prismos_test.py $< "$(QEMU)"

# The same for the boot loader; the result boots here, BIOS and UEFI.
selfloadertest: $B/$(NAME)-dev.img $B/kernel
	PART=loader DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/kernel_on_prismos_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# PrismOS makes a disk image with its own tools (usr/ports/imgtools); it is
# checked and booted here, and so is the live ISO.  FULL=1: with the Alpine tree.
selfimagetest: $B/$(NAME)-dev.img $B/kernel $B/boot0vbr.bin
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) FULL=$(FULL) $(PYTHON) -u tests/image_on_prismos_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# All in one go: PrismOS builds its kernel, its modules and its loader from the
# working tree and makes the image with them, which boots here.  Minutes.
selfbuildtest: $B/$(NAME)-dev.img $B/kernel
	SOURCE=1 DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) FULL=$(FULL) $(PYTHON) -u tests/image_on_prismos_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# PrismOS builds mlibc.  A quarter of an hour.  Then OVERLAY=build/selflibc/overlay runs
# another test of the dev image (make devtest) on that library.
selflibctest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/libc_on_prismos_test.py $< "$(QEMU)"

# PrismOS builds its base system (usr/pkg, bash, BusyBox, make, the GNU tools) on
# four machines at a time; OVERLAY=build/selfbase/overlay as above.
selfbasetest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/base_on_prismos_test.py $< "$(QEMU)"

# The same for nano, htop, btop, Python, binutils, Perl, OpenSSL, OpenSSH, curl, git,
# the tools of usr/ports/devtools, Meson, Ninja, CMake and the image tools.
selftoolstest: $B/$(NAME)-dev.img $B/kernel
	PARTS="terminal btop python binutils perl network devtools meson cmake imgtools proofs" DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/base_on_prismos_test.py $< "$(QEMU)"

# GCC, then libgcc and libstdc++ with the compiler just built.  An hour or
# more on one processor.
selfgcctest: $B/$(NAME)-dev.img $B/kernel
	PARTS=gcc TEST_TIMEOUT=10800 DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/base_on_prismos_test.py $< "$(QEMU)"

# LLVM's libraries, then rustc and cargo on them.  Hours on one processor.
selfrusttest: $B/$(NAME)-dev.img $B/kernel
	PARTS="llvm rust" TEST_TIMEOUT=28800 DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/base_on_prismos_test.py $< "$(QEMU)"

# The graphical ports: X, GLib and GTK, the desktop.  Hours, on four machines at
# a time.  PARTS="xbase xlibs" builds only those, on the last result of the others.
selfgfxtest: $B/$(NAME)-dev.img $B/kernel
	PARTS="$(or $(PARTS),xbase xlibs xserver gtk desktop)" TEST_TIMEOUT=10800 DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/base_on_prismos_test.py $< "$(QEMU)"

# The whole of it: what the tests above left replaces all that Linux compiled in
# the dev image, and that system builds everything again, up to a disk image that
# boots.  Hours.  STAGES="parts image" takes it up again after the C library.
bootstraptest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/bootstrap_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# What is compiled as .prkg packages, in build/prkgs with its index.  FROM=build/selfbase: all that PrismOS compiled.  KEY=file signs it, for a web server.
prkgs:
	$(PYTHON) tools/mkprkgs.py --from $(or $(FROM),$B) --release $(or $(RELEASE),1) $(if $(KEY),--key "$(KEY)") $(PRKGS)

# prkg in the guest: its own packages, then Meson and Ninja.  ALL=build/prkgs: every package there, and a reboot on them.
selfprkgtest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) ALL=$(ALL) $(PYTHON) -u tests/prkg_on_prismos_test.py $< "$(QEMU)"

# prkg installs a kernel, a forged one, a broken one: the machine always starts.
kernelupdatetest: $B/$(NAME)-dev.img $B/kernel
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/kernel_update_test.py $< "$(QEMU)"

# A disk made of packages only, as an installer does: REPO=build/prkgs or https://..., the one of
# usr/rootfs/etc/prkg.conf without it.  Nothing is compiled.
PRKG_REPO := $(shell sed -n 's/^repo //p' usr/rootfs/etc/prkg.conf | head -1)
fromprkgstest:
	$(PYTHON) -u tests/image_from_prkgs_test.py $(or $(REPO),$(word 1,$(PRKG_REPO))) $(word 2,$(PRKG_REPO)) \
		"$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# PrismOS from the packages of the server, nothing compiled: run-prkgs starts it, and makes its
# image the first time only, so what is changed inside stays; prkgimage makes it again, up to date.
comma := ,
PRKGS_IMG := $B/$(NAME)-prkgs.img
prkgimage:
	$(PYTHON) -u tools/prkgimage.py -o $(PRKGS_IMG)
$(PRKGS_IMG):
	$(PYTHON) -u tools/prkgimage.py -o $@
# The same system for prism-installer: --source build/install.  Without it the installer takes
# build/, whose root/ is what was last compiled here.
installsource:
	$(PYTHON) -u tools/prkgimage.py --installer $B/install
run-prkgs: $(PRKGS_IMG) $(DATA_IMG)
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) $(if $(wildcard /dev/kvm),-enable-kvm -cpu qemu64$(comma)+rdrand) \
		$(call qemu_boot_drive,$<) -serial stdio

.PHONY: prkgimage installsource run-prkgs kernelupdatetest fromprkgstest bootstraptest selfprkgtest prkgs run-dev devtest gittest rusttest bigmaptest jvmneedstest javatest selfjdktest llvmtest rustctest cargotest selfkerneltest selfloadertest selfimagetest selfbuildtest selflibctest selfbasetest selftoolstest selfgcctest selfrusttest selfgfxtest roottest

# ---- ext4 data disk (AHCI port 1) -----------------------------------------------
# Created once and kept between runs (so what you write in the shell survives);
# `make clean` or `rm build/data.img` starts over.  The kernel root is P3 of
# the boot disk; this one is mounted from the shell (mount disk1 /mnt).

data: $(DATA_IMG)
$(DATA_IMG):
	@mkdir -p $(@D) $(@D)/datatree
	printf 'Hello from the PrismOS ext4 data disk.\n' > $(@D)/datatree/hello.txt
	truncate -s $(DATA_SIZE) $@
	mke2fs -q -F -t ext4 -L PRISMDATA -d $(@D)/datatree $@

# ---- ISO --------------------------------------------------------------------
#
# One live ISO for every VM: the kernel needs no CD driver because the root
# filesystem rides in a module (an ext4 image in RAM, mounted rw as /).  The
# ISO stores a single FAT32 boot image (boot.img) referenced by both El Torito
# entries: UEFI boots its BOOTX64.EFI from it, BIOS boots the FAT VBR (boot0vbr
# patched with the LBA of the boot1+loader tail appended after the FAT), and
# both loaders read /boot/kernel, the Lua scripts, loader.conf and
# /boot/rootfs.img from the same FAT volume.  No multi-gigabyte raw disk
# partitions, no sudo losetup, no data copy: the ISO is the size of the rootfs.
ISO_ROOTFS_SIZE ?= auto

iso: $B/$(NAME).iso
$B/$(NAME).iso: $B/boot0vbr.bin $B/boot1.bin $B/loader.bin $B/loader.efi \
                $B/kernel $B/root.stamp tools/mkiso.py \
                $(wildcard sys/boot/lua/*.lua) $(wildcard sys/boot/conf/*)
	$(PYTHON) tools/mkiso.py --work $B/iso \
	        --root-dir $B/root --rootfs-size $(ISO_ROOTFS_SIZE) \
	        --boot0vbr $B/boot0vbr.bin --boot1 $B/boot1.bin \
	        --loader $B/loader.bin --loader-efi $B/loader.efi \
	        --kernel $B/kernel --lua-dir sys/boot/lua \
	        --defaults sys/boot/conf/defaults-loader.conf \
	        --loader-conf sys/boot/conf/loader.conf -o $@

isotest: $B/$(NAME).iso
	$(PYTHON) -u tests/iso_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)" $B/$(NAME)-dev.img
.PHONY: isotest

# Alpine Linux compatibility rootfs
LINUX_DISTRO ?= alpine
LINUX_TAG ?= latest
LINUX_ROOTFS := $B/linux-rootfs

LINUX_PACKAGES ?= \
    alpine-baselayout \
    alpine-keys \
    apk-tools \
    busybox \
    musl \
    musl-utils \
    libc-utils \
    ca-certificates \
    ca-certificates-bundle \
    openssl \
    libcrypto3 \
    libssl3 \
    curl \
    wget \
    c-ares \
    libcurl \
    nghttp2-libs \
    libidn2 \
    libunistring \
    zlib \
    brotli-libs \
    libpsl \
    libssh2 \
    expat \
    zstd-libs \
    libarchive \
    libxml2 \
    libcap \
    libattr \
    acl-libs \
    libgcc \
    libstdc++ \
    bash \
    coreutils \
    findutils \
    grep \
    sed \
    gawk \
    tar \
    xz \
    gzip \
    bzip2 \
    zip \
    unzip \
    file \
    less \
    nano \
    vim \
    procps \
    util-linux \
    shadow \
    sudo \
    iproute2 \
    iputils \
    iptables \
    ip6tables \
    ethtool \
    net-tools \
    bind-tools \
    busybox-extras \
    tcpdump \
    socat \
    netcat-openbsd \
    traceroute \
    mtr \
    openssh-client \
    openssh-server \
    rsync \
    git \
    make \
    cmake \
    pkgconf \
    gcc \
    g++ \
    musl-dev \
    linux-headers \
    python3 \
    py3-pip \
    py3-requests \
    py3-setuptools \
    perl \
    ruby \
    jq \
    yq \
    htop \
    btop \
    fastfetch

.PHONY: linux-rootfs

linux-rootfs: $B/linux-rootfs.stamp

$B/linux-rootfs.stamp:
	@command -v docker >/dev/null || { echo "Docker is required"; exit 1; }
	rm -rf $(LINUX_ROOTFS)
	mkdir -p $(LINUX_ROOTFS)

	docker pull --platform linux/amd64 $(LINUX_DISTRO):$(LINUX_TAG)

	@set -e; \
	cid=$$(docker create --platform linux/amd64 \
		$(LINUX_DISTRO):$(LINUX_TAG) \
		sh -c ' \
			set -e; \
			apk update; \
			apk add --no-cache $(LINUX_PACKAGES); \
			update-ca-certificates \
		'); \
	trap 'docker rm -f $$cid >/dev/null 2>&1 || true' EXIT; \
	docker start -a $$cid; \
	docker export $$cid -o $B/linux-rootfs.tar; \
	tar -xf $B/linux-rootfs.tar -C $(LINUX_ROOTFS); \
	docker rm $$cid >/dev/null; \
	trap - EXIT

	rm -f $B/linux-rootfs.tar
	touch $@
