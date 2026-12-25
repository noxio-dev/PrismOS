// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The memory primitives the compiler emits calls to.  compiler_builtins
// provides weak versions on some toolchain configurations only, so define
// them here (strong symbols win).  `memcmp` and the rest are portable and
// live in main.rs.  A port provides its own memcpy / memmove / memset.
//
// x86-64: `rep movsq` / `rep stosq`, then the last bytes.  In ordinary RAM
// the fast-string microcode makes them equal to the byte forms, but video
// memory and emulators do one access per element: 8 bytes instead of 1.

use core::arch::asm;

#[no_mangle]
pub unsafe extern "C" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    let (mut d, mut s) = (dst, src); // advanced by the first `rep`
    if n >= 8 {
        asm!("rep movsq", inout("rcx") n / 8 => _, inout("rdi") d, inout("rsi") s,
             options(nostack, preserves_flags));
    }
    if n % 8 != 0 {
        asm!("rep movsb", inout("rcx") n % 8 => _, inout("rdi") d => _, inout("rsi") s => _,
             options(nostack, preserves_flags));
    }
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if (dst as usize) <= (src as usize) || (dst as usize) >= (src as usize) + n {
        return memcpy(dst, src, n);
    }
    asm!("std", "rep movsb", "cld",
         inout("rcx") n => _,
         inout("rdi") dst.add(n).wrapping_sub(1) => _,
         inout("rsi") src.add(n).wrapping_sub(1) => _,
         options(nostack));
    dst
}

#[no_mangle]
pub unsafe extern "C" fn memset(dst: *mut u8, c: i32, n: usize) -> *mut u8 {
    let mut d = dst;
    let word = (c as u8 as u64) * 0x0101_0101_0101_0101;
    if n >= 8 {
        asm!("rep stosq", inout("rcx") n / 8 => _, inout("rdi") d, in("rax") word,
             options(nostack, preserves_flags));
    }
    if n % 8 != 0 {
        asm!("rep stosb", inout("rcx") n % 8 => _, inout("rdi") d => _, in("rax") word,
             options(nostack, preserves_flags));
    }
    dst
}
