#- Userland packages (usr/pkg/) and mlibc sysroot

# ---- pkgs: the userland packages (usr/pkg/<name>/prism.toml) ---------------------
# A program is a package: a directory under usr/pkg/ with a prism.toml manifest,
# built by tools/prism.py (the ./prism shim).  The mini libc (usr/) is gone --
# mlibc is the only libc -- and the packages are the whole userland: prism
# compiles each one against the mlibc sysroot, links the static PIE the
# kernel's loader expects (the Scrt1 / crti / crtbeginS / libc.a / crtendS /
# crtn sandwich, page-aligned segments so each one gets its own protection,
# W^X, the RELATIVE relocations the loader applies at USER_BASE), runs
# verify.sh's loader-contract checks with the manifest's syscall and symbol
# diet, and stages the stripped binary into build/pkg-out/<name> -- the
# kernel reads whole files (MAX_ELF_FILE is 4 MiB) and the meson debug
# sections buy the loader nothing.
#
#   make pkgs            build every package (tools/prism.py build --all)
#   prism init <name>    scaffold a new one -- the next `make` picks it up,
#                        no wiring anywhere else: the manifest is the program

PKG_DEPS := $(shell find usr/pkg -type f \
	\( -name '*.c' -o -name '*.h' -o -name '*.toml' \) 2>/dev/null)

pkgs: $B/pkgs.stamp
$B/pkgs.stamp: $B/toolchain/usr/.stamp $(PKG_DEPS) tools/prism.py \
			usr/ports/toolchain/verify.sh
	@mkdir -p $(@D)
	$(PYTHON) tools/prism.py build --all
	@touch $@

# ---- mlibc toolchain + sysroot (phase 3.2, steps 3 + 4) ---------------------
# usr/ports/toolchain drives the phase's third and fourth steps: the
# x86_64-prismos cross toolchain (binutils + gcc, patched for the triplet),
# mlibc built with Meson against it -- headers first, then the compiler,
# then the library.  The /bin programs are packages now (usr/pkg/, one
# prism.toml each, built by tools/prism.py), each linked as the static
# PIE the loader expects.
#
#   make mlibc        bootstrap.sh's pipeline into build/toolchain/usr: the
#                     bootstrap wrappers, mlibc's headers + libc.a + the crt
#                     objects in the x86_64-prismos sysroot (fast path; no
#                     toolchain build -- usr/ports/toolchain/build.sh replaces the
#                     wrappers with the real cross tools under the same names)
#   make pkgs         every usr/pkg/<name>/prism.toml package, built + checked
#                     + staged by tools/prism.py; the step-3 proof remains
#                     `bootstrap.sh stage hello`; cube (phase 3.3) is the
#                     kernel's spinning cube as a process -- the framebuffer
#                     pair (fb_info 44 / fb_blit 45) it draws through
#   make hello-dyn the phase's last step: build/usr/bin-mlibc-dyn/hello,
#                     the same program linked dynamically -- PT_INTERP
#                     /lib/ld.so, DT_NEEDED libc.so, BIND_NOW -- against
#                     the sysroot's shared half (build.sh stage dyn,
#                     verified by verify.sh's dyn mode)
#
# MLIBC_SRC points at a prepared mlibc checkout (clone + usr/ports/mlibc applied);
# bootstrap.sh clones and patches one into build/mlibc when absent.

MLIBC_SRC ?= build/mlibc
TOOLCHAIN  := $B/toolchain/usr
SYSROOT    := $(TOOLCHAIN)/x86_64-prismos

.PHONY: mlibc pkgs hello-dyn dltest bintest
mlibc: $B/toolchain/usr/.stamp

# Any change under usr/ports/mlibc -- the sysdeps tree, not just the
# registration patch -- reaches the build on the next make: the port's
# checksum is a stamp dependency, so an edited sysdep rebuilds the
# library without the manual `rm -rf build/mlibc`.
MLIBC_PORT_FILES := $(shell find usr/ports/mlibc -type f | sort)
$B/mlibc-port.md5: $(MLIBC_PORT_FILES)
	@mkdir -p $(@D)
	@md5sum $(MLIBC_PORT_FILES) > $@.new
	@cmp -s $@.new $@ || mv $@.new $@
	@rm -f $@.new

$B/toolchain/usr/.stamp: usr/ports/toolchain/bootstrap.sh usr/ports/toolchain/cross.txt $B/mlibc-port.md5
	@mkdir -p $(@D)
	sh usr/ports/toolchain/bootstrap.sh --mlibc $(MLIBC_SRC) --prefix $(abspath $(TOOLCHAIN))
	@touch $@

# The dynamic half (phase 3.2's last step): the same hello, linked
# against the sysroot's libc.so with PT_INTERP /lib/ld.so -- the kernel's
# ELF loader maps the interpreter at USER_INTERP_BASE and starts it with
# AT_BASE / AT_PHDR / AT_PHNUM / AT_ENTRY, and ld.so maps libc.so with
# file mmap.  build.sh's dyn stage builds it (and the dynlib stage
# before it, the mlibc rebuild with -Ddefault_library=both that puts
# libc.so + ld.so in the sysroot); verify.sh's dyn mode checks the
# whole chain.
HELLO_DYN := $B/usr/bin-mlibc-dyn/hello

hello-dyn: $(HELLO_DYN)

$(HELLO_DYN): usr/pkg/hello/src/hello.c usr/pkg/include/prism_raw.h \
		usr/ports/toolchain/build.sh usr/ports/toolchain/verify.sh \
		$B/toolchain/usr/.stamp
	@mkdir -p $(@D)
	sh usr/ports/toolchain/build.sh stage dyn
	sh usr/ports/toolchain/verify.sh $@ $(SYSROOT) dyn

# dlopen / dlsym from ring 3 (docs/XORG.md, 3.2): /usr/bin/dltest, a
# dynamic PIE that dlopen()s /usr/lib/libdlplug.so -- a plug-in shaped
# like an Xorg module (constructor, data, imports from libc and from the
# host).  mlibc's rtld provides the machinery; build.sh's dl stage builds
# the pair and checks the ELF shape the run depends on; `dltest` in the
# guest prints "dltest: N/N checks passed" (boot_test.py runs it).
DLTEST     := $B/usr/bin-mlibc-dyn/dltest
DLPLUG_SO  := $B/usr/bin-mlibc-dyn/libdlplug.so

dltest: $(DLTEST)

$(DLTEST): usr/ports/toolchain/dltest/dltest.c usr/ports/toolchain/dltest/dlplug.c \
		usr/ports/toolchain/build.sh $(HELLO_DYN)
	@mkdir -p $(@D)
	sh usr/ports/toolchain/build.sh stage dl

# The stage builds the plug-in with the host program: one recipe, two files.
$(DLPLUG_SO): $(DLTEST)

