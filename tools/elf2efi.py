#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Turn the UEFI loader, linked by GNU ld as a static PIE (sys/boot/efi/loader.ld),
into the PE32+ file the firmware loads:

    tools/elf2efi.py <in.elf> <out.efi>

PrismOS has GNU ld but no lld-link, and an ELF linker does not write PE.  The
ELF's R_X86_64_RELATIVE entries become the PE base relocations; any other
dynamic relocation is an error, the firmware could not apply it.
"""
import struct
import sys

IMAGE_BASE = 0x400000
PAGE, FILE_ALIGN = 0x1000, 0x200
CODE, INIT, DISCARD, EXEC, READ, WRITE = (0x20, 0x40, 0x02000000, 0x20000000, 0x40000000,
                                          0x80000000)
SECTIONS = ((".text", ".text", CODE | EXEC | READ),
            (".rodata", ".rdata", INIT | READ),
            (".data", ".data", INIT | READ | WRITE))
R_X86_64_RELATIVE = 8


def up(n, a):
    return (n + a - 1) // a * a


def read_elf(elf):
    if elf[:6] != b"\x7fELF\x02\x01" or struct.unpack_from("<H", elf, 18)[0] != 62:
        sys.exit("elf2efi: not an x86-64 ELF file")
    entry, _, shoff = struct.unpack_from("<QQQ", elf, 24)
    _, shnum, shstrndx = struct.unpack_from("<HHH", elf, 58)
    heads = [struct.unpack_from("<IIQQQQ", elf, shoff + 64 * i) for i in range(shnum)]
    names = heads[shstrndx][4]
    out = {}
    for name, typ, _, addr, off, size in heads:
        at = names + name
        data = bytes(size) if typ == 8 else elf[off:off + size]     # 8: SHT_NOBITS
        out[elf[at:elf.index(b"\0", at)].decode()] = (addr, bytearray(data))
    return entry, out


def convert(elf):
    entry, have = read_elf(elf)
    # ld calls a PIE that does not start at 0 ET_EXEC, so go by this instead
    if ".rela.dyn" not in have:
        sys.exit("elf2efi: no .rela.dyn: not linked with -pie?")
    parts = []
    for name, pe_name, flags in SECTIONS:
        addr, data = have[name]
        if addr % PAGE:
            sys.exit("elf2efi: %s is not page-aligned" % name)
        parts.append((pe_name, addr, data, flags))

    # The PE loader adds (load address - IMAGE_BASE) to each place.
    places = []
    rela = have[".rela.dyn"][1]
    for off, info, addend in struct.iter_unpack("<QQq", rela):
        if info != R_X86_64_RELATIVE:
            sys.exit("elf2efi: relocation type %d at %#x cannot go in a PE file"
                     % (info & 0xffffffff, off))
        for _, addr, data, _ in parts:
            if addr <= off and off + 8 <= addr + len(data):
                struct.pack_into("<Q", data, off - addr, IMAGE_BASE + addend)
                break
        else:
            sys.exit("elf2efi: relocation outside the image at %#x" % off)
        places.append(off)

    reloc = bytearray()
    places.sort()
    for page in sorted({p // PAGE for p in places}):
        items = [0xa000 | p % PAGE for p in places if p // PAGE == page]    # DIR64
        if len(items) % 2:
            items.append(0)
        reloc += struct.pack("<II%dH" % len(items), page * PAGE, 8 + 2 * len(items), *items)
    end = max(addr + len(data) for _, addr, data, _ in parts)
    reloc_at, reloc_size = up(end, PAGE), len(reloc)
    parts.append((".reloc", reloc_at, reloc, INIT | DISCARD | READ))

    headers = up(0x40 + 24 + 240 + 40 * len(parts), FILE_ALIGN)
    table, body, sizes, pos = b"", b"", {CODE: 0, INIT: 0}, headers
    for name, addr, data, flags in parts:
        raw = bytes(data).rstrip(b"\0") if name == ".data" else bytes(data)     # .bss
        raw += bytes(up(len(raw), FILE_ALIGN) - len(raw))
        table += struct.pack("<8sIIIIIIHHI", name.encode(), len(data), addr, len(raw),
                             pos if raw else 0, 0, 0, 0, 0, flags)
        sizes[flags & (CODE | INIT)] += len(raw)
        body += raw
        pos += len(raw)

    dirs = [(0, 0)] * 16
    dirs[5] = (reloc_at, reloc_size)
    dos = b"MZ" + bytes(58) + struct.pack("<I", 0x40)
    coff = struct.pack("<4sHHIIIHH", b"PE\0\0", 0x8664, len(parts), 0, 0, 0, 240, 0x22)
    opt = struct.pack("<HBBIIIII", 0x20b, 1, 0, sizes[CODE], sizes[INIT], 0, entry, parts[0][1])
    opt += struct.pack("<QIIHHHHHHIIIIHH", IMAGE_BASE, PAGE, FILE_ALIGN, 6, 0, 0, 0, 6, 0, 0,
                       up(reloc_at + reloc_size, PAGE), headers, 0,
                       10, 0x160)       # EFI application; ASLR anywhere, NX
    opt += struct.pack("<QQQQII", 1 << 20, PAGE, 1 << 20, PAGE, 0, 16)
    opt += b"".join(struct.pack("<II", *d) for d in dirs)
    head = dos + coff + opt + table
    return head + bytes(headers - len(head)) + body


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    with open(sys.argv[1], "rb") as f:
        pe = convert(f.read())
    with open(sys.argv[2], "wb") as f:
        f.write(pe)


if __name__ == "__main__":
    main()
