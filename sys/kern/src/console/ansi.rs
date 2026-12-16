// SPDX-License-Identifier: GPL-3.0-or-later
//
// ANSI/VT102 escape-sequence interpreter for the console screens: the
// state machine turns a character stream into `Action`s the screens can
// carry out (cursor moves, erases, attributes).  What it does not know it
// swallows -- an unknown sequence must never print as garbage, which is
// exactly what made vi and the colors unreadable before this module.
//
// The subset is the one the console's users actually emit: busybox vi
// (ESC[7m / ESC[m / ESC[K / ESC[J / ESC[r;cH / ESC[H), ash's line editing
// (ESC[C/D/K and friends), printf's SGR colors (16 colors, 256-color
// ESC[38;5;n m and 24-bit ESC[38;2;r;g;b m), and the few two-character
// escapes (ESC 7/8/D/M/E/c).  Serial output never comes through here: a
// real terminal applies its own escapes, the kernel only interprets what
// lands on its own screens.

/// The standard 16-color palette (the VGA text hardware's own defaults),
/// as RGB the framebuffer console maps SGR colors into.
pub const PALETTE16: [(u8, u8, u8); 16] = [
    (0x00, 0x00, 0x00), (0xAA, 0x00, 0x00), (0x00, 0xAA, 0x00), (0xAA, 0xAA, 0x00),
    (0x00, 0x00, 0xAA), (0xAA, 0x00, 0xAA), (0x00, 0xAA, 0xAA), (0xAA, 0xAA, 0xAA),
    (0x55, 0x55, 0x55), (0xFF, 0x55, 0x55), (0x55, 0xFF, 0x55), (0xFF, 0xFF, 0x55),
    (0x55, 0x55, 0xFF), (0xFF, 0x55, 0xFF), (0x55, 0xFF, 0xFF), (0xFF, 0xFF, 0xFF),
];

/// An exact 24-bit color.
pub type Rgb = (u8, u8, u8);

/// The running text attributes, in SGR terms: two palette indices (the
/// bright half riding the high bit), reverse video, and -- when SGR
/// 38/48 chose a 256-color or 24-bit color -- an exact RGB override for
/// each side.  An override wins over the palette index it shadows; any
/// palette SGR (30-37, 39, 90-97, 0 ...) clears it again.
#[derive(Clone, Copy)]
pub struct Sgr {
    pub fg: u8,
    pub bg: u8,
    pub reverse: bool,
    pub fg_rgb: Option<Rgb>,
    pub bg_rgb: Option<Rgb>,
}

/// What the screens boot with (the kernel log's white on black).
pub const SGR_BOOT: Sgr = Sgr { fg: 15, bg: 0, reverse: false, fg_rgb: None, bg_rgb: None };
/// What `ESC[m` returns to -- light gray on black, the classic default.
pub const SGR_RESET: Sgr = Sgr { fg: 7, bg: 0, reverse: false, fg_rgb: None, bg_rgb: None };

/// The palette entry closest to `c` among the first `limit` entries
/// (squared Euclidean distance in RGB; the lowest index wins ties).
fn nearest(c: Rgb, limit: usize) -> u8 {
    let mut best = 0usize;
    let mut best_d = u32::MAX;
    for (i, p) in PALETTE16.iter().enumerate().take(limit) {
        let dr = c.0 as i32 - p.0 as i32;
        let dg = c.1 as i32 - p.1 as i32;
        let db = c.2 as i32 - p.2 as i32;
        let d = (dr * dr + dg * dg + db * db) as u32;
        if d < best_d {
            best_d = d;
            best = i;
        }
    }
    best as u8
}

/// The VGA text attribute byte for `s`: low nibble the foreground, high
/// nibble the background, reverse video swapping the two.  The text
/// hardware only has 16 colors (8 for the background), so an exact RGB
/// color is approximated by the nearest palette entry.
pub fn vga_attr(s: Sgr) -> u8 {
    let ((fi, frgb), (bi, brgb)) = if s.reverse {
        ((s.bg, s.bg_rgb), (s.fg, s.fg_rgb))
    } else {
        ((s.fg, s.fg_rgb), (s.bg, s.bg_rgb))
    };
    let fg = match frgb {
        Some(c) => nearest(c, 16),
        None => fi,
    };
    let bg = match brgb {
        Some(c) => nearest(c, 8),
        None => bi,
    };
    ((bg & 7) << 4) | (fg & 15)
}

/// The RGB pair `(foreground, background)` the framebuffer console should
/// paint for `s`, reverse video already applied: exact colors where SGR
/// gave them, `PALETTE16` otherwise.
pub fn resolve_rgb(s: Sgr) -> (Rgb, Rgb) {
    let f = s.fg_rgb.unwrap_or(PALETTE16[(s.fg & 15) as usize]);
    let b = s.bg_rgb.unwrap_or(PALETTE16[(s.bg & 15) as usize]);
    if s.reverse { (b, f) } else { (f, b) }
}

/// The xterm 256-color table: 0-15 the palette, 16-231 a 6x6x6 cube,
/// 232-255 a 24-step gray ramp.
fn color256(n: u8) -> Rgb {
    match n {
        0..=15 => PALETTE16[n as usize],
        16..=231 => {
            let n = n - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            (level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        _ => {
            let g = 8 + 10 * (n - 232);
            (g, g, g)
        }
    }
}

/// One screen operation the interpreter finished parsing.
#[derive(Clone, Copy)]
pub enum Action {
    /// Attributes for the glyphs printed from now on.
    Sgr(Sgr),
    /// Absolute cursor position, 0-based (CSI H / f).
    Cup(usize, usize),
    /// Relative cursor move (CSI A/B/C/D), (drow, dcol).
    Move(isize, isize),
    /// Absolute column (CSI G / `) or row (CSI d).
    Col(usize),
    Row(usize),
    /// Erase in line / display (CSI K / J), the VT100 parameter 0/1/2.
    EraseLine(u8),
    EraseDisplay(u8),
    /// Save / restore the cursor position (CSI s / u, ESC 7 / 8).
    SaveCursor,
    RestoreCursor,
    /// Hardware cursor visibility (CSI ?25h / ?25l).
    HideCursor,
    ShowCursor,
    /// Index (ESC D): one line down, scrolling at the bottom edge.
    Index,
    /// Reverse index (ESC M): one line up, scrolling at the top edge.
    ReverseIndex,
    /// NEL (ESC E): carriage return plus line feed.
    Nel,
    /// Full reset (ESC c): attributes home and everything erased.
    Reset,
    /// SU (CSI S): scroll the whole screen up n lines.
    ScrollUp(usize),
    /// DECSTBM (CSI t;b r): the scrolling region, (top, bottom) in the
    /// 1-based VT spelling the screens clamp into their own grid -- so
    /// `None` (no parameters, ESC[r) is just (0, "as many as there are").
    Stbm(Option<(usize, usize)>),
}

/// What `feed` makes of one character.
pub enum Out {
    /// A ground character the caller prints the usual way (including the
    /// newlines, tabs and backspaces the screens already understand).
    Print(char),
    /// Consumed by the sequence machinery -- the screen shows nothing.
    Swallow,
    /// A finished action to apply.
    Act(Action),
}

/// Sentinel parameter slot: "no parameter arrived".
const ABSENT: u32 = u32::MAX;

/// Parameter slots kept per sequence.  `ESC[0;1;38;2;r;g;b;48;2;r;g;bm`
/// needs 13, so 16 leaves some room.
const NPARAMS: usize = 16;
const LAST: usize = NPARAMS - 1;

/// One parser.  The state is per-call-chain in practice (the console
/// paths are the only feeders), so a single instance is shared by both
/// console write paths -- they write the same screens anyway.
pub struct Parser {
    /// 0 ground, 1 after ESC, 2 in CSI, 3 in OSC, 4 OSC's ESC, 5 the
    /// single designator char after an ESC's intermediates.
    st: u8,
    vals: [u32; NPARAMS],
    n: usize,
    private: bool,
    sgr: Sgr,
}

impl Parser {
    pub const fn new() -> Self {
        Parser {
            st: 0,
            vals: [ABSENT; NPARAMS],
            n: 0,
            private: false,
            sgr: SGR_BOOT,
        }
    }

    pub fn feed(&mut self, ch: char) -> Out {
        match self.st {
            0 => self.ground(ch),
            1 => self.after_esc(ch),
            2 => self.csi(ch),
            3 => self.osc(ch),
            4 => match ch {
                '\\' => {
                    self.st = 0;
                    Out::Swallow
                }
                _ => {
                    self.st = 0;
                    self.feed(ch)
                }
            },
            _ => {
                self.st = 0;
                Out::Swallow
            }
        }
    }

    fn ground(&mut self, ch: char) -> Out {
        match ch {
            '\x1b' => {
                self.st = 1;
                Out::Swallow
            }
            // The controls the screens already carry out go through.  BEL
            // and DEL are noise here -- the line editor's failed-completion
            // beep and vi's error bell ring on the serial line (a real
            // terminal acts on them), on our own screens they only ever
            // printed as '?' -- so they are swallowed.
            '\n' | '\r' | '\t' | '\x08' => Out::Print(ch),
            '\x07' | '\x7f' => Out::Swallow,
            c if (c as u32) < 0x20 => Out::Print('?'),
            c => Out::Print(c),
        }
    }

    fn after_esc(&mut self, ch: char) -> Out {
        match ch {
            '[' => {
                self.st = 2;
                self.vals = [ABSENT; NPARAMS];
                self.n = 0;
                self.private = false;
                Out::Swallow
            }
            ']' => {
                self.st = 3;
                Out::Swallow
            }
            // ESC ( B and friends: one intermediate then one designator.
            c if ('\u{20}'..='\u{2F}').contains(&c) => {
                self.st = 5;
                Out::Swallow
            }
            '7' => {
                self.st = 0;
                Out::Act(Action::SaveCursor)
            }
            '8' => {
                self.st = 0;
                Out::Act(Action::RestoreCursor)
            }
            'D' => {
                self.st = 0;
                Out::Act(Action::Index)
            }
            'M' => {
                self.st = 0;
                Out::Act(Action::ReverseIndex)
            }
            'E' => {
                self.st = 0;
                Out::Act(Action::Nel)
            }
            'c' => {
                self.st = 0;
                Out::Act(Action::Reset)
            }
            '=' | '>' => {
                self.st = 0;
                Out::Swallow
            }
            // C0 controls execute even mid-escape (ECMA 48).
            c if (c as u32) < 0x20 => {
                self.st = 0;
                self.ground(ch)
            }
            _ => {
                self.st = 0;
                Out::Swallow
            }
        }
    }

    fn csi(&mut self, ch: char) -> Out {
        if let Some(d) = ch.to_digit(10) {
            let i = self.n.min(LAST);
            self.vals[i] = if self.vals[i] == ABSENT {
                d
            } else {
                self.vals[i].saturating_mul(10).saturating_add(d).min(32_767)
            };
            return Out::Swallow;
        }
        match ch {
            ';' => {
                self.n = (self.n + 1).min(LAST);
                Out::Swallow
            }
            // Sub-parameters (SGR 38:2:r:g:b, 38:5:n) take a slot of
            // their own, exactly like ';' -- the SGR walker then reads
            // both spellings the same way.
            ':' => {
                self.n = (self.n + 1).min(LAST);
                Out::Swallow
            }
            '?' => {
                self.private = true;
                Out::Swallow
            }
            // Intermediate bytes before the final: stay open, the final
            // still terminates the sequence.
            c if ('\u{20}'..='\u{2F}').contains(&c) => Out::Swallow,
            c if ('\u{40}'..='\u{7E}').contains(&c) => {
                self.st = 0;
                self.finish(c)
            }
            // C0 and anything else: swallowed without closing, the way a
            // real terminal executes them inline.
            _ => Out::Swallow,
        }
    }

    fn osc(&mut self, ch: char) -> Out {
        match ch {
            '\x07' => {
                self.st = 0;
                Out::Swallow
            }
            '\x1b' => {
                self.st = 4;
                Out::Swallow
            }
            _ => Out::Swallow,
        }
    }

    fn param(&self, i: usize) -> Option<u32> {
        match self.vals[i.min(LAST)] {
            ABSENT => None,
            v => Some(v),
        }
    }

    /// Parameter `i` with `dflt` for absent, and 0 promoted to `dflt`
    /// (the VT100 rule for cursor distances).
    fn num(&self, i: usize, dflt: u32) -> u32 {
        self.param(i).filter(|&v| v != 0).unwrap_or(dflt).max(1)
    }

    fn finish(&mut self, f: char) -> Out {
        match f {
            'H' | 'f' => {
                let row = self.num(0, 1).min(65_535) as usize;
                let col = self.num(1, 1).min(65_535) as usize;
                Out::Act(Action::Cup(row - 1, col - 1))
            }
            'A' => Out::Act(Action::Move(-(self.num(0, 1) as isize), 0)),
            'B' => Out::Act(Action::Move(self.num(0, 1) as isize, 0)),
            'C' => Out::Act(Action::Move(0, self.num(0, 1) as isize)),
            'D' => Out::Act(Action::Move(0, -(self.num(0, 1) as isize))),
            'G' | '`' => Out::Act(Action::Col(self.num(0, 1) as usize - 1)),
            'd' => Out::Act(Action::Row(self.num(0, 1) as usize - 1)),
            'J' => Out::Act(Action::EraseDisplay(self.param(0).unwrap_or(0).min(2) as u8)),
            'K' => Out::Act(Action::EraseLine(self.param(0).unwrap_or(0).min(2) as u8)),
            'm' => Out::Act(Action::Sgr(self.sgr_params())),
            's' => Out::Act(Action::SaveCursor),
            'u' => Out::Act(Action::RestoreCursor),
            'h' | 'l' if self.private => {
                // The one private mode the screens can honour: the
                // hardware cursor's visibility.  The rest are swallowed.
                if self.num(0, 0) == 25 {
                    if f == 'h' {
                        Out::Act(Action::ShowCursor)
                    } else {
                        Out::Act(Action::HideCursor)
                    }
                } else {
                    Out::Swallow
                }
            }
            'S' => Out::Act(Action::ScrollUp(self.num(0, 1) as usize)),
            'r' => {
                // DECSTBM: the scrolling region.  1-based top;bottom, each
                // defaulting to its edge (top 1, bottom "the screen's own
                // last row" -- the screens clamp).  The screens ignore a
                // region of fewer than two lines, like xterm.
                let t = self.param(0).map(|v| (v.max(1) as usize) - 1);
                let b = self.param(1).map(|v| v as usize);
                Out::Act(Action::Stbm(match (t, b) {
                    (None, None) => None,
                    (t, b) => Some((t.unwrap_or(0), b.unwrap_or(65_535))),
                }))
            }
            // DSR, DA, IL/DL, ECH, DCH, window ops: known but not
            // implemented -- swallowed, never printed.
            _ => Out::Swallow,
        }
    }

    /// Read the color that follows an SGR 38/48 at slot `i`:
    /// `2;r;g;b` (24-bit) or `5;n` (256-color).  Returns the color (if
    /// the sequence was complete and well formed) and how many slots
    /// after `i` it occupied, so the caller never re-reads r/g/b as
    /// ordinary SGR codes.  An empty r/g/b slot counts as 0, as in xterm.
    fn extended_color(&self, i: usize) -> (Option<Rgb>, usize) {
        // Slots 0..=self.n were actually sent; anything past is ABSENT
        // filler, not a "0".
        let sent = |k: usize| k <= self.n;
        let comp = |k: usize| self.param(k).unwrap_or(0).min(255) as u8;
        match self.param(i + 1) {
            Some(2) => {
                // Some senders use the ITU form 38:2:<colorspace>:r:g:b
                // with a (usually empty) colorspace slot, which shifts
                // the components by one.  Take it when the extra slot
                // was sent too and the colorspace slot is empty.
                if sent(i + 5) && self.param(i + 2).is_none() {
                    (Some((comp(i + 3), comp(i + 4), comp(i + 5))), 5)
                } else if sent(i + 4) {
                    (Some((comp(i + 2), comp(i + 3), comp(i + 4))), 4)
                } else {
                    (None, self.n.saturating_sub(i))
                }
            }
            Some(5) => {
                if sent(i + 2) {
                    (Some(color256(comp(i + 2))), 2)
                } else {
                    (None, self.n.saturating_sub(i))
                }
            }
            // Unknown extended-color type: give up on the rest of the
            // sequence, as xterm does.
            _ => (None, self.n.saturating_sub(i)),
        }
    }

    /// Fold the collected SGR parameters into the running attribute.
    fn sgr_params(&mut self) -> Sgr {
        let mut s = self.sgr;
        let mut any = false;
        let mut i = 0;
        while i < NPARAMS {
            let Some(v) = self.param(i) else {
                i += 1;
                continue;
            };
            any = true;
            match v {
                0 => s = SGR_RESET,
                // Bold rides the palette's bright half; 22 back down.
                1 => s.fg |= 8,
                2 | 21 | 22 => s.fg &= 7,
                7 => s.reverse = true,
                27 => s.reverse = false,
                30..=37 => {
                    s.fg = (v - 30) as u8;
                    s.fg_rgb = None;
                }
                38 => {
                    let (c, used) = self.extended_color(i);
                    if let Some(c) = c {
                        s.fg_rgb = Some(c);
                    }
                    i += used;
                }
                39 => {
                    s.fg = 7;
                    s.fg_rgb = None;
                }
                40..=47 => {
                    s.bg = (v - 40) as u8;
                    s.bg_rgb = None;
                }
                48 => {
                    let (c, used) = self.extended_color(i);
                    if let Some(c) = c {
                        s.bg_rgb = Some(c);
                    }
                    i += used;
                }
                49 => {
                    s.bg = 0;
                    s.bg_rgb = None;
                }
                90..=97 => {
                    s.fg = (v - 90 + 8) as u8;
                    s.fg_rgb = None;
                }
                100..=107 => {
                    s.bg = (v - 100 + 8) as u8;
                    s.bg_rgb = None;
                }
                // Italic, underline, blink, strikes: no hardware
                // meaning here -- ignored, sequence still clean.
                _ => {}
            }
            i += 1;
        }
        if !any {
            // Bare ESC[m is a reset.
            s = SGR_RESET;
        }
        self.sgr = s;
        s
    }
}