# pkg/sm64/Makefile -- driven by tools/prism.py (external mode).
#
#   SM64_ROM=/path/to/baserom.us.z64 ./prism build sm64
#
# Steps: fetch sm64-port at the pinned commit, apply the PrismOS patch,
# build the host tools and extract the assets from the ROM (host gcc),
# then compile the game with the x86_64-prismos cross compiler and link
# the static PIE.  Nothing from the ROM is ever copied outside build/.
REPO      := $(abspath ../../..)
PREFIX    := $(REPO)/build/toolchain/usr
SYSROOT   := $(PREFIX)/x86_64-prismos
CC_CROSS  := $(PREFIX)/bin/x86_64-prismos-gcc
LD_CROSS  := $(PREFIX)/bin/x86_64-prismos-ld
SRC       := build/sm64-port
PIN       := 2b17d081c9798b31b91dc71f37994b0da28cffc9
LIBDIR    := $(SYSROOT)/usr/lib
CRTBEGIN  := $(shell $(CC_CROSS) -print-file-name=crtbeginS.o 2>/dev/null)
CRTEND    := $(shell $(CC_CROSS) -print-file-name=crtendS.o 2>/dev/null)
LIBGCC    := $(shell $(CC_CROSS) -print-libgcc-file-name 2>/dev/null)

# the loader contract (tools/prism.py BASE_LDFLAGS), as one link line
PRISM_LDFLAGS := -m elf_x86_64 -pie --no-dynamic-linker -z separate-code \
  -z max-page-size=4096 -z noexecstack -z norelro -e _start \
  $(LIBDIR)/Scrt1.o $(LIBDIR)/crti.o $(CRTBEGIN)
PRISM_LDTAIL  := --start-group $(LIBDIR)/libc.a $(LIBGCC) --end-group $(CRTEND) $(LIBDIR)/crtn.o

PRISM_CFLAGS := -ffreestanding -fPIE -nostdinc -fno-stack-protector \
  -fno-asynchronous-unwind-tables -fno-math-errno -isystem $(shell $(CC_CROSS) -print-file-name=include 2>/dev/null) \
  -isystem $(SYSROOT)/usr/include -I $(REPO)/usr/pkg/include -mno-red-zone


# ROM is optional: default to rom/baserom.us.z64 (or any *.z64 in rom/),
# and generate a failure stub when unavailable.
SM64_ROM ?= $(firstword $(wildcard rom/baserom.us.z64 rom/*.z64 $(REPO)/rom/baserom.us.z64 $(REPO)/rom/*.z64))
SM64_ROM_VALID := $(if $(and $(SM64_ROM),$(wildcard $(SM64_ROM))),1,0)

.PHONY: all
all: build/sm64

ifeq ($(SM64_ROM_VALID),1)

$(SRC)/.fetched: patches/sm64-port-prismos.patch
	rm -rf $(SRC)
	mkdir -p build
	git clone https://github.com/sm64-port/sm64-port $(SRC)
	git -C $(SRC) checkout $(PIN)
	git -C $(SRC) apply $(abspath patches/sm64-port-prismos.patch)
	cp "$(SM64_ROM)" $(SRC)/baserom.us.z64
	touch $@

build/sm64: $(SRC)/.fetched
	grep -q '^#include <cstdint>' $(SRC)/tools/armips.cpp || sed -i '1i #include <cstdint>' $(SRC)/tools/armips.cpp
	$(MAKE) -C $(SRC) VERSION=us TARGET_PRISM=1 PRISM_PLATFORM=host
	rm -f $(SRC)/build/us_pc/sm64.us
	find $(SRC)/build/us_pc -name '*.o' ! -path '*/tools/*' -delete
	$(MAKE) -C $(SRC) VERSION=us TARGET_PRISM=1 PRISM_PLATFORM=os \
	  PRISM_CC=$(CC_CROSS) PRISM_LD=$(LD_CROSS) \
	  PRISM_ARCH_FLAGS="$(PRISM_CFLAGS)" \
	  PRISM_LDFLAGS="$(PRISM_LDFLAGS)" PRISM_LDTAIL="$(PRISM_LDTAIL)"
	cp $(SRC)/build/us_pc/sm64.us $@

else

build/sm64:
	@echo "sm64: ROM not found, generating failure stub."
	@mkdir -p build
	@printf '%s\n' \
	  '#!/bin/sh' \
	  'echo "SM64: build failed - baserom.us.z64 is missing."' \
	  'exit 1' > $@
	@chmod +x $@

endif
