// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//! A Rust shared library for pluginhost.rs: what a procedural macro needs.
use std::cell::Cell;
use std::collections::HashMap;

thread_local!(static CALLS: Cell<u32> = const { Cell::new(0) });

struct Dropped<'a>(&'a Cell<bool>);
impl Drop for Dropped<'_> {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

/// `call` belongs to the program: it is given back a text made here.
#[no_mangle]
pub extern "C" fn plugin_run(n: u32, call: extern "C" fn(*const u8, usize) -> u32) -> u32 {
    let calls = CALLS.with(|c| {
        c.set(c.get() + 1);
        c.get()
    });
    let words: HashMap<String, usize> = ["un", "deux", "trois"].iter().map(|w| (w.to_string(), w.len())).collect();
    let dropped = Cell::new(false);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _d = Dropped(&dropped);
        panic!("on purpose, in the library")
    }));
    let sum = std::thread::spawn(move || (1..=n).sum::<u32>()).join().unwrap();
    let text = format!("calls={calls} letters={} caught={} dropped={} sum={sum}",
                       words.values().sum::<usize>(), caught.is_err(), dropped.get());
    call(text.as_ptr(), text.len())
}
