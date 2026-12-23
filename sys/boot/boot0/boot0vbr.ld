/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev */

OUTPUT_FORMAT(binary)
ENTRY(_start)

SECTIONS
{
    /* Where the FAT32 VBR's jump lands (BPB ends at 0x5A). */
    . = 0x7C5A;

    .text : {
        *(.text .text.*)
        *(.rodata .rodata.*)
        *(.data .data.*)
    }

    /DISCARD/ : {
        *(.bss) *(COMMON) *(.note*) *(.comment*) *(.eh_frame*)
    }
}
