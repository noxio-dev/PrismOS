#- Automated test targets

test: $B/$(NAME).img
	ROOT_SIZE=$(ROOT_SIZE) $(PYTHON) -u tests/boot_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# The boot loader's picker, prompt, Lua and hand-over, BIOS and UEFI.
loadertest: $B/boot0.bin $B/boot1.bin $B/loader.bin $B/loader.efi $B/root.stamp
	$(PYTHON) -u tests/loader_test.py $B $B/kernel "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"
.PHONY: loadertest

# VFS + ext4 against real images, checked with e2fsck (no QEMU needed).
fstest:
	$(PYTHON) tests/fs_test.py

# The binutils port (phase 4.1), judged by the host's own binutils: the
# five utilities run under prism_emu -- archives and stripped objects
# byte for byte, nm listings and objdump disassembly text for text (no
# QEMU needed either).
bintest:
	$(PYTHON) tests/binutils_test.py

# The package manager, in throw-away roots (no QEMU needed).
.PHONY: prkgtest
prkgtest:
	$(PYTHON) tests/prkg_test.py

# Phase 5.1, native binutils: `as` and `ld` (cross-built for PrismOS) run
# under prism_emu to assemble and link a program, judged by the host's own
# as / ld; the linked program then runs under the emulator.  The libc half
# of the proof is `make devtest`'s (QEMU, the real sysroot layout).
selfhosttest:
	$(PYTHON) tests/selfhost_test.py

# The busybox port (phase 3.4), judged by a host busybox of the same
# tarball and the same committed config: the single-process applets run
# under prism_emu -- text for text, files byte for byte, archives byte
# for byte, the mounts listed text for text (the shell itself is QEMU's:
# fork stays ENOSYS under the emulator by design).
busyboxtest:
	$(PYTHON) tests/busybox_test.py

.PHONY: kmstest
kmstest:
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I sys/include -I sys/boot/loader \
	    tests/kms_host.c sys/boot/loader/kms_core.c sys/boot/loader/kms.c -o $(B)/kms_host
	$(B)/kms_host
	rustc --edition 2021 --test tests/boot_display_host.rs -o $(B)/boot_display_host
	$(B)/boot_display_host --test-threads=1

# Host-side tests of the loader's input layer (no QEMU needed): input.c and
# ps2.c are built unchanged (tests/input_host.c includes them with a fake
# platform.h): the PS/2 mouse bring-up and packet decoder against a simulated
# i8042, the unified layer against scripted keys and packets -- both under
# ASan + UBSan.
.PHONY: inputtest
inputtest:
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I sys/include -I sys/boot/loader \
	    tests/input_host.c -o $(B)/input_host
	$(B)/input_host

# Host-side tests of the loader's drawing layer (no QEMU needed): gfx.c is
# built unchanged and drawn on a plain memory buffer, under ASan + UBSan.
.PHONY: gfxtest
gfxtest: $(GFX_HDRS)
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I sys/include -I sys/boot/loader \
	    tests/gfx_host.c -o $(B)/gfx_host
	$(B)/gfx_host

# Host-side tests of the graphical boot picker (picker.c over gfx.c).  Set
# PICKER_PPM_DIR=somedir to also get the rendered screens as .ppm files.
.PHONY: pickertest
pickertest: $(GFX_HDRS)
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I sys/include -I sys/boot/loader \
	    tests/picker_host.c -o $(B)/picker_host
	$(B)/picker_host

# The loader's mouse + keyboard, driven through QEMU's monitor: mouse_move
# / mouse_button move the pointer over the menu (the serial console mirrors
# what it draws), a click runs the entry under it, sendkey proves the BIOS
# keyboard still works beside the polled i8042 aux port.
.PHONY: mouse_test
mouse_test: $B/$(NAME).img $(DATA_IMG)
	$(PYTHON) -u tests/mouse_test.py $< "$(QEMU)"

# Host-side test of the keyboard decoder (no QEMU needed).
.PHONY: keytest
keytest:
	rustc --edition 2021 --test tests/keymap_host.rs -o $(B)/keymap_host
	$(B)/keymap_host --test-threads=1

# Host-side tests of the AF_UNIX state machine (no QEMU needed): the byte
# channels, EOF / EPIPE, SCM_RIGHTS batches, the accept queue.
.PHONY: unixtest
unixtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/unix_host.rs -o $(B)/unix_host
	$(B)/unix_host --test-threads=1

# Host-side tests of the epoll interest list (no QEMU needed): level / edge /
# oneshot, entry keys, dead targets, fair scanning.
# Host-side tests of the network protocol core (no QEMU needed): checksums,
# Ethernet / ARP / IPv4 / ICMP / UDP, the stack's ARP and echo behaviour.
.PHONY: nettest
nettest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/net_host.rs -o $(B)/net_host
	$(B)/net_host --test-threads=1

.PHONY: epolltest
epolltest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/epoll_host.rs -o $(B)/epoll_host
	$(B)/epoll_host --test-threads=1

# Host-side tests of the resource-limit table (no QEMU needed): defaults, the
# setrlimit(2) rules, the descriptor-table ceiling.
.PHONY: rlimittest
rlimittest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/rlimit_host.rs -o $(B)/rlimit_host
	$(B)/rlimit_host --test-threads=1

# Host-side tests of the list of a process's memory reservations (no QEMU).
.PHONY: vmatest
vmatest:
	mkdir -p $(B)
	rustc --edition 2021 -O --test tests/vma_host.rs -o $(B)/vma_host
	$(B)/vma_host

# Host-side tests of inotify behind the real VFS and tmpfs (no QEMU needed).
.PHONY: inotifytest
inotifytest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/inotify_host.rs -o $(B)/inotify_host
	$(B)/inotify_host --test-threads=1

# Host-side tests of the eventfd counter (no QEMU needed): read / write /
# semaphore mode / readiness / overflow.
.PHONY: eventfdtest
eventfdtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/eventfd_host.rs -o $(B)/eventfd_host
	$(B)/eventfd_host --test-threads=1

# Host-side tests of the timerfd state machine (no QEMU needed): clock ids,
# timespec checks, one-shot / periodic expiry, absolute and relative arming.
.PHONY: timerfdtest
timerfdtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/timerfd_host.rs -o $(B)/timerfd_host
	$(B)/timerfd_host --test-threads=1

# Host-side tests of the signalfd rules (no QEMU needed): mask normalisation,
# which pending signal a read takes, the 128-byte record layout.
.PHONY: signalfdtest
signalfdtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/signalfd_host.rs -o $(B)/signalfd_host
	$(B)/signalfd_host --test-threads=1

# Host-side tests of System V shared memory (no QEMU needed): shmget keys and
# flags, permissions, attach counting, deferred IPC_RMID, shmid64_ds layout.
.PHONY: shmsysvtest
shmsysvtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/shm_sysv_host.rs -o $(B)/shm_sysv_host
	$(B)/shm_sysv_host --test-threads=1

.PHONY: sigiotest
sigiotest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/sigio_host.rs -o $(B)/sigio_host
	$(B)/sigio_host --test-threads=1

# Host-side tests of the thread-group logic (clone flags, thread exit, signal target).
.PHONY: threadtest
threadtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/thread_host.rs -o $(B)/thread_host
	$(B)/thread_host --test-threads=1

# Host-side tests of the open(2) flags gnulib's fts needs (O_PATH / O_SEARCH,
# O_NOFOLLOW, the no-op O_NOCTTY...) against the real VFS on a tmpfs (phase
# 4.4: GNU find died on EINVAL without them; no QEMU needed).
.PHONY: openflagstest
openflagstest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/open_flags_host.rs -o $(B)/open_flags_host
	$(B)/open_flags_host --test-threads=1

# Host-side tests of fcntl's record locks (no QEMU needed).
.PHONY: reclocktest
reclocktest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/reclock_host.rs -o $(B)/reclock_host
	$(B)/reclock_host

# Host-side tests of the terminal window size logic behind TIOCGWINSZ /
# TIOCSWINSZ (phase 4.4: bash's tcsetwinsize; no QEMU needed).
.PHONY: winsizetest
winsizetest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/winsize_host.rs -o $(B)/winsize_host
	$(B)/winsize_host --test-threads=1

# Host-side tests of the DRM/KMS ABI and driver (no QEMU needed).
.PHONY: drmtest
drmtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/drm_host.rs -o $(B)/drm_host
	$(B)/drm_host --test-threads=1
	rustc --edition 2021 --test tests/drm_kms_host.rs -o $(B)/drm_kms_host
	$(B)/drm_kms_host --test-threads=1
	rustc --edition 2021 --test tests/input_vt_host.rs -o $(B)/input_vt_host
	$(B)/input_vt_host --test-threads=1
	rustc --edition 2021 --test tests/random_host.rs -o $(B)/random_host
	$(B)/random_host --test-threads=1
	rustc --edition 2021 --test tests/perm_host.rs -o $(B)/perm_host
	$(B)/perm_host --test-threads=1

# Host-side test of the Linux / PrismOS executable classifier (no QEMU needed).
.PHONY: abitest
abitest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/abi_host.rs -o $(B)/abi_host
	$(B)/abi_host --test-threads=1

# Host-side test of the Linux layer's ELF loader (linux/fs/binfmt_elf), no QEMU needed.
.PHONY: linuxelftest
linuxelftest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/linux_elf_host.rs -o $(B)/linux_elf_host
	$(B)/linux_elf_host --test-threads=1