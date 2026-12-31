// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//! A Rust program that loads plugin.rs, as rustc loads procedural macros.
//!     pluginhost /path/libplugin.so
use std::ffi::{c_char, c_int, c_void, CStr, CString};

extern "C" {
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(lib: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

extern "C" fn say(p: *const u8, n: usize) -> u32 {
    println!("plugin: {}", std::str::from_utf8(unsafe { std::slice::from_raw_parts(p, n) }).unwrap());
    n as u32
}

type Run = extern "C" fn(u32, extern "C" fn(*const u8, usize) -> u32) -> u32;

fn load(path: &str) -> Run {
    let path = CString::new(path).unwrap();
    unsafe {
        let lib = dlopen(path.as_ptr(), 2 /* RTLD_NOW */);
        let run = if lib.is_null() { lib } else { dlsym(lib, c"plugin_run".as_ptr()) };
        if run.is_null() {
            panic!("{:?}", CStr::from_ptr(dlerror()));
        }
        std::mem::transmute::<*mut c_void, Run>(run)
    }
}

fn main() {
    let path = std::env::args().nth(1).unwrap();
    let run = load(&path);
    run(10, say);
    run(100, say);
    // from another thread: its own thread_local
    std::thread::spawn(move || run(1000, say)).join().unwrap();
    let caught = std::panic::catch_unwind(|| panic!("on purpose, in the program")).is_err();
    println!("pluginhost: caught={caught} done");
}
