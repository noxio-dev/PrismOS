// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// ELF64 loader (phase 2.4): turns an executable file of the VFS into a ready
// to run address space.  Phase 3.2's last step completes the picture: a
// `PT_INTERP` is honoured -- dynamic linking.
//
// What is accepted
//   * A script: a file starting with `#!interpreter [arg]` is run through
//     its interpreter (`load_path` rewrites argv as `interpreter [arg]
//     script args...` and loads the interpreter instead, up to 4 levels
//     deep, like Linux).
//   * ELF64, little endian, x86-64, `ET_EXEC` or `ET_DYN`.  A static PIE
//     (`ET_DYN`, linked with `-pie --no-dynamic-linker`) is the natural
//     format here: user space starts at USER_BASE (512 GiB), far above the
//     2 GiB the small code model reaches, so the image is loaded at
//     USER_CODE_BASE and its `R_X86_64_RELATIVE` relocations are applied.
//     An `ET_EXEC` must be linked inside user space (USER_BASE..) already.
//   * `PT_LOAD` segments, mapped page by page with their own protection
//     (W^X: a segment that is both writable and executable is refused), the
//     file part copied, the rest (`.bss`) left zero.
//   * A `PT_INTERP` names the program interpreter (mlibc's `ld.so`, itself
//     an `ET_DYN`): it is read from the same VFS and mapped unrelocated at
//     USER_INTERP_BASE, the main image is mapped unrelocated too (the
//     interpreter relocates itself from its own `_DYNAMIC`, then the
//     program from the phdrs the auxv hands it), and the process starts
//     at the interpreter's entry with `AT_BASE` (its load bias) plus
//     `AT_PHDR` / `AT_PHNUM` / `AT_ENTRY` describing the main program.
//     `DT_NEEDED` and `DT_JMPREL` are then the interpreter's business: it
//     finds the libraries in /lib and /usr/lib and maps them with file
//     `mmap` -- the static-PIE relocation rules below apply only when
//     there is no interpreter.
//
// The initial stack follows the System V x86-64 process entry convention
// (what `_start` of any libc -- or of any dynamic linker -- expects): at the
// entry `rsp` is 16-byte aligned and points at `argc`, followed by the
// `argv` pointers, a NULL, the `envp` pointers, a NULL and the auxiliary
// vector (`AT_PHDR`, `AT_PHENT`, `AT_PHNUM`, `AT_PAGESZ`, `AT_BASE`,
// `AT_ENTRY`, `AT_RANDOM`, `AT_EXECFN`, ... terminated by `AT_NULL`); the
// strings themselves sit above, at the top of the stack.

use crate::user::abi::{self, Abi};
use crate::mem::vmm::{AddressSpace, PAGE, USER_BASE, USER_CODE_BASE, USER_END, USER_INTERP_BASE, USER_SIGCODE, USER_STACK_TOP};
use alloc::string::String;
use alloc::vec::Vec;

/// Stack given to ELF programs (the guard page below stays unmapped).
///
/// 1 MiB since phase 4.1: the binutils utilities are the first real
/// programs on the system, and `objdump -d` walks a full binary on more
/// stack than a hello world ever asked for -- 64 KiB (16 pages, the
/// phase 2.4 number) faulted eight bytes below the stack on a 1.9 MiB
/// input, measured under `prism_emu` (which runs on exactly this size).
/// 8 MiB since the Rust port: Linux's default, which compilers recurse into.
/// Only address space: a page of it exists once it is touched.
pub const ELF_STACK_SIZE: u64 = 2048 * PAGE;
/// Upper bound of the mmap region: a megabyte below the stack.
pub const MMAP_LIMIT: u64 = USER_STACK_TOP - ELF_STACK_SIZE - (1 << 20);
/// How much of an executable the loader keeps in memory: the ELF header, the
/// program headers and the `PT_INTERP` string live in the first bytes.  The
/// segments are streamed from the file, so there is no limit on the file's
/// size (the footprint is bounded by `MAX_IMAGE_SPAN`).
const HEAD_MAX: usize = 64 * 1024;
/// Bytes copied per step when a segment is streamed into the new address space.
const COPY_CHUNK: usize = 64 * 1024;
/// Largest memory footprint of the loaded segments.
pub(crate) const MAX_IMAGE_SPAN: u64 = 1 << 30;
/// Limits on what `execve` copies onto the new stack: 512 KiB for all the
/// arguments and the environment, their pointers included (`arg_cost`).  mlibc's
/// `sysconf(_SC_ARG_MAX)` says the same.
pub const MAX_ARG_BYTES: usize = 512 * 1024;
/// One string: Linux's limit, since `sh -c` takes a whole recipe as one.
pub const MAX_STRING: usize = 128 * 1024;

/// What one argument takes of `MAX_ARG_BYTES`: the string, its NUL, its pointer.
pub fn arg_cost(s: &[u8]) -> usize {
    s.len() + 1 + 8
}
const MAX_PHDRS: usize = 32;
// Phase 5.2: a static-PIE of gcc's size (cc1 / cc1plus) carries hundreds of
// thousands of R_X86_64_RELATIVE entries (vtables, tables of pointers); the
// old 1 << 16 cap refused them with ENOEXEC.  A table cannot outgrow the
// image span anyway (MAX_IMAGE_SPAN / 24 entries), so this is a sanity bound.
const MAX_RELOCS: u64 = 1 << 22;
/// Longest chain of `#!` interpreters (a script whose interpreter is a
/// script...), like Linux's limit of 4.
const MAX_SHEBANG_DEPTH: usize = 4;
/// Linux reads at most 256 bytes of the first line (BINPRM_BUF_SIZE).
const SHEBANG_MAX: usize = 256;

const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_REL: u64 = 17;
const DT_JMPREL: u64 = 23;
const R_X86_64_NONE: u32 = 0;
const R_X86_64_RELATIVE: u32 = 8;

const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_FLAGS: u64 = 8;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_EXECFN: u64 = 31;

/// Why a program could not be started.  `errno()` gives the matching Linux
/// style code for `execve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecError {
    /// The file could not be read (VFS error text).
    File(&'static str, i64),
    /// Not a loadable ELF (wrong magic / class / machine ...).
    NotElf(&'static str),
    /// A valid ELF using something the loader does not do.
    Unsupported(&'static str),
    /// Header or segment table inconsistent.
    Corrupt(&'static str),
    NoMemory,
    /// argv / envp too large.
    TooBig,
}

impl ExecError {
    pub fn errno(&self) -> i64 {
        match self {
            ExecError::File(_, e) => *e,
            ExecError::NotElf(_) | ExecError::Unsupported(_) | ExecError::Corrupt(_) => 8, // ENOEXEC
            ExecError::NoMemory => 12,                                                    // ENOMEM
            ExecError::TooBig => 7,                                                       // E2BIG
        }
    }

    pub fn what(&self) -> &'static str {
        match self {
            ExecError::File(s, _) => s,
            ExecError::NotElf(s) | ExecError::Unsupported(s) | ExecError::Corrupt(s) => s,
            ExecError::NoMemory => "out of memory",
            ExecError::TooBig => "argument list too long",
        }
    }
}

/// A program ready to run: its address space (code, data, bss and stack) and
/// the initial register state.
pub struct Loaded {
    pub aspace: AddressSpace,
    pub entry: u64,
    pub rsp: u64,
    pub argc: usize,
    /// Highest address used by a loaded segment (page aligned).
    pub image_end: u64,
    /// The system call ABI the image speaks (user/abi.rs): which loader
    /// built this address space.  `execve` publishes it on the process and
    /// the syscall entry dispatches on it from then on.
    pub abi: Abi,
}

#[derive(Clone, Copy)]
struct Seg {
    off: u64,
    vaddr: u64,
    filesz: u64,
    memsz: u64,
    flags: u32,
}

fn rd16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn rd32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn rd64(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

fn page_down(x: u64) -> u64 {
    x & !(PAGE - 1)
}
fn page_up(x: u64) -> Option<u64> {
    x.checked_add(PAGE - 1).map(page_down)
}

/// Read an executable from the VFS and load it (the `execve` front end).
/// A file starting with `#!` is a script: the interpreter named on its
/// first line is loaded instead, with the script path inserted in argv.
/// Where an executable's bytes come from.  The head (header, program
/// headers, interpreter string) is in memory; segment data is read on demand,
/// so the loader never needs the whole file at once.
pub(crate) trait Source {
    fn head(&self) -> &[u8];
    /// The file's full size.
    fn len(&self) -> u64;
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, ExecError>;
    /// The file behind it, whose pages can be mapped instead of copied.
    fn file(&self) -> Option<&crate::fs::vfs::FileRef> {
        None
    }
}

/// An executable already in memory (tests, the in-kernel callers of `load`).
struct Mem<'a>(&'a [u8]);

impl Source for Mem<'_> {
    fn head(&self) -> &[u8] {
        self.0
    }
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, ExecError> {
        let off = (off as usize).min(self.0.len());
        let n = buf.len().min(self.0.len() - off);
        buf[..n].copy_from_slice(&self.0[off..off + n]);
        Ok(n)
    }
}

/// An executable on the file system: its head in memory, the rest on disk.
pub(crate) struct Program {
    head: Vec<u8>,
    file: crate::fs::vfs::FileRef,
    size: u64,
}

impl Source for Program {
    fn head(&self) -> &[u8] {
        &self.head
    }
    fn len(&self) -> u64 {
        self.size
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, ExecError> {
        crate::fs::fsys::vfs()
            .read_ref(&self.file, off, buf)
            .map_err(|e| ExecError::File(e.as_str(), 5)) // EIO
    }
    fn file(&self) -> Option<&crate::fs::vfs::FileRef> {
        Some(&self.file)
    }
}

pub fn load_path(path: &str, argv: &[Vec<u8>], envp: &[Vec<u8>]) -> Result<Loaded, ExecError> {
    load_path_inner(path, path.as_bytes(), argv, envp, 0)
}

fn load_path_inner(
    path: &str,
    execfn: &[u8],
    argv: &[Vec<u8>],
    envp: &[Vec<u8>],
    depth: usize,
) -> Result<Loaded, ExecError> {
    let prog = read_program(path)?;
    let image = prog.head();
    if image.starts_with(b"#!") {
        if depth >= MAX_SHEBANG_DEPTH {
            return Err(ExecError::File("too many levels of #! interpreters", 40)); // ELOOP
        }
        let (interp, arg) = parse_shebang(image)?;
        // argv becomes: interp [optional-arg] script-path argv[1..]
        let mut nargv: Vec<Vec<u8>> = Vec::new();
        nargv.push(interp.as_bytes().to_vec());
        if let Some(a) = arg {
            nargv.push(a.into_bytes());
        }
        // Inside a chroot the interpreter must be given the path it can open.
        nargv.push(crate::user::process::visible_path(path).map_or_else(|| path.as_bytes().to_vec(), String::into_bytes));
        nargv.extend(argv.iter().skip(1).cloned());
        // AT_EXECFN stays the script path, like on Linux.
        let interp = crate::user::process::abs_current(&interp);
        return load_path_inner(&interp, execfn, &nargv, envp, depth + 1);
    }
    // The ELF's ABI picks the loader, before anything is mapped (user/
    // abi.rs, on positive evidence only): a PrismOS program goes to the
    // PrismOS loader below, a Linux one to the Linux layer's own
    // (linux/fs/binfmt_elf).  The two never call each other: separate
    // loaders, and a Linux program then speaks Linux's numbers to Linux's
    // own implementations (linux/syscall.rs) -- no compat handler, nothing
    // outside the kernel.  `execve` publishes the ABI on the process.
    if abi::classify(image) == Abi::Linux {
        return Ok(crate::linux::fs::binfmt_elf::load_elf_binary(&prog, execfn, argv, envp)?);
    }
    load_src(&prog, execfn, argv, envp)
}

/// Parse `#!interpreter [one optional argument]` from the first line.
/// Everything after the interpreter is passed as a single argument
/// (the Linux behaviour: `#!/usr/bin/env python -u` gives "python -u").
fn parse_shebang(image: &[u8]) -> Result<(String, Option<String>), ExecError> {
    let head = &image[2..image.len().min(SHEBANG_MAX)];
    let line = match head.iter().position(|&b| b == b'\n') {
        Some(n) => &head[..n],
        None => head,
    };
    let line = core::str::from_utf8(line)
        .map_err(|_| ExecError::NotElf("non-UTF-8 #! line"))?
        .trim(); // also drops a trailing \r
    let (interp, rest) = match line.find(|c| c == ' ' || c == '\t') {
        Some(i) => (&line[..i], line[i..].trim()),
        None => (line, ""),
    };
    if interp.is_empty() {
        return Err(ExecError::NotElf("empty #! interpreter"));
    }
    Ok((String::from(interp), if rest.is_empty() { None } else { Some(String::from(rest)) }))
}

/// Open `path`, check it is an executable regular file and read its head:
/// what both the main program and its `PT_INTERP` interpreter go through.
pub(crate) fn read_program(path: &str) -> Result<Program, ExecError> {
    use crate::fs::vfs::{FileType, FsError};
    let vfs = crate::fs::fsys::vfs();
    let errno = |e: FsError| -> ExecError {
        let code = match e {
            FsError::NotFound | FsError::NotDir => 2, // ENOENT
            FsError::IsDir => 21,                      // EISDIR
            FsError::NameTooLong => 36,                // ENAMETOOLONG
            FsError::TooBig => 8,                      // ENOEXEC
            FsError::NoSpace => 12,
            FsError::Loop => 40,
            _ => 5, // EIO
        };
        ExecError::File(e.as_str(), code)
    };
    let (file, st) = vfs.file_ref(path).map_err(errno)?;
    if st.ftype != FileType::Regular {
        return Err(if st.ftype == FileType::Dir {
            ExecError::File("is a directory", 21)
        } else {
            ExecError::File("not a regular file", 13)
        });
    }
    if st.mode & 0o111 == 0 {
        return Err(ExecError::File("permission denied (not executable)", 13)); // EACCES
    }
    let want = (st.size as usize).min(HEAD_MAX);
    let mut head: Vec<u8> = Vec::new();
    head.try_reserve_exact(want).map_err(|_| ExecError::NoMemory)?;
    head.resize(want, 0);
    let mut done = 0usize;
    while done < want {
        let n = vfs.read_ref(&file, done as u64, &mut head[done..]).map_err(errno)?;
        if n == 0 {
            break;
        }
        done += n;
    }
    head.truncate(done);
    Ok(Program { head, file, size: st.size })
}

/// One image after the header walk: the segments, the dynamic section and,
/// for the main program, a `PT_INTERP`.
struct Parsed {
    e_type: u16,
    e_entry: u64,
    e_phoff: u64,
    e_phnum: usize,
    segs: Vec<Seg>,
    dynamic: Option<Seg>,
    interp: Option<Seg>,
}

/// Walk the ELF header and the program headers: the shared front end of
/// the static and the interpreter paths.
fn parse(src: &dyn Source) -> Result<Parsed, ExecError> {
    let image = src.head();
    let file_len = src.len();
    // ---- ELF header
    if image.len() < 64 || &image[..4] != b"\x7fELF" {
        return Err(ExecError::NotElf("not an ELF file"));
    }
    if image[4] != 2 || image[5] != 1 || image[6] != 1 {
        return Err(ExecError::NotElf("not a little-endian ELF64 file"));
    }
    let e_type = rd16(image, 16).unwrap();
    if rd16(image, 18).unwrap() != EM_X86_64 {
        return Err(ExecError::NotElf("not an x86-64 executable"));
    }
    if e_type != ET_EXEC && e_type != ET_DYN {
        return Err(ExecError::NotElf("not an executable (ET_EXEC / ET_DYN)"));
    }
    let e_entry = rd64(image, 24).unwrap();
    let e_phoff = rd64(image, 32).unwrap();
    let e_phentsize = rd16(image, 54).unwrap() as usize;
    let e_phnum = rd16(image, 56).unwrap() as usize;
    if e_phentsize != 56 || e_phnum == 0 || e_phnum > MAX_PHDRS {
        return Err(ExecError::Corrupt("bad program header table"));
    }
    let ph_end = (e_phoff as usize)
        .checked_add(e_phnum * 56)
        .ok_or(ExecError::Corrupt("bad program header table"))?;
    if ph_end > image.len() {
        return Err(ExecError::Corrupt("program headers past the end of the file (or beyond its first 64 KiB)"));
    }

    // ---- program headers
    let mut segs: Vec<Seg> = Vec::new();
    let mut dynamic: Option<Seg> = None;
    let mut interp: Option<Seg> = None;
    for i in 0..e_phnum {
        let o = e_phoff as usize + i * 56;
        let p_type = rd32(image, o).unwrap();
        let s = Seg {
            flags: rd32(image, o + 4).unwrap(),
            off: rd64(image, o + 8).unwrap(),
            vaddr: rd64(image, o + 16).unwrap(),
            filesz: rd64(image, o + 32).unwrap(),
            memsz: rd64(image, o + 40).unwrap(),
        };
        match p_type {
            PT_INTERP => {
                if s.filesz == 0 || s.filesz > MAX_STRING as u64 {
                    return Err(ExecError::Corrupt("bad PT_INTERP size"));
                }
                match s.off.checked_add(s.filesz) {
                    Some(e) if e as usize <= image.len() => {}
                    _ => return Err(ExecError::Corrupt("PT_INTERP past the end of the file (or beyond its first 64 KiB)")),
                }
                interp = Some(s);
            }
            PT_DYNAMIC => dynamic = Some(s),
            PT_LOAD => {
                if s.memsz == 0 {
                    continue;
                }
                if s.filesz > s.memsz {
                    return Err(ExecError::Corrupt("segment file size exceeds its memory size"));
                }
                match s.off.checked_add(s.filesz) {
                    Some(e) if e <= file_len => {}
                    _ => return Err(ExecError::Corrupt("segment past the end of the file")),
                }
                if s.flags & PF_W != 0 && s.flags & PF_X != 0 {
                    return Err(ExecError::Unsupported("writable and executable segment (W^X)"));
                }
                segs.push(s);
            }
            _ => {}
        }
    }
    if segs.is_empty() {
        return Err(ExecError::Corrupt("no loadable segment"));
    }
    segs.sort_by_key(|s| s.vaddr);
    Ok(Parsed { e_type, e_entry, e_phoff, e_phnum, segs, dynamic, interp })
}

/// The `PT_INTERP` payload: one NUL-terminated path.
fn interp_string(image: &[u8], s: Seg) -> Result<String, ExecError> {
    let bytes = &image[s.off as usize..(s.off + s.filesz) as usize];
    let nul = bytes
        .iter()
        .position(|&b| b == 0)
        .ok_or(ExecError::Corrupt("unterminated PT_INTERP path"))?;
    if nul + 1 != bytes.len() {
        return Err(ExecError::Corrupt("bytes past the PT_INTERP path's NUL"));
    }
    if nul == 0 {
        return Err(ExecError::Corrupt("empty PT_INTERP path"));
    }
    core::str::from_utf8(&bytes[..nul])
        .map(String::from)
        .map_err(|_| ExecError::NotElf("non-UTF-8 PT_INTERP path"))
}

/// One image mapped into an address space.
struct Mapped {
    /// The image's entry point, biased to where it landed.
    entry: u64,
    /// Where the program header table ended up (the `AT_PHDR` source).
    phdr_addr: Option<u64>,
    /// Lowest mapped address (biased, page aligned).
    load_lo: u64,
    /// Highest mapped address (biased, page aligned).
    load_hi: u64,
    /// The bias the image was placed with (`AT_BASE` for an interpreter).
    bias: u64,
}

/// Place and map `p`'s segments into `aspace` around `anchor` (an `ET_DYN`
/// lands there, an `ET_EXEC` keeps its link-time addresses) and, when
/// `relocate`, apply the static-PIE relocations.  The interpreter path
/// passes `relocate == false`: a dynamic linker relocates itself from its
/// own `_DYNAMIC` (`relocateSelf`), and the kernel never applies twice
/// what `ld.so` is about to do to the program it loads.
fn map_image(
    aspace: &mut AddressSpace,
    src: &dyn Source,
    p: &Parsed,
    anchor: u64,
    relocate: bool,
) -> Result<Mapped, ExecError> {
    let segs = &p.segs;

    // ---- placement
    let lo = page_down(segs[0].vaddr);
    let mut hi_raw = 0u64;
    for s in segs {
        let end = s.vaddr.checked_add(s.memsz).ok_or(ExecError::Corrupt("segment wraps around"))?;
        hi_raw = hi_raw.max(end);
    }
    let hi = page_up(hi_raw).ok_or(ExecError::Corrupt("segment wraps around"))?;
    if hi - lo > MAX_IMAGE_SPAN {
        return Err(ExecError::Unsupported("image too large"));
    }
    let bias: u64 = if p.e_type == ET_DYN {
        anchor.wrapping_sub(lo)
    } else {
        0
    };
    let load_lo = lo.wrapping_add(bias);
    let load_hi = hi.wrapping_add(bias);
    let stack_bottom = USER_STACK_TOP - ELF_STACK_SIZE;
    if load_lo < USER_BASE || load_hi > stack_bottom - PAGE || load_hi < load_lo {
        return Err(ExecError::Unsupported("segments outside user address space"));
    }
    // The signal-return trampoline page (phase 2.5) is mapped at a fixed
    // address; an image reaching it would collide with the kernel's code.
    if page_down(vmm_sigcode()) <= load_hi && load_lo <= page_up(vmm_sigcode()).unwrap() {
        return Err(ExecError::Unsupported("segments overlap the signal trampoline page"));
    }
    // Segments must not share a page (each page has one protection).
    for w in segs.windows(2) {
        let prev_end = page_up(w[0].vaddr + w[0].memsz).unwrap();
        if page_down(w[1].vaddr) < prev_end {
            return Err(ExecError::Unsupported("segments share a page (link with -z max-page-size=4096)"));
        }
    }
    let entry = p.e_entry.wrapping_add(bias);
    if !segs.iter().any(|s| {
        s.flags & PF_X != 0 && p.e_entry >= s.vaddr && p.e_entry < s.vaddr + s.memsz
    }) {
        return Err(ExecError::Corrupt("entry point outside an executable segment"));
    }

    // ---- map the segments
    for s in segs {
        let start = page_down(s.vaddr).wrapping_add(bias);
        let len = page_up(s.vaddr + s.memsz).unwrap() - page_down(s.vaddr);
        // Code and constants: the file's own pages, shared by every process
        // that runs it (mem/filemap.rs).
        if let Some(f) = src.file().filter(|_| {
            s.flags & PF_W == 0 && s.filesz == s.memsz && s.filesz > 0 && (s.off ^ s.vaddr) & (PAGE - 1) == 0
        }) {
            if s.off + s.filesz > src.len() {
                return Err(ExecError::Corrupt("segment past the end of the file"));
            }
            let vfs = crate::fs::fsys::vfs();
            if !crate::mem::filemap::map_private(aspace, vfs, f, page_down(s.off), start, len, false, s.flags & PF_X != 0) {
                return Err(ExecError::NoMemory);
            }
            continue;
        }
        // The pages past the file's bytes (.bss) are an anonymous region: a
        // page of it exists once it is touched.
        let (w, x) = (s.flags & PF_W != 0, s.flags & PF_X != 0);
        let filled = match s.filesz {
            0 => 0,
            n => page_up(s.vaddr + n).unwrap() - page_down(s.vaddr),
        };
        if filled > 0 && !aspace.alloc_map(start, filled, w, x) {
            return Err(ExecError::NoMemory);
        }
        if filled < len {
            aspace.vm_insert(crate::mem::vma::Vma {
                start: start + filled,
                end: start + len,
                w,
                x,
                locked: false,
                kind: crate::mem::vma::VmaKind::Anon,
            });
        }
        // Stream the segment's file bytes in chunks: no whole-file buffer.
        if s.filesz > 0 {
            let mut buf: Vec<u8> = Vec::new();
            buf.try_reserve_exact(COPY_CHUNK.min(s.filesz as usize)).map_err(|_| ExecError::NoMemory)?;
            buf.resize(COPY_CHUNK.min(s.filesz as usize), 0);
            let mut done = 0u64;
            while done < s.filesz {
                let want = buf.len().min((s.filesz - done) as usize);
                let got = src.read_at(s.off + done, &mut buf[..want])?;
                if got == 0 {
                    return Err(ExecError::Corrupt("segment past the end of the file"));
                }
                if !aspace.write(s.vaddr.wrapping_add(bias).wrapping_add(done), &buf[..got], true) {
                    return Err(ExecError::Corrupt("cannot copy a segment"));
                }
                done += got as u64;
            }
        }
    }

    // ---- relocations (static PIE; see the header comment)
    if relocate {
        if let Some(d) = p.dynamic {
            apply_relocs(aspace, d, bias)?;
        }
    }

    // ---- AT_PHDR: where the program header table ended up in memory
    let phdr_addr = segs.iter().find_map(|s| {
        if p.e_phoff >= s.off && p.e_phoff + (p.e_phnum as u64) * 56 <= s.off + s.filesz {
            Some(s.vaddr.wrapping_add(bias) + (p.e_phoff - s.off))
        } else {
            None
        }
    });
    Ok(Mapped { entry, phdr_addr, load_lo, load_hi, bias })
}

/// Build the address space of the ELF `image`.  `execfn` is the path shown
/// to the program (`AT_EXECFN`).
#[allow(dead_code)]
pub fn load(image: &[u8], execfn: &[u8], argv: &[Vec<u8>], envp: &[Vec<u8>]) -> Result<Loaded, ExecError> {
    load_src(&Mem(image), execfn, argv, envp)
}

fn load_src(src: &dyn Source, execfn: &[u8], argv: &[Vec<u8>], envp: &[Vec<u8>]) -> Result<Loaded, ExecError> {
    let p = parse(src)?;

    // ---- the interpreter, when the program asks for one: read it before
    // any address-space work, so a bad PT_INTERP fails the execve cleanly
    // (the interpreter is loaded with the same rules as the program:
    // regular file, executable bit, size cap).
    let interp: Option<Program> = match p.interp {
        Some(s) => {
            let path = interp_string(src.head(), s)?;
            Some(read_program(&crate::user::process::abs_current(&path))?)
        }
        None => None,
    };

    // ---- the main image, mapped as always but left unrelocated when an
    // interpreter will do the honors: its DT_NEEDED / DT_JMPREL are then
    // the interpreter's to resolve, in user space.
    let mut aspace = AddressSpace::new().ok_or(ExecError::NoMemory)?;
    let main = map_image(&mut aspace, src, &p, USER_CODE_BASE, interp.is_none())?;

    // ---- the interpreter itself: an ET_DYN mapped unrelocated at its own
    // base.  The process starts at ITS entry; AT_BASE tells it where it
    // landed, AT_PHDR / AT_PHNUM / AT_ENTRY describe the main program.
    let (mut entry, mut at_base) = (main.entry, 0u64);
    if let Some(iimage) = &interp {
        let ip = parse(iimage)?;
        if ip.interp.is_some() {
            return Err(ExecError::Unsupported("the interpreter itself needs an interpreter"));
        }
        let im = map_image(&mut aspace, iimage, &ip, USER_INTERP_BASE, false)?;
        // Belts and braces: program at USER_CODE_BASE, interpreter at
        // USER_INTERP_BASE -- 6 GiB apart, 1 GiB spans at most, they cannot
        // meet.  Check anyway: an overlap would be silent corruption.
        if !(main.load_hi < im.load_lo || im.load_hi < main.load_lo) {
            return Err(ExecError::Unsupported("the program and its interpreter overlap"));
        }
        entry = im.entry;
        at_base = im.bias;
    }

    // ---- stack
    // An anonymous region: its pages appear at the first touch, and reclaim
    // may evict them.
    let stack_bottom = USER_STACK_TOP - ELF_STACK_SIZE;
    aspace.vm_insert(crate::mem::vma::Vma {
        start: stack_bottom,
        end: USER_STACK_TOP,
        w: true,
        x: false,
        locked: false,
        kind: crate::mem::vma::VmaKind::Anon,
    });
    let rsp = build_stack(
        &aspace,
        stack_bottom,
        argv,
        envp,
        execfn,
        main.entry,
        at_base,
        main.phdr_addr,
        p.e_phnum,
    )?;
    // ---- signal-return trampoline (phase 2.5): one r-x page holding the
    // `sigreturn` code a handler returns into.  A fork child inherits it
    // shared through the copy-on-write clone.
    if !aspace.map_sigcode() {
        return Err(ExecError::NoMemory);
    }
    Ok(Loaded { aspace, entry, rsp, argc: argv.len(), image_end: main.load_hi, abi: Abi::Prism })
}

/// The trampoline address as a plain value (import gymnastics-free).
fn vmm_sigcode() -> u64 {
    USER_SIGCODE
}

/// Apply the `R_X86_64_RELATIVE` relocations listed by `DT_RELA` (static
/// images only: a program with a `PT_INTERP` leaves every relocation to its
/// dynamic linker, and the interpreter leaves its own to `relocateSelf`).
fn apply_relocs(aspace: &mut AddressSpace, dynseg: Seg, bias: u64) -> Result<(), ExecError> {
    let base = dynseg.vaddr.wrapping_add(bias);
    let n = (dynseg.memsz / 16).min(512);
    let (mut rela, mut relasz, mut relaent) = (0u64, 0u64, 24u64);
    for i in 0..n {
        let mut e = [0u8; 16];
        if !aspace.read(base + i * 16, &mut e) {
            return Err(ExecError::Corrupt("unreadable dynamic section"));
        }
        let tag = u64::from_le_bytes(e[..8].try_into().unwrap());
        let val = u64::from_le_bytes(e[8..].try_into().unwrap());
        match tag {
            DT_NULL => break,
            DT_NEEDED => return Err(ExecError::Unsupported("needs shared libraries (DT_NEEDED)")),
            DT_REL => return Err(ExecError::Unsupported("REL relocations (only RELA)")),
            DT_JMPREL => return Err(ExecError::Unsupported("PLT relocations (link statically)")),
            DT_RELA => rela = val,
            DT_RELASZ => relasz = val,
            DT_RELAENT => relaent = val,
            _ => {}
        }
    }
    if relasz == 0 {
        return Ok(());
    }
    if relaent != 24 || relasz % 24 != 0 || relasz / 24 > MAX_RELOCS {
        return Err(ExecError::Corrupt("bad relocation table"));
    }
    // A big static PIE has hundreds of thousands of them: read them in
    // small batches (the kernel stack is 16 KiB).
    let mut table = [0u8; 24 * 32];
    for i in 0..relasz / 24 {
        let at = (i % 32) as usize * 24;
        if at == 0 {
            let n = (relasz - i * 24).min(table.len() as u64) as usize;
            if !aspace.read(rela.wrapping_add(bias) + i * 24, &mut table[..n]) {
                return Err(ExecError::Corrupt("unreadable relocation table"));
            }
        }
        let r = &table[at..at + 24];
        let off = u64::from_le_bytes(r[..8].try_into().unwrap());
        let info = u64::from_le_bytes(r[8..16].try_into().unwrap());
        let addend = u64::from_le_bytes(r[16..].try_into().unwrap());
        match (info & 0xFFFF_FFFF) as u32 {
            R_X86_64_NONE => {}
            R_X86_64_RELATIVE => {
                let val = bias.wrapping_add(addend);
                // `force`: RELRO / read-only data pages are patched too.
                if !aspace.write(off.wrapping_add(bias), &val.to_le_bytes(), true) {
                    return Err(ExecError::Corrupt("relocation outside the image"));
                }
            }
            _ => return Err(ExecError::Unsupported("relocation type (static PIE needs RELATIVE only)")),
        }
    }
    Ok(())
}

/// The 16 bytes of AT_RANDOM (stack protector canary, malloc hardening):
/// straight from the kernel CSPRNG (phase 3.5.2).
fn random16() -> [u8; 16] {
    crate::random::bytes16()
}

/// Lay out strings, auxv, envp, argv and argc on the new stack and return the
/// initial `rsp`.  `at_entry` / `at_base` are the `AT_ENTRY` / `AT_BASE`
/// values: the program's entry point and, when it is dynamically linked,
/// the load bias of its interpreter (0 for a static image).
#[allow(clippy::too_many_arguments)]
fn build_stack(
    aspace: &AddressSpace,
    stack_bottom: u64,
    argv: &[Vec<u8>],
    envp: &[Vec<u8>],
    execfn: &[u8],
    at_entry: u64,
    at_base: u64,
    phdr: Option<u64>,
    phnum: usize,
) -> Result<u64, ExecError> {
    let total: usize = argv.iter().chain(envp.iter()).map(|s| arg_cost(s)).sum::<usize>() + execfn.len() + 1;
    if total > MAX_ARG_BYTES {
        return Err(ExecError::TooBig);
    }
    let mut sp = USER_STACK_TOP;
    let put = |sp: &mut u64, s: &[u8]| -> Result<u64, ExecError> {
        *sp -= s.len() as u64 + 1;
        let mut buf = Vec::with_capacity(s.len() + 1);
        buf.extend_from_slice(s);
        buf.push(0);
        if !aspace.write(*sp, &buf, false) {
            return Err(ExecError::Corrupt("cannot write the initial stack"));
        }
        Ok(*sp)
    };
    let execfn_p = put(&mut sp, execfn)?;
    let mut env_p = Vec::with_capacity(envp.len());
    for s in envp {
        env_p.push(put(&mut sp, s)?);
    }
    let mut arg_p = Vec::with_capacity(argv.len());
    for s in argv {
        arg_p.push(put(&mut sp, s)?);
    }
    sp -= 16;
    if !aspace.write(sp, &random16(), false) {
        return Err(ExecError::Corrupt("cannot write the initial stack"));
    }
    let random_p = sp;
    sp &= !15;

    let mut aux: Vec<(u64, u64)> = Vec::new();
    if let Some(p) = phdr {
        aux.push((AT_PHDR, p));
    }
    aux.push((AT_PHENT, 56));
    aux.push((AT_PHNUM, phnum as u64));
    aux.push((AT_PAGESZ, PAGE));
    aux.push((AT_BASE, at_base));
    aux.push((AT_FLAGS, 0));
    aux.push((AT_ENTRY, at_entry));
    aux.push((AT_UID, 0));
    aux.push((AT_EUID, 0));
    aux.push((AT_GID, 0));
    aux.push((AT_EGID, 0));
    aux.push((AT_CLKTCK, 100));
    aux.push((AT_SECURE, 0));
    aux.push((AT_RANDOM, random_p));
    aux.push((AT_EXECFN, execfn_p));
    aux.push((AT_NULL, 0));

    let mut words: Vec<u64> = Vec::new();
    words.push(argv.len() as u64);
    words.extend_from_slice(&arg_p);
    words.push(0);
    words.extend_from_slice(&env_p);
    words.push(0);
    for (k, v) in &aux {
        words.push(*k);
        words.push(*v);
    }
    let rsp = (sp - words.len() as u64 * 8) & !15;
    // Leave the program some room below the arguments.
    if rsp < stack_bottom + 4 * PAGE {
        return Err(ExecError::TooBig);
    }
    let mut bytes = Vec::with_capacity(words.len() * 8);
    for w in &words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    if !aspace.write(rsp, &bytes, false) {
        return Err(ExecError::Corrupt("cannot write the initial stack"));
    }
    Ok(rsp)
}

/// Last path component (process name shown by `ps`).
pub fn base_name(path: &str) -> String {
    String::from(path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(path))
}

const _: () = assert!(USER_END > USER_BASE);