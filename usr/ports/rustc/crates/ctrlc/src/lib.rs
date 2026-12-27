// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// rustc's use of ctrlc is to end the process 100 ms after a Ctrl-C.  Without
// a handler the signal ends it at once, and the crate and its `nix` need no
// port.

#[derive(Debug)]
pub enum Error {}

pub fn set_handler<F: FnMut() + 'static + Send>(_handler: F) -> Result<(), Error> {
    Ok(())
}
