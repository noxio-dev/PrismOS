// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Kernel modules, the pure half: turn a relocatable ELF object (`ET_REL`, the
// output of `cc -c` or `ld -r`) into the bytes to map at a given address.
// No kernel dependency: tests/kmod_host.rs runs it on the host.
//
// The sections that occupy memory are laid out in three page-aligned groups:
// code (r-x), constants (r--) and data (rw-).  A section both writable and
// executable is refused.  A symbol the module does not define must be one the
// kernel exports.  Every offset of the file is checked: a damaged module is an
// error, never a wild write.

use alloc::string::String;
use alloc::vec::Vec;

pub const PAGE: usize = 4096;
/// Largest module once laid out.
pub const MAX_SIZE: usize = 4 * 1024 * 1024;

const SHT_SYMTAB: u32 = 2;
const SHT_RELA: u32 = 4;
const SHT_NOBITS: u32 = 8;
const SHT_REL: u32 = 9;
const SHF_WRITE: u64 = 1;
const SHF_ALLOC: u64 = 2;
const SHF_EXEC: u64 = 4;
const SHN_ABS: u16 = 0xFFF1;
const STB_WEAK: u8 = 2;

const R_64: u32 = 1;
const R_PC32: u32 = 2;
const R_PLT32: u32 = 4;
const R_GOTPCREL: u32 = 9;
const R_32: u32 = 10;
const R_32S: u32 = 11;
const R_PC64: u32 = 24;
const R_GOTPCRELX: u32 = 41;
const R_REX_GOTPCRELX: u32 = 42;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a module this kernel can read.
    Bad(&'static str),
    /// A symbol neither the module nor the kernel defines.
    Unknown(String),
    NoMemory,
}

type Res<T> = Result<T, Error>;

struct Section {
    kind: u32,
    flags: u64,
    off: usize,
    size: usize,
    link: u32,
    info: u32,
    /// Offset in the image (`SHF_ALLOC` sections).
    at: usize,
}

struct Symbol {
    name: usize,
    bind: u8,
    shndx: u16,
    value: u64,
}

/// A parsed module, laid out but not yet placed.
pub struct Plan<'a> {
    file: &'a [u8],
    sections: Vec<Section>,
    symbols: Vec<Symbol>,
    strings: &'a [u8],
    /// Symbols that need a GOT slot, in slot order.
    got: Vec<u32>,
    got_at: usize,
    /// End of the code, of the constants and of the data, whole pages.
    pub rx_end: usize,
    pub ro_end: usize,
    pub size: usize,
}

/// A module ready to be copied to the address it was linked for.
#[derive(Debug)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub init: u64,
    pub exit: Option<u64>,
}

fn take(b: &[u8], off: usize, len: usize) -> Res<&[u8]> {
    off.checked_add(len).and_then(|e| b.get(off..e)).ok_or(Error::Bad("truncated file"))
}

fn u16_at(b: &[u8], o: usize) -> Res<u16> {
    Ok(u16::from_le_bytes(take(b, o, 2)?.try_into().unwrap()))
}

fn u32_at(b: &[u8], o: usize) -> Res<u32> {
    Ok(u32::from_le_bytes(take(b, o, 4)?.try_into().unwrap()))
}

fn u64_at(b: &[u8], o: usize) -> Res<u64> {
    Ok(u64::from_le_bytes(take(b, o, 8)?.try_into().unwrap()))
}

fn size_at(b: &[u8], o: usize) -> Res<usize> {
    usize::try_from(u64_at(b, o)?).map_err(|_| Error::Bad("size out of range"))
}

fn cstr(b: &[u8], off: usize) -> Res<&str> {
    let s = b.get(off..).ok_or(Error::Bad("bad string offset"))?;
    let n = s.iter().position(|&c| c == 0).ok_or(Error::Bad("unterminated string"))?;
    core::str::from_utf8(&s[..n]).map_err(|_| Error::Bad("bad string"))
}

fn page_up(n: usize) -> usize {
    (n + PAGE - 1) & !(PAGE - 1)
}

fn sections(file: &[u8]) -> Res<(Vec<Section>, usize, usize)> {
    if file.get(..7) != Some(b"\x7fELF\x02\x01\x01".as_slice()) {
        return Err(Error::Bad("not a 64-bit ELF file"));
    }
    if u16_at(file, 16)? != 1 {
        return Err(Error::Bad("not a relocatable object"));
    }
    if u16_at(file, 18)? != 62 {
        return Err(Error::Bad("not for x86-64"));
    }
    let shoff = size_at(file, 40)?;
    let (shentsize, shnum, shstrndx) = (u16_at(file, 58)?, u16_at(file, 60)? as usize, u16_at(file, 62)? as usize);
    if shentsize != 64 {
        return Err(Error::Bad("bad section header size"));
    }
    let heads = take(file, shoff, shnum * 64)?;
    let mut out = Vec::with_capacity(shnum);
    for h in heads.chunks_exact(64) {
        let s = Section {
            kind: u32_at(h, 4)?,
            flags: u64_at(h, 8)?,
            off: size_at(h, 24)?,
            size: size_at(h, 32)?,
            link: u32_at(h, 40)?,
            info: u32_at(h, 44)?,
            at: 0,
        };
        if s.kind != SHT_NOBITS {
            take(file, s.off, s.size)?;
        }
        out.push(s);
    }
    Ok((out, shoff, shstrndx))
}

/// The `key=value` pairs of the `.modinfo` section, in order.
pub fn modinfo(file: &[u8]) -> Res<Vec<(&str, &str)>> {
    let (secs, shoff, shstrndx) = sections(file)?;
    let names = secs.get(shstrndx).ok_or(Error::Bad("no section names"))?;
    let names = take(file, names.off, names.size)?;
    let mut out = Vec::new();
    for (i, s) in secs.iter().enumerate() {
        let name = u32_at(file, shoff + i * 64)? as usize;
        if s.kind == SHT_NOBITS || cstr(names, name)? != ".modinfo" {
            continue;
        }
        for e in take(file, s.off, s.size)?.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            let e = core::str::from_utf8(e).map_err(|_| Error::Bad("bad .modinfo"))?;
            out.push(e.split_once('=').ok_or(Error::Bad("bad .modinfo"))?);
        }
    }
    Ok(out)
}

impl<'a> Plan<'a> {
    pub fn new(file: &'a [u8]) -> Res<Plan<'a>> {
        let (mut secs, shoff, _) = sections(file)?;

        let tab = secs.iter().find(|s| s.kind == SHT_SYMTAB).ok_or(Error::Bad("no symbol table"))?;
        let strs = secs.get(tab.link as usize).ok_or(Error::Bad("no symbol names"))?;
        let strings = take(file, strs.off, strs.size)?;
        let mut symbols = Vec::new();
        for s in take(file, tab.off, tab.size)?.chunks_exact(24) {
            symbols.push(Symbol {
                name: u32_at(s, 0)? as usize,
                bind: s[4] >> 4,
                shndx: u16_at(s, 6)?,
                value: u64_at(s, 8)?,
            });
        }

        // Which symbols go through the GOT.
        let mut got: Vec<u32> = Vec::new();
        for s in secs.iter().filter(|s| s.kind == SHT_RELA && applies(&secs, s)) {
            for r in take(file, s.off, s.size)?.chunks_exact(24) {
                let info = u64_at(r, 8)?;
                let sym = (info >> 32) as u32;
                if matches!(info as u32, R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX) && !got.contains(&sym) {
                    got.push(sym);
                }
            }
        }

        let mut at = 0usize;
        let mut ends = [0usize; 3];
        let mut got_at = 0;
        for group in 0..3 {
            for i in 0..secs.len() {
                let f = secs[i].flags;
                if f & SHF_ALLOC == 0 {
                    continue;
                }
                let (w, x) = (f & SHF_WRITE != 0, f & SHF_EXEC != 0);
                if w && x {
                    return Err(Error::Bad("a section is writable and executable"));
                }
                if group != if x { 0 } else if w { 2 } else { 1 } {
                    continue;
                }
                let align = size_at(file, shoff + i * 64 + 48)?.max(1);
                if !align.is_power_of_two() || align > PAGE {
                    return Err(Error::Bad("bad section alignment"));
                }
                at = (at + align - 1) & !(align - 1);
                secs[i].at = at;
                if secs[i].size > MAX_SIZE || at + secs[i].size > MAX_SIZE {
                    return Err(Error::Bad("too large"));
                }
                at += secs[i].size;
            }
            if group == 1 {
                at = (at + 7) & !7;
                got_at = at;
                at += got.len() * 8;
            }
            at = page_up(at);
            ends[group] = at;
        }
        if at == 0 || at > MAX_SIZE {
            return Err(Error::Bad("empty or too large"));
        }
        Ok(Plan { file, sections: secs, symbols, strings, got, got_at, rx_end: ends[0], ro_end: ends[1], size: at })
    }

    fn value(&self, i: u32, base: u64, kernel: &dyn Fn(&str) -> Option<u64>) -> Res<u64> {
        let s = self.symbols.get(i as usize).ok_or(Error::Bad("bad symbol index"))?;
        match s.shndx {
            0 if i == 0 => Ok(0),
            0 => {
                let name = cstr(self.strings, s.name)?;
                match kernel(name) {
                    Some(a) => Ok(a),
                    None if s.bind == STB_WEAK => Ok(0),
                    None => Err(Error::Unknown(name.into())),
                }
            }
            SHN_ABS => Ok(s.value),
            n => {
                // COMMON and the other reserved indexes are out of range too.
                let sec = self.sections.get(n as usize).filter(|s| s.flags & SHF_ALLOC != 0);
                let sec = sec.ok_or(Error::Bad("a symbol has no address"))?;
                if s.value > sec.size as u64 {
                    return Err(Error::Bad("a symbol is outside its section"));
                }
                Ok(base + sec.at as u64 + s.value)
            }
        }
    }

    fn entry(&self, want: &str, base: u64) -> Res<Option<u64>> {
        for (i, s) in self.symbols.iter().enumerate() {
            if s.bind == 0 || s.shndx == 0 || s.shndx == SHN_ABS || cstr(self.strings, s.name)? != want {
                continue;
            }
            let a = self.value(i as u32, base, &|_| None)?;
            if a - base >= self.rx_end as u64 {
                return Err(Error::Bad("an entry point is not code"));
            }
            return Ok(Some(a));
        }
        Ok(None)
    }

    /// Link the module for address `base` (page aligned).  `kernel` gives the
    /// address of an exported kernel symbol.
    pub fn link(&self, base: u64, kernel: &dyn Fn(&str) -> Option<u64>) -> Res<Image> {
        let mut out: Vec<u8> = Vec::new();
        out.try_reserve_exact(self.size).map_err(|_| Error::NoMemory)?;
        out.resize(self.size, 0);
        for s in self.sections.iter().filter(|s| s.flags & SHF_ALLOC != 0 && s.kind != SHT_NOBITS) {
            out[s.at..s.at + s.size].copy_from_slice(take(self.file, s.off, s.size)?);
        }
        for (i, &sym) in self.got.iter().enumerate() {
            let v = self.value(sym, base, kernel)?;
            let at = self.got_at + i * 8;
            out[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }
        for s in &self.sections {
            if s.kind == SHT_REL && applies(&self.sections, s) {
                return Err(Error::Bad("REL relocations"));
            }
            if s.kind != SHT_RELA || !applies(&self.sections, s) {
                continue;
            }
            let target = &self.sections[s.info as usize];
            if target.kind == SHT_NOBITS {
                return Err(Error::Bad("relocations in .bss"));
            }
            for r in take(self.file, s.off, s.size)?.chunks_exact(24) {
                let (off, info, add) = (size_at(r, 0)?, u64_at(r, 8)?, u64_at(r, 16)?);
                let (sym, kind) = ((info >> 32) as u32, info as u32);
                if kind == 0 {
                    continue;
                }
                let width = if matches!(kind, R_64 | R_PC64) { 8 } else { 4 };
                if off.checked_add(width).is_none_or(|e| e > target.size) {
                    return Err(Error::Bad("a relocation is outside its section"));
                }
                let at = target.at + off;
                let pc = base + at as u64;
                let abs = || Ok(self.value(sym, base, kernel)?.wrapping_add(add));
                let v = match kind {
                    R_64 | R_32 | R_32S => abs()?,
                    R_PC32 | R_PLT32 | R_PC64 => abs()?.wrapping_sub(pc),
                    R_GOTPCREL | R_GOTPCRELX | R_REX_GOTPCRELX => {
                        let slot = self.got.iter().position(|&g| g == sym).unwrap();
                        (base + (self.got_at + slot * 8) as u64).wrapping_add(add).wrapping_sub(pc)
                    }
                    _ => return Err(Error::Bad("unsupported relocation")),
                };
                let fits = match kind {
                    R_64 | R_PC64 => true,
                    R_32 => v <= u32::MAX as u64,
                    _ => v as i64 == v as i32 as i64,
                };
                if !fits {
                    return Err(Error::Bad("a relocation does not fit"));
                }
                out[at..at + width].copy_from_slice(&v.to_le_bytes()[..width]);
            }
        }
        let init = self.entry("km_init", base)?.ok_or(Error::Bad("no km_init"))?;
        Ok(Image { bytes: out, init, exit: self.entry("km_exit", base)? })
    }
}

/// Does relocation section `s` patch a section that is loaded?
fn applies(secs: &[Section], s: &Section) -> bool {
    secs.get(s.info as usize).is_some_and(|t| t.flags & SHF_ALLOC != 0)
}
