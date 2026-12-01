// SPDX-License-Identifier: GPL-3.0-or-later
//
// Boot splash (`splash` on the kernel command line): the PrismOS logo,
// centred on a black screen like the Windows / macOS boot screens, with a
// loading bar near the bottom (moved by `bar`, fed by the boot stages).
//
// The logo is the project's Frame.svg (viewBox 168x168) redrawn here: three
// convex polygons, the first flat, the other two with a linear gradient.  No
// floating point and no allocation (it runs before the heap is up): points
// are in 1/32 SVG unit, gradients in 10-bit fixed point, and every pixel is
// supersampled 2x2 for smooth edges.

use crate::console::gfx::Surface;

/// Screen background behind the logo.
pub const BG: (u8, u8, u8) = (0, 0, 0);

type Pt = (i64, i64);
type Stops = &'static [(i64, [u8; 3])]; // (offset in 1/1024, rgb)

// SVG coordinates x32 (exact: every SVG number is a multiple of 1/32 except
// 74.1562 and 113.203, rounded).
const FACET_L: [Pt; 4] = [(2688, 672), (2772, 2373), (2247, 3297), (504, 4536)];
const FACET_R: [Pt; 4] = [(2688, 672), (4872, 4536), (3297, 3297), (2772, 2373)];
const BASE: [Pt; 4] = [(504, 4536), (2247, 3297), (3297, 3297), (4872, 4536)];

const FLAT_L: [u8; 3] = [0x11, 0x1C, 0x38];

const G_R_P0: Pt = (2688, 672);
const G_R_P1: Pt = (4872, 4536);
const G_R: Stops = &[
    (0, [0x35, 0xE4, 0xF4]),
    (430, [0x16, 0x8B, 0xFA]),
    (778, [0x53, 0x55, 0xEA]),
    (1024, [0x92, 0x51, 0xE5]),
];

const G_B_P0: Pt = (504, 4536);
const G_B_P1: Pt = (4872, 3622);
const G_B: Stops = &[
    (0, [0xDD, 0xA6, 0x68]),
    (92, [0x95, 0x57, 0x88]),
    (328, [0x65, 0x46, 0xB6]),
    (707, [0x85, 0x49, 0xD5]),
    (1024, [0xD3, 0x46, 0xB5]),
];

// Bounding box of the artwork in the same units (x 15.75..152.25, y 21..141.75).
const BB_X: i64 = 504;
const BB_Y: i64 = 672;
const BB_W: i64 = 4368;
const BB_H: i64 = 3864;
const FRAME: i64 = 168 * 32;

/// Point strictly inside or on the border of a convex polygon (positive
/// winding, y down).
fn inside(poly: &[Pt; 4], p: Pt) -> bool {
    for i in 0..4 {
        let (ax, ay) = poly[i];
        let (bx, by) = poly[(i + 1) % 4];
        if (bx - ax) * (p.1 - ay) - (by - ay) * (p.0 - ax) < 0 {
            return false;
        }
    }
    true
}

fn gradient(stops: Stops, p0: Pt, p1: Pt, p: Pt) -> [u8; 3] {
    let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
    lerp(stops, ((p.0 - p0.0) * dx + (p.1 - p0.1) * dy) * 1024 / (dx * dx + dy * dy))
}

/// Colour of a gradient at `t` (1/1024, clamped).
fn lerp(stops: Stops, t: i64) -> [u8; 3] {
    let t = t.clamp(0, 1024);
    for w in stops.windows(2) {
        let ((o0, c0), (o1, c1)) = (w[0], w[1]);
        if t <= o1 {
            let span = (o1 - o0).max(1);
            let mut out = [0u8; 3];
            for k in 0..3 {
                out[k] = (c0[k] as i64 + (c1[k] as i64 - c0[k] as i64) * (t - o0) / span) as u8;
            }
            return out;
        }
    }
    stops[stops.len() - 1].1
}

/// Colour of the artwork at one SVG point (1/32 unit), `None` = background.
fn sample(p: Pt) -> Option<[u8; 3]> {
    if inside(&FACET_L, p) {
        Some(FLAT_L)
    } else if inside(&FACET_R, p) {
        Some(gradient(G_R, G_R_P0, G_R_P1, p))
    } else if inside(&BASE, p) {
        Some(gradient(G_B, G_B_P0, G_B_P1, p))
    } else {
        None
    }
}

/// Fill the screen with the background and draw the logo in its middle.
pub fn draw(s: &mut Surface) {
    let (sw, sh) = (s.w, s.h);
    let bg = s.rgb(BG.0, BG.1, BG.2);
    s.clear(bg);

    // The 168-unit frame is rendered `side` pixels wide: a third of the
    // short edge (the artwork itself is ~27% of it), clamped for tiny and
    // huge screens (the row buffer below holds 512 pixels).
    let side = ((sw.min(sh) / 3).clamp(32, 600)) as i64;
    let bw = ((BB_W * side + FRAME - 1) / FRAME).min(512);
    let bh = (BB_H * side + FRAME - 1) / FRAME + 1;
    let x0 = (sw as i64 - bw) / 2;
    let y0 = (sh as i64 - bh) / 2;

    let mut row = [0u32; 512];
    for py in 0..bh {
        for px in 0..bw {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            // 2x2 samples at the quarter points of the pixel.
            for (qx, qy) in [(1, 1), (3, 1), (1, 3), (3, 3)] {
                let p = (BB_X + (4 * px + qx) * FRAME / (4 * side), BB_Y + (4 * py + qy) * FRAME / (4 * side));
                let c = sample(p).unwrap_or([BG.0, BG.1, BG.2]);
                r += c[0] as u32;
                g += c[1] as u32;
                b += c[2] as u32;
            }
            row[px as usize] = s.rgb((r / 4) as u8, (g / 4) as u8, (b / 4) as u8);
        }
        s.blit_row(x0 as i32, (y0 + py) as i32, &row[..bw as usize]);
    }
}

/// Draw the loading bar at `pct` percent: a dark track near the bottom of the
/// screen, filled left to right with the logo's cyan-to-violet gradient.
pub fn bar(s: &mut Surface, pct: u32) {
    let (sw, sh) = (s.w, s.h);
    let w = (sw / 4).clamp(64, 512);
    let h = (sh / 180).clamp(3, 8);
    let x0 = (sw - w) / 2;
    let y0 = sh * 85 / 100;
    if y0 + h > sh {
        return;
    }
    let filled = w * pct.min(100) as usize / 100;
    let track = s.rgb(0x22, 0x22, 0x2A);
    let mut row = [0u32; 512];
    for (x, px) in row.iter_mut().enumerate().take(w) {
        *px = if x < filled {
            let c = lerp(G_R, (x as i64) * 1024 / w as i64);
            s.rgb(c[0], c[1], c[2])
        } else {
            track
        };
    }
    for y in 0..h {
        s.blit_row(x0 as i32, (y0 + y) as i32, &row[..w]);
    }
}
