#- BIOS and UEFI bootloaders, libsa, Lua, and graphics assets

# gcc and GNU ld only: PrismOS has both and builds its own loader.
COMMON_CFLAGS := -ffreestanding -fno-stack-protector -fno-asynchronous-unwind-tables \
                 -fcf-protection=none -fno-strict-aliasing -fno-math-errno -mno-red-zone -O2 -g0 -Wall -Wextra \
                 -Wno-unused-parameter -Wno-sign-compare -Wno-missing-field-initializers \
                 -nostdinc -isystem sys/boot/libsa/include -isystem $(CCRES) \
                 -I sys/include -I sys/boot/loader -I contrib/lua
# min-pagesize: the BIOS data lives in the first page, gcc takes it for NULL
BIOS_CFLAGS := --param=min-pagesize=0 -fno-pic -fno-pie -mcmodel=small \
               $(COMMON_CFLAGS) -I sys/boot/bios -DPRISM_BIOS
# UEFI calls with Microsoft's ABI
EFI_CFLAGS  := -mabi=ms -fpie -fshort-wchar \
               $(COMMON_CFLAGS) -I sys/boot/efi -DPRISM_EFI
# no-tree-loop...: gcc would turn memset's loop into a call to memset
LIBSA_FLAGS := -fno-builtin -fno-tree-loop-distribute-patterns
LUA_FLAGS   := -w -include sys/boot/loader/lua_prism.h

LIBSA_SRCS  := $(addprefix sys/boot/libsa/,string.c stdlib.c printf.c math.c stdio.c setjmp.c)
LOADER_SRCS := $(addprefix sys/boot/loader/,boot.c console.c env.c fsutil.c gfx.c gfx_screen.c picker.c input.c kms.c kms_core.c lua_loader.c main.c term.c serial.c)
LUA_SRCS    := $(wildcard contrib/lua/*.c)
BIOS_SRCS   := sys/boot/bios/bios.c sys/boot/bios/disk.c sys/boot/loader/fat.c sys/boot/loader/ext4.c sys/boot/loader/ps2.c

COMMON_SRCS := $(LIBSA_SRCS) $(LOADER_SRCS) $(LUA_SRCS)

BIOS_OBJS := $(patsubst %.c,$B/bios/%.o,$(COMMON_SRCS) $(BIOS_SRCS)) $B/bios/boot/bios/start.o
EFI_OBJS  := $(patsubst %.c,$B/efi/%.o,$(COMMON_SRCS) sys/boot/loader/ext4.c sys/boot/loader/ps2.c $(wildcard sys/boot/efi/*.c))

# ---- generated graphics headers ------------------------------------------
#
# sys/boot/loader/gfx_{font,cursor,icons}.h are made by tools/mkgfxassets.py from
# the images in sys/boot/assets (and the Inter font, downloaded once into
# .gfx-cache/).  They are checked in, but the rules below rebuild them whenever
# an image or the script is newer, so replacing sys/boot/assets/disk.png or
# terminal.png and running make is enough.  Needs python3 + Pillow; without
# Pillow the checked-in header is kept (with a warning) rather than failing.
GFX_HDRS := sys/boot/loader/gfx_font.h sys/boot/loader/gfx_cursor.h sys/boot/loader/gfx_icons.h
GFXGEN   := tools/mkgfxassets.py

define gfx_regen
	@if ! python3 -c 'import PIL' 2>/dev/null; then \
	    if [ -f $@ ]; then echo "mkgfxassets: Pillow is missing (pip install pillow): keeping the checked-in $@"; touch $@; \
	    else echo "mkgfxassets: Pillow is missing and $@ does not exist (pip install pillow)"; exit 1; fi; \
	else \
	    python3 $(GFXGEN) --only $(1); rc=$$?; \
	    if [ $$rc -eq 3 ] && [ -f $@ ]; then echo "mkgfxassets: no download, keeping the checked-in $@"; touch $@; \
	    elif [ $$rc -ne 0 ]; then exit $$rc; fi; \
	fi
endef

sys/boot/loader/gfx_icons.h:  sys/boot/assets/disk.png sys/boot/assets/terminal.png $(GFXGEN)
	$(call gfx_regen,icons)

sys/boot/loader/gfx_cursor.h: sys/boot/assets/cursors/left_ptr $(GFXGEN)
	$(call gfx_regen,cursor)

sys/boot/loader/gfx_font.h:   $(GFXGEN)
	$(call gfx_regen,font)

# the loader objects rebuild when a header they include changes
LOADER_OBJS_BIOS := $(patsubst %.c,$B/bios/%.o,$(LOADER_SRCS))
LOADER_OBJS_EFI  := $(patsubst %.c,$B/efi/%.o,$(LOADER_SRCS))
$(LOADER_OBJS_BIOS) $(LOADER_OBJS_EFI): $(wildcard sys/boot/loader/*.h) $(GFX_HDRS)

# ---- compile rules -------------------------------------------------------

$B/bios/contrib/lua/%.o: contrib/lua/%.c sys/boot/loader/lua_prism.h
	@mkdir -p $(@D)
	$(CC) $(BIOS_CFLAGS) $(LUA_FLAGS) -c -o $@ $<

$B/bios/sys/boot/libsa/%.o: sys/boot/libsa/%.c
	@mkdir -p $(@D)
	$(CC) $(BIOS_CFLAGS) $(LIBSA_FLAGS) -c -o $@ $<

$B/bios/%.o: %.c
	@mkdir -p $(@D)
	$(CC) $(BIOS_CFLAGS) -c -o $@ $<

$B/bios/boot/bios/start.o: sys/boot/bios/start.S
	@mkdir -p $(@D)
	$(AS) -c -I sys/include -o $@ $<

$B/efi/contrib/lua/%.o: contrib/lua/%.c sys/boot/loader/lua_prism.h
	@mkdir -p $(@D)
	$(CC) $(EFI_CFLAGS) $(LUA_FLAGS) -c -o $@ $<

$B/efi/sys/boot/libsa/%.o: sys/boot/libsa/%.c
	@mkdir -p $(@D)
	$(CC) $(EFI_CFLAGS) $(LIBSA_FLAGS) -c -o $@ $<

$B/efi/%.o: %.c
	@mkdir -p $(@D)
	$(CC) $(EFI_CFLAGS) -c -o $@ $<

# ---- BIOS boot chain ---------------------------------------------------------

$B/boot0.bin: sys/boot/boot0/boot0.S sys/boot/boot0/boot0.ld sys/include/prism.inc
	@mkdir -p $(@D)
	$(AS) -c -x assembler-with-cpp -I sys/include -o $B/boot0.o $<
	$(LD) -m elf_x86_64 -nostdlib -static --no-dynamic-linker -z noexecstack --build-id=none -T sys/boot/boot0/boot0.ld -o $@ $B/boot0.o

$B/boot1.bin: sys/boot/boot1/boot1.S sys/boot/boot1/boot1.ld sys/include/prism.inc
	@mkdir -p $(@D)
	$(AS) -c -x assembler-with-cpp -I sys/include -o $B/boot1.o $<
	$(LD) -m elf_x86_64 -nostdlib -static --no-dynamic-linker -z noexecstack --build-id=none -T sys/boot/boot1/boot1.ld -o $@ $B/boot1.o

$B/boot0vbr.bin: sys/boot/boot0/boot0vbr.S sys/boot/boot0/boot0vbr.ld sys/include/prism.inc
	@mkdir -p $(@D)
	$(AS) -c -x assembler-with-cpp -I sys/include -o $B/boot0vbr.o $<
	$(LD) -m elf_x86_64 -nostdlib -static --no-dynamic-linker -z noexecstack --build-id=none -T sys/boot/boot0/boot0vbr.ld -o $@ $B/boot0vbr.o

$B/loader.bin: $(BIOS_OBJS) sys/boot/bios/loader.ld
	$(LD) -m elf_x86_64 -nostdlib -static --no-dynamic-linker -z noexecstack --build-id=none -T sys/boot/bios/loader.ld -o $@ $(BIOS_OBJS)

# ---- UEFI loader -----------------------------------------------------------

$B/loader.efi: $(EFI_OBJS) sys/boot/efi/loader.ld tools/elf2efi.py
	$(LD) -m elf_x86_64 -nostdlib -pie --no-dynamic-linker -z noexecstack -z norelro --build-id=none -T sys/boot/efi/loader.ld -o $B/loader-efi.elf $(EFI_OBJS)
	$(PYTHON) tools/elf2efi.py $B/loader-efi.elf $@

# ---- kernel ------------------------------------------------------------------

KERNEL_ELF := sys/kern/target/x86_64-unknown-none/release/kernel

