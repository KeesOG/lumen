//! App icons (D86). An app may carry `icon` at its image's root: a few lines of text naming shapes and colours on a
//! 48 x 48 grid (y down). The system draws it at the screen's own pixel size, clipped to the icon's rounded square
//! (the system's shape: every icon has the same outline). The file comes from the app (foreign bytes): every number
//! is checked, sizes are bounded, and nothing is indexed by what it says.
//!
//! ```text
//! lumen-icon 1
//! # A comment. Colours: rrggbb or rrggbbaa.
//! back 34c759 1f9e48         # the square: a gradient top to bottom (one colour: flat)
//! fill ffffff                # the colour of the shapes that follow (white until said)
//! circle 24 24 10            # cx cy r
//! ring 24 24 10 3            # cx cy r width (a circle's outline, centred on r)
//! rect 10 12 28 20 6         # x y w h [corner radius]
//! line 12 12 36 36 4         # x0 y0 x1 y1 width (round ends)
//! path M 10 10 L 20 10 Q 30 10 30 20 C 30 30 20 38 10 38 Z   # filled, non-zero winding
//! ```
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use text::raster::Raster;

/// Longest icon file.
pub const MAX_BYTES: usize = 8 * 1024;
/// Most shapes, and most path points over all paths.
pub const MAX_SHAPES: usize = 64;
pub const MAX_POINTS: usize = 1024;
/// The grid's side.
pub const GRID: f32 = 48.0;
/// Coordinates may reach a grid past each side (shapes cut by the square); widths and radii up to a grid.
const LO: f32 = -GRID;
const HI: f32 = 2.0 * GRID;

pub type P = (f32, f32);

#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Move(P),
    Line(P),
    Quad(P, P),
    Cubic(P, P, P),
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Circle { c: P, r: f32 },
    Ring { c: P, r: f32, w: f32 },
    Rect { x: f32, y: f32, w: f32, h: f32, r: f32 },
    Line { a: P, b: P, w: f32 },
    Path(Vec<Seg>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    /// Straight RGBA.
    pub colour: [u8; 4],
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Icon {
    /// The square's colours, top and bottom; none: the system picks one.
    pub back: Option<([u8; 4], [u8; 4])>,
    pub shapes: Vec<Shape>,
}

fn colour(s: &str) -> Result<[u8; 4], String> {
    let bad = || format!("`{s}` is not a colour (rrggbb or rrggbbaa)");
    if !(s.len() == 6 || s.len() == 8) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let mut out = [0, 0, 0, 255];
    for (i, o) in out.iter_mut().enumerate().take(s.len() / 2) {
        let at = i.saturating_mul(2);
        let pair = s.get(at..at.saturating_add(2)).ok_or_else(bad)?;
        *o = u8::from_str_radix(pair, 16).map_err(|_| bad())?;
    }
    Ok(out)
}

fn number(s: Option<&str>, lo: f32, hi: f32) -> Result<f32, String> {
    let s = s.ok_or("a number is missing")?;
    match s.parse::<f32>() {
        Ok(v) if v.is_finite() && (lo..=hi).contains(&v) => Ok(v),
        _ => Err(format!("`{s}` is not a number from {lo} to {hi}")),
    }
}

impl Icon {
    /// Reads an icon file (foreign bytes).
    pub fn parse(bytes: &[u8]) -> Result<Icon, String> {
        if bytes.len() > MAX_BYTES {
            return Err("icon: longer than 8 KiB".into());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "icon: not UTF-8")?;
        let mut lines = text.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty());
        if lines.next() != Some("lumen-icon 1") {
            return Err("icon: the first line must be `lumen-icon 1`".into());
        }
        let mut icon = Icon::default();
        let mut fill = [255, 255, 255, 255];
        let mut points = 0usize;
        for (n, line) in lines.enumerate() {
            let at = |e: String| format!("icon: command {}: {e}", n.saturating_add(1));
            let mut w = line.split_ascii_whitespace();
            let word = w.next().unwrap_or("");
            let pos = |w: &mut std::str::SplitAsciiWhitespace| -> Result<P, String> {
                Ok((number(w.next(), LO, HI)?, number(w.next(), LO, HI)?))
            };
            let size = |w: &mut std::str::SplitAsciiWhitespace| number(w.next(), 0.0, GRID);
            let kind = match word {
                "back" => {
                    let top = colour(w.next().ok_or_else(|| at("`back` needs a colour".into()))?).map_err(at)?;
                    let bottom = w.next().map(colour).transpose().map_err(at)?.unwrap_or(top);
                    icon.back = Some((top, bottom));
                    None
                }
                "fill" => {
                    fill = colour(w.next().ok_or_else(|| at("`fill` needs a colour".into()))?).map_err(at)?;
                    None
                }
                "circle" => Some(Kind::Circle { c: pos(&mut w).map_err(at)?, r: size(&mut w).map_err(at)? }),
                "ring" => Some(Kind::Ring {
                    c: pos(&mut w).map_err(at)?,
                    r: size(&mut w).map_err(at)?,
                    w: size(&mut w).map_err(at)?,
                }),
                "rect" => {
                    let (x, y) = pos(&mut w).map_err(at)?;
                    let (wd, h) = (size(&mut w).map_err(at)?, size(&mut w).map_err(at)?);
                    let r = match w.clone().next() {
                        Some(_) => size(&mut w).map_err(at)?,
                        None => 0.0,
                    };
                    Some(Kind::Rect { x, y, w: wd, h, r })
                }
                "line" => Some(Kind::Line {
                    a: pos(&mut w).map_err(at)?,
                    b: pos(&mut w).map_err(at)?,
                    w: size(&mut w).map_err(at)?,
                }),
                "path" => {
                    let mut segs = vec![];
                    while let Some(op) = w.next() {
                        let (seg, n) = match op {
                            "M" => (Seg::Move(pos(&mut w).map_err(at)?), 1),
                            "L" => (Seg::Line(pos(&mut w).map_err(at)?), 1),
                            "Q" => (Seg::Quad(pos(&mut w).map_err(at)?, pos(&mut w).map_err(at)?), 2),
                            "C" => {
                                let (a, b, c) =
                                    (pos(&mut w).map_err(at)?, pos(&mut w).map_err(at)?, pos(&mut w).map_err(at)?);
                                (Seg::Cubic(a, b, c), 3)
                            }
                            "Z" => (Seg::Close, 0),
                            o => return Err(at(format!("`{o}` is not a path step (M L Q C Z)"))),
                        };
                        points = points
                            .checked_add(n)
                            .filter(|&p| p <= MAX_POINTS)
                            .ok_or_else(|| at(format!("more than {MAX_POINTS} path points")))?;
                        if segs.is_empty() && !matches!(seg, Seg::Move(_)) {
                            return Err(at("a path starts with M".into()));
                        }
                        segs.push(seg);
                    }
                    if segs.is_empty() {
                        return Err(at("an empty path".into()));
                    }
                    Some(Kind::Path(segs))
                }
                o => return Err(at(format!("`{o}` is not an icon command"))),
            };
            if w.next().is_some() {
                return Err(at(format!("`{word}`: too many numbers")));
            }
            if let Some(kind) = kind {
                if icon.shapes.len() >= MAX_SHAPES {
                    return Err(at(format!("more than {MAX_SHAPES} shapes")));
                }
                icon.shapes.push(Shape { colour: fill, kind });
            }
        }
        Ok(icon)
    }
}

// ---- drawing ----

/// A cubic's control points for a quarter circle: radius x this.
const K: f32 = 0.552_284_8;

/// Outlines in grid units into a raster of `scale` pixels per unit.
struct Pen {
    r: Raster,
    scale: f32,
    start: P,
    at: P,
    /// The lowest and highest y of every point given so far, pixels: no edge lies outside these rows (a curve
    /// stays inside its control points).
    lo: f32,
    hi: f32,
}

impl Pen {
    fn p(&mut self, p: P) -> P {
        let y = p.1 * self.scale;
        if y.is_nan() {
            // Not from the reader (it refuses such numbers): the rasteriser may then touch any row.
            (self.lo, self.hi) = (f32::NEG_INFINITY, f32::INFINITY);
        }
        self.lo = self.lo.min(y);
        self.hi = self.hi.max(y);
        (p.0 * self.scale, y)
    }
    fn move_to(&mut self, p: P) {
        self.close();
        self.start = self.p(p);
        self.at = self.start;
    }
    fn line_to(&mut self, p: P) {
        let p = self.p(p);
        self.r.line(self.at, p);
        self.at = p;
    }
    fn quad_to(&mut self, c: P, p: P) {
        let c = self.p(c);
        let p = self.p(p);
        self.r.quad(self.at, c, p);
        self.at = p;
    }
    fn cubic_to(&mut self, c1: P, c2: P, p: P) {
        let p0 = self.at;
        let c1 = self.p(c1);
        let c2 = self.p(c2);
        let p3 = self.p(p);
        // Flattened into n chords: off by at most 3/4 of the larger second difference / n^2; keep under 1/20 px.
        let d = |a: P, b: P, c: P| ((a.0 - 2.0 * b.0 + c.0).powi(2) + (a.1 - 2.0 * b.1 + c.1).powi(2)).sqrt();
        let dev = d(p0, c1, c2).max(d(c1, c2, p3));
        let n = ((dev * 15.0).sqrt().ceil() as usize).clamp(1, 64);
        let mut prev = p0;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let (a, b, c, e) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            let q = (a * p0.0 + b * c1.0 + c * c2.0 + e * p3.0, a * p0.1 + b * c1.1 + c * c2.1 + e * p3.1);
            self.r.line(prev, q);
            prev = q;
        }
        self.at = p3;
    }
    fn close(&mut self) {
        if self.at != self.start {
            self.r.line(self.at, self.start);
        }
        self.at = self.start;
    }

    /// A circle, clockwise on screen (`ccw`: the other way, for a hole): four quarter cubics.
    fn circle(&mut self, c: P, r: f32, ccw: bool) {
        let k = r * K;
        let s = if ccw { -1.0 } else { 1.0 };
        // East, then south (north when ccw), west, the other pole, back east; y down.
        self.move_to((c.0 + r, c.1));
        self.cubic_to((c.0 + r, c.1 + s * k), (c.0 + k, c.1 + s * r), (c.0, c.1 + s * r));
        self.cubic_to((c.0 - k, c.1 + s * r), (c.0 - r, c.1 + s * k), (c.0 - r, c.1));
        self.cubic_to((c.0 - r, c.1 - s * k), (c.0 - k, c.1 - s * r), (c.0, c.1 - s * r));
        self.cubic_to((c.0 + k, c.1 - s * r), (c.0 + r, c.1 - s * k), (c.0 + r, c.1));
        self.close();
    }

    /// A rounded rectangle, clockwise.
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        let k = r * (1.0 - K);
        let (x1, y1) = (x + w, y + h);
        self.move_to((x + r, y));
        self.line_to((x1 - r, y));
        self.cubic_to((x1 - k, y), (x1, y + k), (x1, y + r));
        self.line_to((x1, y1 - r));
        self.cubic_to((x1, y1 - k), (x1 - k, y1), (x1 - r, y1));
        self.line_to((x + r, y1));
        self.cubic_to((x + k, y1), (x, y1 - k), (x, y1 - r));
        self.line_to((x, y + r));
        self.cubic_to((x, y + k), (x + k, y), (x + r, y));
        self.close();
    }

    /// A line `w` wide with round ends: two sides joined by half circles.
    fn capsule(&mut self, a: P, b: P, w: f32) {
        let h = w / 2.0;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-4 {
            return self.circle(a, h, false);
        }
        // Along the line and across it, half the width long.
        let (ux, uy) = (dx / len * h, dy / len * h);
        let (nx, ny) = (-uy, ux);
        self.move_to((a.0 + nx, a.1 + ny));
        self.line_to((b.0 + nx, b.1 + ny));
        // Half circle around b: from +n through +u to -n.
        self.cubic_to(
            (b.0 + nx + K * ux, b.1 + ny + K * uy),
            (b.0 + ux + K * nx, b.1 + uy + K * ny),
            (b.0 + ux, b.1 + uy),
        );
        self.cubic_to(
            (b.0 + ux - K * nx, b.1 + uy - K * ny),
            (b.0 - nx + K * ux, b.1 - ny + K * uy),
            (b.0 - nx, b.1 - ny),
        );
        self.line_to((a.0 - nx, a.1 - ny));
        self.cubic_to(
            (a.0 - nx - K * ux, a.1 - ny - K * uy),
            (a.0 - ux - K * nx, a.1 - uy - K * ny),
            (a.0 - ux, a.1 - uy),
        );
        self.cubic_to(
            (a.0 - ux + K * nx, a.1 - uy + K * ny),
            (a.0 + nx - K * ux, a.1 + ny - K * uy),
            (a.0 + nx, a.1 + ny),
        );
        self.close();
    }

    fn shape(&mut self, k: &Kind) {
        match k {
            Kind::Circle { c, r } => self.circle(*c, *r, false),
            Kind::Ring { c, r, w } => {
                self.circle(*c, r + w / 2.0, false);
                if *r > w / 2.0 {
                    self.circle(*c, r - w / 2.0, true);
                }
            }
            Kind::Rect { x, y, w, h, r } => self.rect(*x, *y, *w, *h, *r),
            Kind::Line { a, b, w } => self.capsule(*a, *b, *w),
            Kind::Path(segs) => {
                for s in segs {
                    match s {
                        Seg::Move(p) => self.move_to(*p),
                        Seg::Line(p) => self.line_to(*p),
                        Seg::Quad(c, p) => self.quad_to(*c, *p),
                        Seg::Cubic(a, b, p) => self.cubic_to(*a, *b, *p),
                        Seg::Close => self.close(),
                    }
                }
                self.close();
            }
        }
    }
}

/// The coverage (0..=255) of `k` in a `px` x `px` square, and the rows it can be other than 0 in.
fn cover(px: usize, k: impl FnOnce(&mut Pen)) -> (Vec<u8>, std::ops::Range<usize>) {
    let mut pen = Pen {
        r: Raster::new(px, px),
        scale: px as f32 / GRID,
        start: (0.0, 0.0),
        at: (0.0, 0.0),
        lo: f32::INFINITY,
        hi: f32::NEG_INFINITY,
    };
    k(&mut pen);
    pen.close();
    // Float to integer casts stop at the ends (a NaN gives 0); no points: an empty range.
    let rows = (pen.lo.floor().max(0.0) as usize).min(px)..(pen.hi.ceil().max(0.0) as usize).min(px);
    (pen.r.finish(), rows)
}

/// A colour premultiplied, 0..1.
fn pre(c: [u8; 4]) -> [f32; 4] {
    let a = f32::from(c[3]) / 255.0;
    [f32::from(c[0]) / 255.0 * a, f32::from(c[1]) / 255.0 * a, f32::from(c[2]) / 255.0 * a, a]
}

/// `src` (premultiplied) laid over `dst` where `cov` says, pixel for pixel: NEON on arm64 (D129), else
/// [`blend_ref`].
fn blend(dst: &mut [[f32; 4]], cov: &[u8], src: [f32; 4]) {
    #[cfg(target_arch = "aarch64")]
    {
        let n = dst.len().min(cov.len()) & !3;
        if n > 0 {
            // SAFETY: `n` is a positive multiple of 4, `dst` holds at least `n` pixels of four floats and `cov`
            // at least `n` bytes; the assembly reads and writes those and the four floats of `src`, nothing else.
            unsafe { blend_neon(dst.as_mut_ptr().cast(), cov.as_ptr(), n, &src) };
        }
        if let (Some(d), Some(c)) = (dst.get_mut(n..), cov.get(n..)) {
            blend_ref(d, c, src);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    blend_ref(dst, cov, src);
}

/// The reference for [`blend`]: one pixel at a time.
fn blend_ref(dst: &mut [[f32; 4]], cov: &[u8], src: [f32; 4]) {
    for (d, &c) in dst.iter_mut().zip(cov) {
        if c == 0 {
            continue;
        }
        let k = f32::from(c) / 255.0;
        let [.., alpha] = src;
        let a = alpha * k;
        d.iter_mut().zip(src).for_each(|(d, s)| *d = s * k + *d * (1.0 - a));
    }
}

/// Four pixels a step, each pixel's four channels in the lanes of one vector. A group with no coverage is
/// stepped over, and a pixel of no coverage inside a covered group keeps its value. The operations and their
/// order are the reference's, so the picture's bytes are too.
///
/// # Safety
/// `n` is a positive multiple of 4; `dst` is readable and writable for `4 * n` floats, `cov` readable for `n`
/// bytes.
#[cfg(target_arch = "aarch64")]
unsafe fn blend_neon(dst: *mut f32, cov: *const u8, n: usize, src: &[f32; 4]) {
    // SAFETY: the caller's contract; each step reads 4 bytes of `cov` and reads and writes 16 floats of `dst`,
    // `n / 4` steps; `src` is four floats.
    unsafe {
        core::arch::asm!(
            "ld1 {{v16.4s}}, [{src}]",        // the colour
            "dup v17.4s, v16.s[3]",           // its alpha
            "fmov v18.4s, #1.0",
            "mov {c:w}, #0x437f0000",         // 255.0
            "dup v19.4s, {c:w}",
            "2:",
            "ldr {c:w}, [{cov}], #4",
            "cbz {c:w}, 3f",
            "fmov s0, {c:w}",
            "uxtl v0.8h, v0.8b",
            "uxtl v0.4s, v0.4h",
            "ucvtf v0.4s, v0.4s",
            "fdiv v0.4s, v0.4s, v19.4s",      // k of the four pixels
            "fmul v1.4s, v17.4s, v0.4s",      // a = alpha * k
            "fsub v1.4s, v18.4s, v1.4s",      // 1 - a
            "ld1 {{v4.4s, v5.4s, v6.4s, v7.4s}}, [{dst}]",
            "fcmeq v20.4s, v0.4s, #0.0",      // the pixels of no coverage: they keep their value
            "dup v2.4s, v0.s[0]",
            "dup v3.4s, v1.s[0]",
            "dup v21.4s, v20.s[0]",
            "fmul v2.4s, v16.4s, v2.4s",      // src * k
            "fmul v3.4s, v4.4s, v3.4s",       // dst * (1 - a)
            "fadd v2.4s, v2.4s, v3.4s",
            "bif v4.16b, v2.16b, v21.16b", // unless the pixel has no coverage
            "dup v2.4s, v0.s[1]",
            "dup v3.4s, v1.s[1]",
            "dup v21.4s, v20.s[1]",
            "fmul v2.4s, v16.4s, v2.4s",
            "fmul v3.4s, v5.4s, v3.4s",
            "fadd v2.4s, v2.4s, v3.4s",
            "bif v5.16b, v2.16b, v21.16b",
            "dup v2.4s, v0.s[2]",
            "dup v3.4s, v1.s[2]",
            "dup v21.4s, v20.s[2]",
            "fmul v2.4s, v16.4s, v2.4s",
            "fmul v3.4s, v6.4s, v3.4s",
            "fadd v2.4s, v2.4s, v3.4s",
            "bif v6.16b, v2.16b, v21.16b",
            "dup v2.4s, v0.s[3]",
            "dup v3.4s, v1.s[3]",
            "dup v21.4s, v20.s[3]",
            "fmul v2.4s, v16.4s, v2.4s",
            "fmul v3.4s, v7.4s, v3.4s",
            "fadd v2.4s, v2.4s, v3.4s",
            "bif v7.16b, v2.16b, v21.16b",
            "st1 {{v4.4s, v5.4s, v6.4s, v7.4s}}, [{dst}]",
            "3:",
            "add {dst}, {dst}, #64",
            "subs {n}, {n}, #4",
            "b.ne 2b",
            src = in(reg) src.as_ptr(),
            dst = inout(reg) dst => _,
            cov = inout(reg) cov => _,
            n = inout(reg) n => _,
            c = out(reg) _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _,
            out("v7") _, out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _,
            options(nostack),
        );
    }
}

/// The finished picture as bytes: each pixel of `acc` (premultiplied, 0..1) times its `mask`, appended to
/// `out` as RGBA8. NEON on arm64 (D129), else [`pack_ref`].
fn pack(acc: &[[f32; 4]], mask: &[u8], out: &mut Vec<u8>) {
    #[cfg(target_arch = "aarch64")]
    {
        let n = acc.len().min(mask.len()) & !3;
        let at = out.len();
        // Zeroed first, then written over: no uninitialised byte is ever visible.
        out.resize(at.saturating_add(n.saturating_mul(4)), 0);
        if let Some(to) = out.get_mut(at..).filter(|to| n > 0 && to.len() == n.saturating_mul(4)) {
            // SAFETY: `n` is a positive multiple of 4; `acc` holds at least `n` pixels of four floats, `mask`
            // at least `n` bytes, and `to` is exactly `4 * n` bytes; the assembly touches nothing else.
            unsafe { pack_neon(acc.as_ptr().cast(), mask.as_ptr(), to.as_mut_ptr(), n) };
        }
        if let (Some(a), Some(m)) = (acc.get(n..), mask.get(n..)) {
            pack_ref(a, m, out);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    pack_ref(acc, mask, out);
}

/// The reference for [`pack`]: one pixel at a time.
fn pack_ref(acc: &[[f32; 4]], mask: &[u8], out: &mut Vec<u8>) {
    for (d, &m) in acc.iter().zip(mask) {
        let m = f32::from(m) / 255.0;
        out.extend(d.map(|v| (v * m * 255.0 + 0.5).clamp(0.0, 255.0) as u8));
    }
}

/// Four pixels a step, each pixel's four channels in the lanes of one vector: times the mask, times 255, plus
/// a half, clamped, cut to whole numbers and narrowed to 16 bytes. The reference's operations in its order.
///
/// # Safety
/// `n` is a positive multiple of 4; `acc` is readable for `4 * n` floats, `mask` for `n` bytes; `out` is
/// writable for `4 * n` bytes.
#[cfg(target_arch = "aarch64")]
unsafe fn pack_neon(acc: *const f32, mask: *const u8, out: *mut u8, n: usize) {
    // SAFETY: the caller's contract; each step reads 16 floats of `acc` and 4 bytes of `mask` and writes 16
    // bytes of `out`, `n / 4` steps.
    unsafe {
        core::arch::asm!(
            "movi v17.4s, #0",
            "fmov v18.4s, #0.5",
            "mov {c:w}, #0x437f0000",         // 255.0
            "dup v19.4s, {c:w}",
            "2:",
            "ldr {c:w}, [{mask}], #4",
            "fmov s0, {c:w}",
            "uxtl v0.8h, v0.8b",
            "uxtl v0.4s, v0.4h",
            "ucvtf v0.4s, v0.4s",
            "fdiv v0.4s, v0.4s, v19.4s",      // m of the four pixels
            "ld1 {{v4.4s, v5.4s, v6.4s, v7.4s}}, [{acc}], #64",
            "dup v1.4s, v0.s[0]",
            "dup v2.4s, v0.s[1]",
            "dup v3.4s, v0.s[2]",
            "dup v0.4s, v0.s[3]",
            "fmul v4.4s, v4.4s, v1.4s",       // v * m
            "fmul v5.4s, v5.4s, v2.4s",
            "fmul v6.4s, v6.4s, v3.4s",
            "fmul v7.4s, v7.4s, v0.4s",
            "fmul v4.4s, v4.4s, v19.4s",      // * 255
            "fmul v5.4s, v5.4s, v19.4s",
            "fmul v6.4s, v6.4s, v19.4s",
            "fmul v7.4s, v7.4s, v19.4s",
            "fadd v4.4s, v4.4s, v18.4s",      // + 0.5
            "fadd v5.4s, v5.4s, v18.4s",
            "fadd v6.4s, v6.4s, v18.4s",
            "fadd v7.4s, v7.4s, v18.4s",
            "fmax v4.4s, v4.4s, v17.4s",      // clamped as Rust's `clamp`: a NaN stays one, and becomes 0 below
            "fmax v5.4s, v5.4s, v17.4s",
            "fmax v6.4s, v6.4s, v17.4s",
            "fmax v7.4s, v7.4s, v17.4s",
            "fmin v4.4s, v4.4s, v19.4s",
            "fmin v5.4s, v5.4s, v19.4s",
            "fmin v6.4s, v6.4s, v19.4s",
            "fmin v7.4s, v7.4s, v19.4s",
            "fcvtzu v4.4s, v4.4s",
            "fcvtzu v5.4s, v5.4s",
            "fcvtzu v6.4s, v6.4s",
            "fcvtzu v7.4s, v7.4s",
            "xtn v4.4h, v4.4s",
            "xtn2 v4.8h, v5.4s",
            "xtn v6.4h, v6.4s",
            "xtn2 v6.8h, v7.4s",
            "xtn v4.8b, v4.8h",
            "xtn2 v4.16b, v6.8h",
            "st1 {{v4.16b}}, [{out}], #16",
            "subs {n}, {n}, #4",
            "b.ne 2b",
            acc = inout(reg) acc => _,
            mask = inout(reg) mask => _,
            out = inout(reg) out => _,
            n = inout(reg) n => _,
            c = out(reg) _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _,
            out("v7") _, out("v17") _, out("v18") _, out("v19") _,
            options(nostack),
        );
    }
}

/// The icon in a `px` x `px` square, RGBA8 premultiplied, cut to the system's rounded square (`corner`, grid
/// units). `fallback`: the square's colour when the icon names none.
pub fn draw(icon: &Icon, px: u32, corner: f32, fallback: [u8; 4]) -> Vec<u8> {
    draw_with(icon, px, corner, fallback, true)
}

/// [`draw`] both ways, for the tests and the speed audit: `fast` lays each shape over its own rows only, with
/// the NEON loops on arm64; else every shape over the whole square, one pixel at a time (the reference).
#[doc(hidden)]
pub fn draw_with(icon: &Icon, px: u32, corner: f32, fallback: [u8; 4], fast: bool) -> Vec<u8> {
    let n = px as usize;
    let (top, bottom) = icon.back.unwrap_or((fallback, fallback));
    // Premultiplied, 0..1.
    // `px` is the caller's (the shell's tile size), not the icon's.
    let mut acc = vec![[0.0f32; 4]; n.saturating_mul(n)];
    let (t, b) = (pre(top), pre(bottom));
    for (y, line) in acc.chunks_mut(n.max(1)).enumerate() {
        let f = (y as f32 + 0.5) / n as f32;
        let mut c = t;
        c.iter_mut().zip(b).for_each(|(c, b)| *c += (b - *c) * f);
        line.fill(c);
    }
    for s in &icon.shapes {
        let (cov, rows) = cover(n, |p| p.shape(&s.kind));
        let src = pre(s.colour);
        if fast {
            let part = rows.start.saturating_mul(n)..rows.end.saturating_mul(n);
            if let (Some(d), Some(c)) = (acc.get_mut(part.clone()), cov.get(part)) {
                blend(d, c, src);
            }
        } else {
            blend_ref(&mut acc, &cov, src);
        }
    }
    let (mask, _) = cover(n, |p| p.rect(0.0, 0.0, GRID, GRID, corner));
    let mut out = Vec::with_capacity(acc.len().saturating_mul(4));
    if fast {
        pack(&acc, &mask, &mut out);
    } else {
        pack_ref(&acc, &mask, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "lumen-icon 1\n# a test\nback 34c759 1f9e48\nfill ffffffcc\ncircle 24 24 10\n\
        ring 24 24 16 3\nrect 10 12 28 20 6\nrect 0 0 4 4\nline 12 12 36 36 4\n\
        path M 10 10 L 20 10 Q 30 10 30 20 C 30 30 20 38 10 38 Z\n";

    #[test]
    fn reads_every_command() {
        let i = Icon::parse(GOOD.as_bytes()).unwrap();
        assert_eq!(i.back, Some(([0x34, 0xc7, 0x59, 255], [0x1f, 0x9e, 0x48, 255])));
        assert_eq!(i.shapes.len(), 6);
        assert!(i.shapes.iter().all(|s| s.colour == [255, 255, 255, 0xcc]));
        assert_eq!(i.shapes[3].kind, Kind::Rect { x: 0.0, y: 0.0, w: 4.0, h: 4.0, r: 0.0 });
    }

    #[test]
    fn refuses_broken_files() {
        let bad: &[&[u8]] = &[
            b"",
            b"lumen-icon 2\n",
            b"\xff\xfe",
            b"lumen-icon 1\ncircle 24 24\n",
            b"lumen-icon 1\ncircle 24 24 10 5\n",
            b"lumen-icon 1\ncircle NaN 24 10\n",
            b"lumen-icon 1\ncircle inf 24 10\n",
            b"lumen-icon 1\ncircle 1e9 24 10\n",
            b"lumen-icon 1\ncircle 24 24 -1\n",
            b"lumen-icon 1\nfill 12345\n",
            b"lumen-icon 1\nfill zzzzzz\n",
            b"lumen-icon 1\nback\n",
            b"lumen-icon 1\npath L 1 1\n",
            b"lumen-icon 1\npath\n",
            b"lumen-icon 1\npath M 1 1 X 2 2\n",
            b"lumen-icon 1\npath M 1\n",
            b"lumen-icon 1\nsquiggle 1 2\n",
        ];
        for b in bad {
            assert!(Icon::parse(b).is_err(), "{:?}", String::from_utf8_lossy(b));
        }
        let many = format!("lumen-icon 1\n{}", "circle 1 1 1\n".repeat(MAX_SHAPES + 1));
        assert!(Icon::parse(many.as_bytes()).is_err());
        let long = format!("lumen-icon 1\npath M 0 0{}", " L 1 1".repeat(MAX_POINTS + 1));
        assert!(Icon::parse(long.as_bytes()).is_err());
        assert!(Icon::parse(&vec![b' '; MAX_BYTES + 1]).is_err());
        // Random tails of a good file never panic.
        let mut x = 0x1234_5678u32;
        for _ in 0..2000 {
            let mut b = GOOD.as_bytes().to_vec();
            for _ in 0..4 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let at = x as usize % b.len();
                b[at] = (x >> 8) as u8;
            }
            let _ = Icon::parse(&b);
        }
    }

    #[test]
    fn draws_inside_the_square() {
        let i = Icon::parse(b"lumen-icon 1\nback 000000\nfill ffffff\ncircle 24 24 12\n").unwrap();
        let px = 96;
        let out = draw(&i, px, 13.0, [0, 0, 0, 255]);
        assert_eq!(out.len(), 96 * 96 * 4);
        let at = |x: usize, y: usize| &out[(y * 96 + x) * 4..(y * 96 + x) * 4 + 4];
        assert_eq!(at(48, 48), &[255, 255, 255, 255], "the circle's middle is white");
        assert_eq!(at(48, 10), &[0, 0, 0, 255], "outside it, the square's black");
        assert_eq!(at(0, 0)[3], 0, "the square's corner is cut");
        // The circle covers pi r^2 of the square: count its coverage.
        let white: f32 = (0..96 * 96).map(|p| f32::from(out[p * 4]) / 255.0).sum();
        let r = 24.0f32;
        assert!((white - std::f32::consts::PI * r * r).abs() < 6.0, "{white}");
    }

    /// D129: the fast drawing (each shape over its own rows; NEON on arm64) gives the reference's bytes, on
    /// random icons at sizes that are and are not whole groups of 4, shapes reaching past the square included,
    /// and on icons built with broken numbers (NaN, infinities), which the reader refuses but `Icon` can hold.
    #[test]
    fn fast_drawing_gives_the_reference_bytes() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..120 {
            let mut num = |lo: f32, hi: f32| match (round % 10, rnd() % 40) {
                (9, 0) => f32::NAN,
                (9, 1) => f32::INFINITY,
                (9, 2) => -1e30,
                _ => lo + (rnd() % 10_000) as f32 / 10_000.0 * (hi - lo),
            };
            let mut shapes = vec![];
            for _ in 0..1 + round % 7 {
                let pt = |num: &mut dyn FnMut(f32, f32) -> f32| (num(LO, HI), num(LO, HI));
                let kind = match shapes.len() % 5 {
                    0 => Kind::Circle { c: pt(&mut num), r: num(0.0, GRID) },
                    1 => Kind::Ring { c: pt(&mut num), r: num(0.0, 30.0), w: num(0.0, 12.0) },
                    2 => Kind::Rect {
                        x: num(LO, GRID),
                        y: num(LO, GRID),
                        w: num(0.0, GRID),
                        h: num(0.0, GRID),
                        r: num(0.0, 12.0),
                    },
                    3 => Kind::Line { a: pt(&mut num), b: pt(&mut num), w: num(0.0, 10.0) },
                    _ => Kind::Path(vec![
                        Seg::Move(pt(&mut num)),
                        Seg::Line(pt(&mut num)),
                        Seg::Quad(pt(&mut num), pt(&mut num)),
                        Seg::Cubic(pt(&mut num), pt(&mut num), pt(&mut num)),
                        Seg::Close,
                    ]),
                };
                let c = (num(0.0, 1.0).to_bits() as u64 ^ (round as u64) << 7).to_le_bytes();
                shapes.push(Shape { colour: [c[0], c[1], c[2], if round % 3 == 0 { 255 } else { c[3] }], kind });
            }
            let back = (round % 4 != 0).then_some(([10, 200, 90, 255], [200, 30, round as u8, 128 + round as u8]));
            let icon = Icon { back, shapes };
            for px in [1u32, 3, 4, 31, 96, 104] {
                let fast = draw_with(&icon, px, 11.0, [40, 40, 40, 255], true);
                let slow = draw_with(&icon, px, 11.0, [40, 40, 40, 255], false);
                assert!(fast == slow, "round {round}, {px} px: the pictures differ");
            }
        }
    }

    /// The two loops alone, on every length and coverage, broken floats in the picture included.
    #[test]
    fn blend_and_pack_match_their_references() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for len in [0usize, 1, 3, 4, 5, 8, 63, 64, 1000] {
            for round in 0..12 {
                let mut val = || match (round, rnd() % 30) {
                    (0, 0) => f32::NAN,
                    (0, 1) => f32::INFINITY,
                    (0, 2) => -3.0,
                    (0, 3) => 1e30,
                    _ => (rnd() % 1001) as f32 / 1000.0,
                };
                let acc: Vec<[f32; 4]> = (0..len).map(|_| [val(), val(), val(), val()]).collect();
                let src = [val(), val(), val(), val()];
                // Round 1: no coverage in long runs (the step over a bare group); round 2: all full.
                let cov: Vec<u8> = (0..len)
                    .map(|i| match round {
                        1 if (i / 9) % 2 == 0 => 0,
                        2 => 255,
                        _ => rnd() as u8,
                    })
                    .collect();
                let (mut fast, mut slow) = (acc.clone(), acc.clone());
                blend(&mut fast, &cov, src);
                blend_ref(&mut slow, &cov, src);
                let bits = |v: &[[f32; 4]]| -> Vec<u32> {
                    // A NaN is a NaN whatever its bits; +0 and -0 are the same value.
                    v.iter().flatten().map(|f| if f.is_nan() { 1 } else { (f + 0.0).to_bits() }).collect()
                };
                assert_eq!(bits(&fast), bits(&slow), "blend, len {len} round {round}");
                let (mut a, mut b) = (vec![7u8], vec![7u8]);
                pack(&acc, &cov, &mut a);
                pack_ref(&acc, &cov, &mut b);
                assert_eq!(a, b, "pack, len {len} round {round}");
            }
        }
    }

    #[test]
    fn ring_and_line_cover_what_they_say() {
        let px = 96;
        let sum = |src: &[u8]| -> f32 {
            let i = Icon::parse(src).unwrap();
            let out = draw(&i, px, 0.0, [0, 0, 0, 255]);
            (0..96 * 96).map(|p| f32::from(out[p * 4]) / 255.0).sum()
        };
        // Ring: pi ((r+w/2)^2 - (r-w/2)^2) = 2 pi r w, grid units x 2 px per unit, squared.
        let ring = sum(b"lumen-icon 1\nring 24 24 10 4\n");
        let want = 2.0 * std::f32::consts::PI * 10.0 * 4.0 * 4.0;
        assert!((ring - want).abs() < want * 0.02, "{ring} {want}");
        // Line: length x width + a circle of the width.
        let line = sum(b"lumen-icon 1\nline 10 24 38 24 4\n");
        let want = (28.0 * 4.0 + std::f32::consts::PI * 4.0) * 4.0;
        assert!((line - want).abs() < want * 0.02, "{line} {want}");
    }
}
