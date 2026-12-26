/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * BIOS boot code for the ISO's shared FAT image: the VBR of that FAT32
 * volume is also the boot sector of an El Torito hard-disk-emulation image,
 * so this code sits after the BPB (offset 0x5A) and the FAT's own jump
 * instruction lands on it.  It does exactly what boot0 does: load boot1
 * (from the LBA the ISO builder appends the boot tail at) and jump to it.
 *
 * The emulated drive of El Torito hard-disk booting only implements old
 * int13 CHS reads on some BIOSes (SeaBIOS): try EDD first, then fall back
 * to AH=02 with the CHS geometry stored in partition entry 0 (see below).
 */

#include <prism.inc>

    .text
    .code16
    .globl _start
_start:
    cli
    xorw    %ax, %ax
    movw    %ax, %ds
    movw    %ax, %es
    movw    %ax, %ss
    movw    $BOOT0_ADDR, %sp
    sti
    cld
    movb    %dl, drive

    movw    $dap, %si
    movb    $0x42, %ah
    movb    drive, %dl
    int     $0x13
    jnc     have_boot1

    /* CHS fallback: geometry from int13 AH=08 */
    movb    drive, %dl
    movb    $0x08, %ah
    int     $0x13
    jc      fail
    xorw    %ax, %ax
    movw    %ax, %ds
    movb    %cl, %al
    andb    $0x3F, %al
    jz      fail
    movb    %al, c_spt
    movb    %dh, %al
    incb    %al
    movb    %al, c_heads
    movl    dap + 8, %eax
    movl    %eax, c_lba
    movl    $BOOT1_SECTORS, c_left
    movl    $0, c_off

1:  movl    c_left, %eax
    testl   %eax, %eax
    jz      have_boot1

    /* sector = lba % spt + 1; tmp = lba / spt; head = tmp % heads; cyl = tmp / heads */
    movl    c_lba, %eax
    xorl    %edx, %edx
    movzbl  c_spt, %ebx
    divl    %ebx
    incl    %edx
    movl    %edx, c_sec
    xorl    %edx, %edx
    movzbl  c_heads, %ebx
    divl    %ebx
    movl    %eax, c_cyl
    movl    %edx, c_head

    /* n = min(c_left, spt - (sec - 1)): no track crossing */
    movzbl  c_spt, %edi
    movl    c_sec, %eax
    subl    %eax, %edi
    incl    %edi
    cmpl    c_left, %edi
    jbe     2f
    movl    c_left, %edi
2:  movl    %edi, c_n

    movl    c_cyl, %eax
    movb    %al, %ch
    shrl    $8, %eax
    shlb    $6, %al
    orb     c_sec, %al
    movb    %al, %cl
    movl    c_head, %edx
    movb    %dl, %dh
    movb    drive, %dl
    movw    $BOOT1_ADDR >> 4, %ax
    movw    %ax, %es
    movw    c_off, %bx
    movl    c_n, %eax
    movb    $0x02, %ah
    int     $0x13
    jc      fail

    xorw    %ax, %ax
    movw    %ax, %ds
    movw    %ax, %es
    movl    c_n, %eax
    addl    %eax, c_lba
    subl    %eax, c_left
    shll    $9, %eax
    addl    %eax, c_off
    jmp     1b

have_boot1:
    cmpl    $BOOT1_MAGIC, BOOT1_ADDR
    jne     fail

    movb    drive, %dl
    ljmp    $0x0000, $(BOOT1_ADDR + BOOT1_HDR)

fail:
    hlt
    jmp     fail

drive:  .byte 0

/* No alignment directive here: anything raising the section alignment above
 * 1 would make the linker align the section start away from 0x7C5A (it is
 * not 4-byte aligned), shifting every symbol reference. */
c_spt:      .byte 0
c_heads:    .byte 0
c_sec:      .long 0
c_cyl:      .long 0
c_head:     .long 0
c_n:        .long 0
c_lba:      .long 0
c_left:     .long 0
c_off:      .long 0

/* Partition-table entry 0 (VBR offset 0x1BE = here 0x164).  SeaBIOS's
 * El Torito hard-disk emulation reads its CHS geometry from this entry's
 * "last CHS" field (the emulated drive only supports CHS reads): H=254,
 * S=63, C=1023 -> 1024x255x63 sectors, 7.8 GiB: the boot image, whose tail
 * holds boot1, must fit (tools/mkiso.py checks it).
 * The partition type stays 0 so the FAT volume is still an unpartitioned
 * one for the loader. */
    .org    0x164
    .byte   0x00, 0x00, 0x00, 0x00, 0x00
    .byte   254, 0xFF, 0xFF
    .byte   0, 0, 0, 0, 0, 0, 0, 0

/* DAP at VBR offset 0x1D0 (code starts at 0x5A, so 0x176 bytes in). */
    .org    0x176
dap:
    .byte   0x10, 0
    .word   BOOT1_SECTORS
    .word   BOOT1_ADDR, 0
    .quad   0
