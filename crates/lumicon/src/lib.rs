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
}

impl Pen {
    fn p(&self, p: P) -> P {
        (p.0 * self.scale, p.1 * self.scale)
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
        let (c, p) = (self.p(c), self.p(p));
        self.r.quad(self.at, c, p);
        self.at = p;
    }
    fn cubic_to(&mut self, c1: P, c2: P, p: P) {
        let (p0, c1, c2, p3) = (self.at, self.p(c1), self.p(c2), self.p(p));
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

/// The coverage (0..=255) of `k` in a `px` x `px` square.
fn cover(px: usize, k: impl FnOnce(&mut Pen)) -> Vec<u8> {
    let mut pen = Pen { r: Raster::new(px, px), scale: px as f32 / GRID, start: (0.0, 0.0), at: (0.0, 0.0) };
    k(&mut pen);
    pen.close();
    pen.r.finish()
}

/// The icon in a `px` x `px` square, RGBA8 premultiplied, cut to the system's rounded square (`corner`, grid
/// units). `fallback`: the square's colour when the icon names none.
pub fn draw(icon: &Icon, px: u32, corner: f32, fallback: [u8; 4]) -> Vec<u8> {
    let n = px as usize;
    let (top, bottom) = icon.back.unwrap_or((fallback, fallback));
    // Premultiplied, 0..1.
    // `px` is the caller's (the shell's tile size), not the icon's.
    let mut acc = vec![[0.0f32; 4]; n.saturating_mul(n)];
    let pre = |c: [u8; 4]| {
        let a = f32::from(c[3]) / 255.0;
        [f32::from(c[0]) / 255.0 * a, f32::from(c[1]) / 255.0 * a, f32::from(c[2]) / 255.0 * a, a]
    };
    let (t, b) = (pre(top), pre(bottom));
    for (y, line) in acc.chunks_mut(n.max(1)).enumerate() {
        let f = (y as f32 + 0.5) / n as f32;
        let mut c = t;
        c.iter_mut().zip(b).for_each(|(c, b)| *c += (b - *c) * f);
        line.fill(c);
    }
    for s in &icon.shapes {
        let cov = cover(n, |p| p.shape(&s.kind));
        let src = pre(s.colour);
        for (d, &c) in acc.iter_mut().zip(&cov) {
            if c == 0 {
                continue;
            }
            let k = f32::from(c) / 255.0;
            let [.., alpha] = src;
            let a = alpha * k;
            d.iter_mut().zip(src).for_each(|(d, s)| *d = s * k + *d * (1.0 - a));
        }
    }
    let mask = cover(n, |p| p.rect(0.0, 0.0, GRID, GRID, corner));
    let mut out = Vec::with_capacity(acc.len().saturating_mul(4));
    for (d, &m) in acc.iter().zip(&mask) {
        let m = f32::from(m) / 255.0;
        out.extend(d.map(|v| (v * m * 255.0 + 0.5).clamp(0.0, 255.0) as u8));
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
