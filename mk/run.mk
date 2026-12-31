#- QEMU run targets and clean

# ---- run / test -----------------------------------------------------------------

run: $B/$(NAME).img $(DATA_IMG)
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) $(call qemu_boot_drive,$<) -serial stdio

run-uefi: $B/$(NAME).img $(DATA_IMG)
	@test -n "$(OVMF_CODE)" || { echo "OVMF not found: set OVMF_CODE and OVMF_VARS"; exit 1; }
	cp -f $(OVMF_VARS) $B/OVMF_VARS.fd
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) \
                -drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
                -drive if=pflash,format=raw,file=$B/OVMF_VARS.fd \
                $(call qemu_boot_drive,$<) -serial stdio

# KVM : BIOS
run-kvm: $B/$(NAME).img $(DATA_IMG)
	@test -e /dev/kvm || { echo "KVM unavailable: /dev/kvm not found"; exit 1; }
	$(QEMU) -enable-kvm -cpu qemu64,+rdrand $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) \
                $(call qemu_boot_drive,$<) \
                -serial stdio

# KVM : UEFI
run-uefi-kvm: $B/$(NAME).img $(DATA_IMG)
	@test -e /dev/kvm || { echo "KVM unavailable: /dev/kvm not found"; exit 1; }
	@test -n "$(OVMF_CODE)" || { echo "OVMF not found: set OVMF_CODE and OVMF_VARS"; exit 1; }
	@test -f "$(OVMF_CODE)" || { echo "OVMF_CODE file not found: $(OVMF_CODE)"; exit 1; }
	@test -f "$(OVMF_VARS)" || { echo "OVMF_VARS file not found: $(OVMF_VARS)"; exit 1; }
	cp -f $(OVMF_VARS) $B/OVMF_VARS_KVM.fd
	$(QEMU) -enable-kvm -cpu qemu64,+rdrand $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) \
                -drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
                -drive if=pflash,format=raw,file=$B/OVMF_VARS_KVM.fd \
                $(call qemu_boot_drive,$<) \
                -serial stdio

run-iso: build/prismos.iso
	test -f "$(OVMF_CODE)"
	cp "$(OVMF_VARS)" build/OVMF_VARS.iso.fd
	$(QEMU) $(QEMU_DISPLAY_FLAGS) \
		-machine q35 \
		-m 512M \
		-drive if=pflash,format=raw,readonly=on,file="$(OVMF_CODE)" \
		-drive if=pflash,format=raw,file=build/OVMF_VARS.iso.fd \
		-cdrom build/prismos.iso \
		-serial stdio

clean:
	rm -rf $B sys/kern/target usr/pkg/*/build

# Host-side tests of the loader's boot-time KMS (no QEMU needed): the policy,
# EDID and mode-table code run unchanged against a fake firmware (under ASan +
# UBSan), and the Rust mirror of the display hand-off is checked against the
# layout the C header pins.
HOSTCC ?= cc
