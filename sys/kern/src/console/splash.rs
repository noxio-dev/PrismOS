// SPDX-License-Identifier: GPL-3.0-or-later
//
// Boot splash (`splash` on the kernel command line): the PrismOS logo fades
// in on a deep-navy screen, then a thin rounded progress bar near the bottom
// is fed by the boot stages while a soft highlight keeps sweeping over it, so
// the screen never looks frozen even when a stage takes a while.
//
// Usage from the boot code:
//   splash::draw(s);                       // clear + logo, fully visible
//   splash::draw_alpha(s, a);              // a = 0..=256, call in a loop for a fade-in
//   splash::bar(s, pct);                   // static bar (stage change)
//   splash::tick(s, pct, frame);           // animated bar (call every ~16-33 ms,
//                                          // frame = any increasing counter)
//
// The logo is the project's Frame.svg (viewBox 168x168) redrawn here: three
// convex polygons, the first flat, the other two with a linear gradient.  No
// floating point and no allocation (it runs before the heap is up): points
// are in 1/32 SVG unit, gradients in 10-bit fixed point, and every pixel is
// supersampled 2x2 for smooth edges.

use crate::console::gfx::Surface;

/// Screen background behind the logo (deep navy, softer than pure black).
pub const BG: (u8, u8, u8) = (0x00, 0x00, 0x00);

type Pt = (i64, i64);
type Stops = &'static [(i64, [u8; 3])]; // (offset in 1/1024, rgb)

// SVG coordinates x32 (exact: every SVG number is a multiple of 1/32 except
// 74.1562 and 113.203, rounded).
const FACET_L: [Pt; 4] = [(2688, 672), (2772, 2373), (2247, 3297), (504, 4536)];
const FACET_R: [Pt; 4] = [(2688, 672), (4872, 4536), (3297, 3297), (2772, 2373)];
const BASE: [Pt; 4] = [(504, 4536), (2247, 3297), (3297, 3297), (4872, 4536)];

const FLAT_L: [u8; 3] = [0x12, 0x18, 0x28];

const G_R_P0: Pt = (2688, 672);
const G_R_P1: Pt = (4872, 4536);
const G_R: Stops = &[
    (0,    [0x00, 0xE5, 0xFF]),
    (1024, [0x18, 0x45, 0xFF]),
];

const G_B_P0: Pt = (504, 4536);
const G_B_P1: Pt = (4872, 3622);
const G_B: Stops = &[
    (0,    [0xFF, 0x9D, 0x00]),
    (1024, [0xFF, 0x00, 0x91]),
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

/// `a` over `b`, `alpha` in 0..=256.
fn mix(a: u32, b: u32, alpha: u32) -> u32 {
    (a * alpha + b * (256 - alpha)) >> 8
}

/// Fill the screen with the background and draw the logo, fully visible.
pub fn draw(s: &mut Surface) {
    let bg = s.rgb(BG.0, BG.1, BG.2);
    s.clear(bg);
    draw_alpha(s, 256);
}

/// Draw the logo blended with the background at `alpha` (0 = invisible,
/// 256 = opaque).  Does not clear the screen: call `draw` once first (or
/// clear yourself), then step `alpha` up for a fade-in.  An ease-out curve
/// (e.g. `a = 256 - (256 - t) * (256 - t) / 256`) looks smoother than a
/// linear ramp.
pub fn draw_alpha(s: &mut Surface, alpha: u32) {
    let alpha = alpha.min(256);
    let (sw, sh) = (s.w, s.h);

    // The 168-unit frame is rendered `side` pixels wide: a third of the
    // short edge (the artwork itself is ~27% of it), clamped for tiny and
    // huge screens (the row buffer below holds 512 pixels).
    let side = ((sw.min(sh) / 3).clamp(32, 600)) as i64;
    let bw = ((BB_W * side + FRAME - 1) / FRAME).min(512);
    let bh = (BB_H * side + FRAME - 1) / FRAME + 1;
    let x0 = (sw as i64 - bw) / 2;
    // Slightly above the geometric centre: optically better with the bar below.
    let y0 = (sh as i64 - bh) / 2 - (sh as i64) / 24;

    let mut row = [0u32; 512];
    for py in 0..bh {
        for px in 0..bw {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            // 2x2 samples at the quarter points of the pixel.
            for (qx, qy) in [(1, 1), (3, 1), (1, 3), (3, 3)] {
                let p = (
                    BB_X + (4 * px + qx) * FRAME / (4 * side),
                    BB_Y + (4 * py + qy) * FRAME / (4 * side),
                );
                let c = sample(p).unwrap_or([BG.0, BG.1, BG.2]);
                r += c[0] as u32;
                g += c[1] as u32;
                b += c[2] as u32;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            row[px as usize] = s.rgb(
                mix(r, BG.0 as u32, alpha) as u8,
                mix(g, BG.1 as u32, alpha) as u8,
                mix(b, BG.2 as u32, alpha) as u8,
            );
        }
        s.blit_row(x0 as i32, (y0 + py) as i32, &row[..bw as usize]);
    }
}

/// Draw the loading bar at `pct` percent, without animation.
pub fn bar(s: &mut Surface, pct: u32) {
    render_bar(s, pct, None);
}

/// Draw the loading bar and move its highlight according to `frame`.
/// Call it regularly (every 16-33 ms is plenty).  With `pct == 0` the bar is
/// "indeterminate": a short gradient segment slides along the empty track.
pub fn tick(s: &mut Surface, pct: u32, frame: u32) {
    render_bar(s, pct, Some(frame));
}

/// Rounded thin track near the bottom of the screen, filled left to right
/// with the logo's cyan-to-violet gradient; a soft highlight sweeps over the
/// filled part when `frame` is given.
fn render_bar(s: &mut Surface, pct: u32, frame: Option<u32>) {
    let (sw, sh) = (s.w, s.h);
    let w = (sw / 4).clamp(96, 512);
    let h = (sh / 200).clamp(4, 8);
    let x0 = (sw - w) / 2;
    let y0 = sh * 82 / 100;
    if y0 + h > sh {
        return;
    }
    let filled = w * pct.min(100) as usize / 100;
    let track = (0x16u32, 0x18u32, 0x24u32);

    // Highlight geometry (pixels): a soft band ~1/4 of the bar wide.
    let band = (w / 4).max(8) as i64;
    let sweep = w as i64 + 2 * band; // travel distance incl. off-screen margins
    let hx = frame.map(|f| ((f as i64 * (w as i64 / 90 + 1)) % sweep) - band);

    let mut row = [0u32; 512];
    for y in 0..h {
        for x in 0..w {
            // Capsule mask in doubled coordinates (radius = h/2 -> `h` doubled).
            let (cx, cy) = (2 * x as i64 + 1, 2 * y as i64 + 1);
            let hh = h as i64;
            let ww2 = 2 * w as i64;
            let in_capsule = if cx < hh {
                (cx - hh) * (cx - hh) + (cy - hh) * (cy - hh) <= hh * hh
            } else if cx > ww2 - hh {
                (cx - (ww2 - hh)) * (cx - (ww2 - hh)) + (cy - hh) * (cy - hh) <= hh * hh
            } else {
                true
            };
            if !in_capsule {
                row[x] = s.rgb(BG.0, BG.1, BG.2);
                continue;
            }

            let (mut r, mut g, mut b) = track;
            let grad = lerp(G_R, (x as i64) * 1024 / w as i64);
            let lit = if x < filled {
                Some((grad, 0i64)) // (colour, extra whiteness 0..255)
            } else if pct == 0 && hx.is_some() {
                // Indeterminate: the sliding segment is the only lit part.
                let d = (x as i64 - hx.unwrap()).abs();
                if d < band / 2 {
                    Some((grad, 0i64))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some((c, _)) = lit {
                r = c[0] as u32;
                g = c[1] as u32;
                b = c[2] as u32;
                // Soft highlight: triangular falloff around `hx`, adds light.
                if let Some(hx) = hx {
                    let d = (x as i64 - hx).abs();
                    if d < band {
                        let k = ((band - d) * 96 / band) as u32; // 0..96
                        r = (r + k).min(255);
                        g = (g + k).min(255);
                        b = (b + k).min(255);
                    }
                }
            }
            row[x] = s.rgb(r as u8, g as u8, b as u8);
        }
        s.blit_row(x0 as i32, (y0 + y) as i32, &row[..w]);
    }
}