// SPDX-License-Identifier: GPL-3.0-or-later
//
// Terminal window size (phase 4.4): the pure half of TIOCGWINSZ /
// TIOCSWINSZ.  A tty answers its console's own text grid until somebody
// sets a size on it (bash / readline do, through tcsetwinsize, once they
// have worked the geometry out); after that the stored size is what
// TIOCGWINSZ reports, like Linux.  Setting all four fields to zero clears
// the override (back to the console's geometry).  Host-tested by
// tests/winsize_host.rs.
//
// `struct winsize { u16 ws_row, ws_col, ws_xpixel, ws_ypixel; }` is 8
// bytes, little-endian, in that order.

/// `[row, col, xpixel, ypixel]`.
pub type Winsize = [u16; 4];

/// Pack for storage in one atomic word.  All-zero is the "no override"
/// value (see `resolve`).
pub fn pack(ws: Winsize) -> u64 {
    ws[0] as u64 | (ws[1] as u64) << 16 | (ws[2] as u64) << 32 | (ws[3] as u64) << 48
}

pub fn unpack(w: u64) -> Winsize {
    [w as u16, (w >> 16) as u16, (w >> 32) as u16, (w >> 48) as u16]
}

/// What TIOCGWINSZ reports: the stored size, or the console's text grid
/// (`cols`, `rows`, as `console::text_dims` gives them -- clamped to 16
/// bits, pixel pair 0) while nothing is stored.
pub fn resolve(stored: u64, cols: usize, rows: usize) -> Winsize {
    if stored != 0 {
        return unpack(stored);
    }
    [rows.min(u16::MAX as usize) as u16, cols.min(u16::MAX as usize) as u16, 0, 0]
}

/// The `struct winsize` bytes of a size.
pub fn to_bytes(ws: Winsize) -> [u8; 8] {
    let mut b = [0u8; 8];
    for (i, v) in ws.iter().enumerate() {
        b[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
    }
    b
}

pub fn from_bytes(b: [u8; 8]) -> Winsize {
    [
        u16::from_le_bytes([b[0], b[1]]),
        u16::from_le_bytes([b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
    ]
}
