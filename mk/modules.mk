#- Kernel modules: sys/modules/<name>/ -> build/modules/<name>.kmod
#
#   make modules       build them (the root image installs them in
#                      /usr/lib/modules/<kernel version>)
#   make moduletest    host tests of the loader, then QEMU: every driver on its
#                      card (ONLINE=1: with an HTTPS download through each;
#                      FROM=build/selfbuild: the kernel and modules PrismOS built)
#
# In C: every .c file of the directory.  In Rust: lib.rs, with the core library
# only.  See docs/MODULES.md.

MODULES_C    := hello e1000 r8169
MODULES_RUST := virtio_net
KVERSION     := $(shell sed -n 's/^version = "\(.*\)"/\1/p' sys/kern/Cargo.toml | head -1)
KMODS        := $(patsubst %,$B/modules/%.kmod,$(MODULES_C) $(MODULES_RUST))
# on PrismOS (the dev image leaves that file) the native tools
KM_CROSS     := $(if $(wildcard /usr/share/prismos/dev-image),,$(TOOLCHAIN)/bin/x86_64-prismos-)

# The kernel's own rules: ring 0 has no red zone, no FPU state to spare, and
# everything lives in the top 2 GiB.
KM_CFLAGS := -std=gnu11 -O2 -Wall -Wextra -Werror -ffreestanding -fno-pic -fno-pie \
	-mcmodel=kernel -mno-red-zone -mgeneral-regs-only -fno-stack-protector \
	-fno-asynchronous-unwind-tables -fno-common -fno-omit-frame-pointer \
	-Isys/modules/include

modules: $(KMODS)

define km_c
$B/modules/$(1).kmod: $(wildcard sys/modules/$(1)/*.[ch]) sys/modules/include/prismos/module.h mk/modules.mk
	@mkdir -p $B/modules/obj/$(1)
	set -e; for c in sys/modules/$(1)/*.c; do \
		$(KM_CROSS)gcc $(KM_CFLAGS) -c $$$$c -o $B/modules/obj/$(1)/$$$$(basename $$$$c .c).o; done
	$(KM_CROSS)ld -r -o $$@.tmp $(patsubst sys/modules/$(1)/%.c,$B/modules/obj/$(1)/%.o,$(wildcard sys/modules/$(1)/*.c))
	$(KM_CROSS)strip -g $$@.tmp
	mv $$@.tmp $$@
endef
$(foreach m,$(MODULES_C),$(eval $(call km_c,$(m))))

define km_rust
$B/modules/$(1).kmod: $(wildcard sys/modules/$(1)/*.rs) sys/modules/kmod.rs mk/modules.mk
	@mkdir -p $B/modules/obj
	rustc --edition 2021 --target x86_64-unknown-none --crate-type staticlib \
		--crate-name $(1) -C opt-level=2 -C lto=fat -C panic=abort \
		-C relocation-model=static -C force-frame-pointers=yes \
		sys/modules/$(1)/lib.rs -o $B/modules/obj/lib$(1).a
	$(KM_CROSS)ld -r --gc-sections -e km_init -u km_exit -o $$@.tmp $B/modules/obj/lib$(1).a
	$(KM_CROSS)strip -g $$@.tmp
	mv $$@.tmp $$@
endef
$(foreach m,$(MODULES_RUST),$(eval $(call km_rust,$(m))))

# The Realtek driver against a software RTL8168H (no QEMU).
r8169test:
	@mkdir -p $B
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -Isys/modules/include \
		tests/r8169_host.c -o $B/r8169_host
	$B/r8169_host

moduletest: $B/$(NAME)-dev.img r8169test
	rustc --edition 2021 --test tests/kmod_host.rs -o $B/kmod_host
	$B/kmod_host
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) ONLINE=$(ONLINE) FROM=$(FROM) $(PYTHON) -u tests/module_test.py $< "$(QEMU)"

# A card behind a PCI Express bridge, its cable plugged after the boot.
latelinktest: $B/$(NAME)-dev.img
	DEV_ROOT_SIZE=$(DEV_ROOT_SIZE) $(PYTHON) -u tests/late_link_test.py $< "$(QEMU)"

.PHONY: modules moduletest r8169test latelinktest
