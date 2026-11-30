// SPDX-License-Identifier: GPL-3.0-or-later
//
// Host-side tests of the terminal window size logic (phase 4.4: bash's
// tcsetwinsize answered ENOSYS, the kernel had no TIOCSWINSZ).
//
//   rustc --edition 2021 --test tests/winsize_host.rs -o /tmp/winsize_host \
//     && /tmp/winsize_host --test-threads=1

#[path = "../sys/kern/src/user/winsize_core.rs"]
mod winsize;
use winsize::*;

#[test]
fn nothing_stored_reports_the_console_grid() {
    // text_dims() is (cols, rows); winsize is row first.
    assert_eq!(resolve(0, 80, 25), [25, 80, 0, 0]);
    assert_eq!(resolve(0, 0, 0), [0, 0, 0, 0], "the serial line: zeros");
}

#[test]
fn a_stored_size_wins_over_the_console_grid() {
    let w = pack([40, 132, 1056, 800]);
    assert_eq!(resolve(w, 80, 25), [40, 132, 1056, 800]);
}

#[test]
fn pack_unpack_roundtrip_the_edges() {
    for ws in [[1, 1, 0, 0], [u16::MAX; 4], [0, 1, 0, 0], [0, 0, 0, 1], [24, 80, 640, 384]] {
        assert_eq!(unpack(pack(ws)), ws);
    }
}

#[test]
fn zero_clears_the_override() {
    // TIOCSWINSZ with all four zero stores 0 -- indistinguishable from "unset",
    // so the console geometry shows again.
    assert_eq!(pack([0; 4]), 0);
    assert_eq!(resolve(pack([0; 4]), 100, 37), [37, 100, 0, 0]);
}

#[test]
fn a_size_with_only_pixels_is_still_an_override() {
    let w = pack([0, 0, 10, 0]);
    assert_ne!(w, 0);
    assert_eq!(resolve(w, 80, 25), [0, 0, 10, 0]);
}

#[test]
fn the_console_grid_is_clamped_to_sixteen_bits() {
    assert_eq!(resolve(0, 100_000, 70_000), [u16::MAX, u16::MAX, 0, 0]);
}

#[test]
fn bytes_are_the_linux_struct_winsize() {
    // ws_row, ws_col, ws_xpixel, ws_ypixel, each u16 little-endian.
    assert_eq!(to_bytes([25, 80, 0x0300, 0x0201]), [25, 0, 80, 0, 0x00, 0x03, 0x01, 0x02]);
    assert_eq!(from_bytes([25, 0, 80, 0, 0x00, 0x03, 0x01, 0x02]), [25, 80, 0x0300, 0x0201]);
    for ws in [[24, 80, 640, 384], [u16::MAX; 4]] {
        assert_eq!(from_bytes(to_bytes(ws)), ws);
    }
}
