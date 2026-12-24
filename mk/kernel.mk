
#- Kernel build and configuration (Linux Kconfig + BSD KERNCONF style)

KERNCONF      ?= GENERIC
KCONFIG_FILE  ?= sys/kern/Kconfig
KCONFIG_OUT   ?= .config
KCONFIG_TOOL  := $(PYTHON) tools/kconfig.py --kconfig $(KCONFIG_FILE) --config $(KCONFIG_OUT)

.PHONY: kernel menuconfig defconfig config oldconfig savedefconfig kernelconfig


KALLSYMS_SRC := sys/kern/src/lib/kallsyms_data.rs

kernel: $B/kernel

$B/kernel: FORCE
	@mkdir -p $(@D)

	@if [ ! -f $(KALLSYMS_SRC) ]; then \
		echo "[KALLSYMS] Creating empty bootstrap table..."; \
		mkdir -p $(@D); \
		printf '%s\n' \
			'// Generated bootstrap table.' \
			'pub const COUNT: usize = 0;' \
			'pub const ENTRIES: [super::Sym; 0] = [];' \
			'pub const NAMES: &[u8] = b"";' \
			> $(KALLSYMS_SRC); \
	fi

	cd sys/kern && MAKEFLAGS= $(CARGO) build --release $(CARGOFLAGS)

	@$(PYTHON) tools/mksyms.py $(KERNEL_ELF) $(KALLSYMS_SRC); \
	status=$$?; \
	if [ $$status -gt 1 ]; then exit $$status; fi

	cd sys/kern && MAKEFLAGS= $(CARGO) build --release $(CARGOFLAGS)

	@cmp -s $(KERNEL_ELF) $@ || cp -f $(KERNEL_ELF) $@

FORCE:

menuconfig:
	@$(KCONFIG_TOOL) menuconfig

defconfig:
	@$(KCONFIG_TOOL) defconfig --preset sys/kern/conf/GENERIC

config:
	@$(KCONFIG_TOOL) defconfig --preset sys/kern/conf/$(KERNCONF)

oldconfig:
	@$(KCONFIG_TOOL) oldconfig

savedefconfig:
	@$(KCONFIG_TOOL) savedefconfig --out defconfig

kernelconfig:
	@$(KCONFIG_TOOL) show
