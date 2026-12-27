/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev */
/* The UEFI loader as a static PIE; tools/elf2efi.py makes the PE file out of
 * .text, .rodata, .data and .rela.dyn.  4 KiB sections: the firmware maps each
 * with its own rights. */
ENTRY(efi_main)

SECTIONS
{
    . = 0x1000;

    .text : { *(.text .text.*) }
    .rodata : ALIGN(4096) { *(.rodata .rodata.*) }
    .data : ALIGN(4096) {
        *(.data.rel.ro .data.rel.ro.*) *(.got .got.*) *(.data .data.*)
        *(.bss .bss.*) *(COMMON)
    }

    /* the linker's own, left out of the PE file */
    .rela.dyn : ALIGN(4096) { *(.rela .rela.*) }
    .dynamic : { *(.dynamic) }
    .dynsym : { *(.dynsym) }
    .dynstr : { *(.dynstr) }
    .hash : { *(.hash) *(.gnu.hash) }

    /DISCARD/ : { *(.note*) *(.comment*) *(.eh_frame*) }
}
