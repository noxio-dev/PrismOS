/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Kernel image layout for arm64 on QEMU `virt`.
 *
 * `qemu-system-aarch64 -M virt -cpu cortex-a72 -kernel kernel` loads the ELF
 * at its physical addresses and enters at the ELF entry point with the MMU
 * off, x0 = device-tree blob address.  RAM starts at 0x4000_0000; the first
 * 512 KiB are left for the DTB / firmware, like Linux's 0x80000 text offset.
 * Identity-mapped for now; the higher-half layout comes with arch::mmu. */

ENTRY(_arm64_start)

KERNEL_PHYS = 0x40080000;

SECTIONS
{
    . = KERNEL_PHYS;
    __kernel_start = .;

    .text : {
        KEEP(*(.text._start_arm64))
        *(.text .text.*)
    }

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4096) {
        *(.data .data.*)
        *(.got .got.*)
    }

    .bss (NOLOAD) : ALIGN(4096) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    .boot_stack (NOLOAD) : ALIGN(4096) {
        . += 64K;
        __stack_top = .;
    }

    /* A fixed, identity-mapped bootstrap heap. QEMU virt RAM begins at
     * 0x40000000; keep this out of the pmm usable extents in BootInfo. */
    . = 0x41000000;
    .heap (NOLOAD) : ALIGN(4096) {
        __heap_start = .;
        . += 16M;
        __heap_end = .;
    }

    /* Backing store configured into QEMU's ramfb scanout. */
    . = 0x43000000;
    .framebuffer (NOLOAD) : ALIGN(4096) {
        __framebuffer_start = .;
        . += 16M;
        __framebuffer_end = .;
    }

    /* RAM back buffer for the Prism fb console, mapped by identity while
     * the ARM64 MMU page-table port is not installed yet. */
    . = 0x44000000;
    .framebuffer_back (NOLOAD) : ALIGN(4096) {
        __framebuffer_back_start = .;
        . += 16M;
        __framebuffer_back_end = .;
    }

    __kernel_end = .;

    /DISCARD/ : {
        *(.comment)
        *(.eh_frame .eh_frame_hdr)
    }
}
