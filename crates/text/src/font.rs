//! A TrueType (glyf) font, read in place from its file bytes (OpenType spec, Microsoft/Apple TrueType reference).
//! Tables used: head, hhea, maxp, hmtx, cmap (formats 4 and 12), loca, glyf (simple and composite glyphs), GSUB
//! `liga` (ligature substitution) and GPOS `kern` (pair adjustment). Hinting is not run: phone screens are dense
//! enough that exact coverage of the true outline reads best. Malformed data never panics: a bad glyph is empty.

use crate::var::{Axis, Coords, Var};
use std::fmt;
use std::sync::Arc;

/// Font-wide vertical metrics, in font units (y up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
}

/// Receives a glyph outline, in font units (y up). Contours are closed.
pub trait Outline {
    fn move_to(&mut self, x: f32, y: f32);
    fn line_to(&mut self, x: f32, y: f32);
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32);
    fn close(&mut self);
}

/// A font file, or (a variable font, D127) one place in its design space: [`Font::with`] gives the same file at
/// another weight or size for the cost of a reference.
#[derive(Clone)]
pub struct Font {
    data: Arc<[u8]>,
    pub metrics: Metrics,
    num_glyphs: u16,
    num_hmetrics: u16,
    loca_long: bool,
    hmtx: usize,
    loca: usize,
    glyf: usize,
    glyf_len: usize,
    /// The chosen cmap subtable: (offset, format).
    cmap: (usize, u16),
    /// Per lookup of the GSUB `liga` / GPOS `kern` feature, in lookup order: its subtables' offsets (extensions
    /// resolved).
    liga: Arc<[Vec<usize>]>,
    kern: Arc<[Vec<usize>]>,
    /// A variable font's tables, and where in its design space this font is (all zero: as its outlines are).
    var: Option<Arc<Var>>,
    coords: Coords,
}

impl fmt::Debug for Font {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Font({} glyphs, {:?})", self.num_glyphs, self.metrics)
    }
}

pub(crate) fn u16_(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(o..o.checked_add(2)?)?.try_into().ok()?))
}
pub(crate) fn i16_(d: &[u8], o: usize) -> Option<i16> {
    u16_(d, o).map(|v| v as i16)
}
pub(crate) fn u32_(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(o..o.checked_add(4)?)?.try_into().ok()?))
}

impl Font {
    pub fn new(data: Vec<u8>) -> Result<Font, String> {
        let d = &data[..];
        let ver = u32_(d, 0).ok_or("not a font: too short")?;
        if ver != 0x0001_0000 && ver != u32::from_be_bytes(*b"true") {
            return Err(format!("not a TrueType font (sfnt version {ver:#x})"));
        }
        let n = u16_(d, 4).ok_or("bad table directory")? as usize;
        let table = |tag: &[u8; 4]| -> Option<(usize, usize)> {
            (0..n).find_map(|i| {
                let r = 12 + 16 * i;
                (d.get(r..r + 4)? == tag).then(|| Some((u32_(d, r + 8)? as usize, u32_(d, r + 12)? as usize)))?
            })
        };
        let need = |tag: &[u8; 4]| table(tag).ok_or_else(|| format!("no {} table", String::from_utf8_lossy(tag)));
        let (head, _) = need(b"head")?;
        let (hhea, _) = need(b"hhea")?;
        let (maxp, _) = need(b"maxp")?;
        let (hmtx, _) = need(b"hmtx")?;
        let (loca, _) = need(b"loca")?;
        let (glyf, glyf_len) = need(b"glyf")?;
        let (cmap, _) = need(b"cmap")?;
        let bad = || "truncated table".to_string();
        let metrics = Metrics {
            units_per_em: u16_(d, head + 18).ok_or_else(bad)?,
            ascender: i16_(d, hhea + 4).ok_or_else(bad)?,
            descender: i16_(d, hhea + 6).ok_or_else(bad)?,
            line_gap: i16_(d, hhea + 8).ok_or_else(bad)?,
        };
        if metrics.units_per_em == 0 {
            return Err("unitsPerEm is 0".into());
        }
        let loca_long = i16_(d, head + 50).ok_or_else(bad)? != 0;
        let num_glyphs = u16_(d, maxp + 4).ok_or_else(bad)?;
        let num_hmetrics = u16_(d, hhea + 34).ok_or_else(bad)?;
        if num_hmetrics == 0 {
            return Err("no horizontal metrics".into());
        }
        let cmap = pick_cmap(d, cmap).ok_or("no Unicode cmap (format 4 or 12)")?;
        let liga = table(b"GSUB").map(|(o, _)| feature_subtables(d, o, b"liga", 4, 7)).unwrap_or_default();
        let kern = table(b"GPOS").map(|(o, _)| feature_subtables(d, o, b"kern", 2, 9)).unwrap_or_default();
        let var = Var::read(d, |tag| table(tag).map(|t| t.0)).map(Arc::new);
        let (liga, kern) = (Arc::from(liga), Arc::from(kern));
        let (data, coords) = (Arc::from(data), Coords::default());
        Ok(Font {
            data,
            metrics,
            num_glyphs,
            num_hmetrics,
            loca_long,
            hmtx,
            loca,
            glyf,
            glyf_len,
            cmap,
            liga,
            kern,
            var,
            coords,
        })
    }

    /// The axes a variable font can move along (weight `wght`, optical size `opsz`…); none for a fixed font.
    pub fn axes(&self) -> &[Axis] {
        self.var.as_ref().map_or(&[], |v| &v.axes)
    }

    /// This font at other axis values, in the font's own scale (`(*b"wght", 520.0)`): an axis not named stays
    /// where this font has it, a value past an axis's end is at that end. The file is shared, not copied. A
    /// fixed font: itself.
    pub fn with(&self, settings: &[([u8; 4], f32)]) -> Font {
        let coords = self.var.as_ref().map_or(Coords::default(), |v| v.coords(&self.data, self.coords, settings));
        Font { coords, ..self.clone() }
    }

    /// Where this font is on the axis `tag`, in the font's own scale (its weight); None: it has no such axis.
    pub fn value(&self, tag: &[u8; 4]) -> Option<f32> {
        let v = self.var.as_ref()?;
        let i = v.axes.iter().position(|a| &a.tag == tag)?;
        Some(v.value(&self.data, i, &self.coords))
    }

    /// Where in its design space this font is: with [`Font::file`], what tells two fonts apart.
    pub fn coords(&self) -> Coords {
        self.coords
    }

    /// The loaded file this font reads: the same number for every [`Font::with`] of one font, while it lives.
    pub fn file(&self) -> usize {
        self.data.as_ptr() as usize
    }

    /// The variable font's tables when this font is away from its default (else nothing varies).
    fn varied(&self) -> Option<&Var> {
        self.var.as_deref().filter(|_| !self.coords.is_default())
    }

    pub fn glyph_count(&self) -> u16 {
        self.num_glyphs
    }

    /// The glyph for a character; 0 (.notdef) when the font has none.
    pub fn glyph(&self, ch: char) -> u16 {
        self.map(ch as u32).unwrap_or(0)
    }

    fn map(&self, c: u32) -> Option<u16> {
        let d = &self.data[..];
        let (o, format) = self.cmap;
        match format {
            4 => {
                if c > 0xFFFF {
                    return None;
                }
                let seg2 = u16_(d, o + 6)? as usize;
                let ends = o + 14;
                let starts = ends + seg2 + 2;
                let deltas = starts + seg2;
                let ranges = deltas + seg2;
                // Segments are sorted by end code: the first whose end is >= c.
                let (mut lo, mut hi) = (0, seg2 / 2);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if (u16_(d, ends + 2 * mid)? as u32) < c {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if lo == seg2 / 2 {
                    return None;
                }
                let start = u16_(d, starts + 2 * lo)? as u32;
                if c < start {
                    return None;
                }
                let delta = u16_(d, deltas + 2 * lo)?;
                let ro = u16_(d, ranges + 2 * lo)? as usize;
                let g = if ro == 0 {
                    (c as u16).wrapping_add(delta)
                } else {
                    let g = u16_(d, ranges + 2 * lo + ro + 2 * (c - start) as usize)?;
                    if g == 0 {
                        return None;
                    }
                    g.wrapping_add(delta)
                };
                (g != 0 && g < self.num_glyphs).then_some(g)
            }
            12 => {
                let n = u32_(d, o + 12)? as usize;
                let (mut lo, mut hi) = (0, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let r = o + 16 + 12 * mid;
                    let (s, e) = (u32_(d, r)?, u32_(d, r + 4)?);
                    if c < s {
                        hi = mid;
                    } else if c > e {
                        lo = mid + 1;
                    } else {
                        let g = u32_(d, r + 8)? + (c - s);
                        return (g < self.num_glyphs as u32 && g != 0).then_some(g as u16);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Horizontal advance, font units.
    pub fn advance(&self, glyph: u16) -> u16 {
        let i = glyph.min(self.num_hmetrics - 1) as usize;
        let a = u16_(&self.data, self.hmtx + 4 * i).unwrap_or(0);
        match self.varied().and_then(|v| v.advance_delta(&self.data, glyph, &self.coords)) {
            Some(d) => (a as f32 + d).round().clamp(0.0, u16::MAX as f32) as u16,
            None => a,
        }
    }

    /// The glyph's box (x_min, y_min, x_max, y_max) in font units; None for an empty glyph (a space).
    pub fn bounds(&self, glyph: u16) -> Option<[i16; 4]> {
        let (o, len) = self.glyph_data(glyph)?;
        if len < 10 {
            return None;
        }
        if self.varied().is_some() {
            // The file's box is the default shape's: this one's is around its own points.
            let mut b = Around { lo: (f32::MAX, f32::MAX), hi: (f32::MIN, f32::MIN) };
            self.outline(glyph, &mut b);
            let edge = |v: f32| v.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            return (b.lo.0 <= b.hi.0)
                .then(|| [edge(b.lo.0.floor()), edge(b.lo.1.floor()), edge(b.hi.0.ceil()), edge(b.hi.1.ceil())]);
        }
        let d = &self.data;
        Some([i16_(d, o + 2)?, i16_(d, o + 4)?, i16_(d, o + 6)?, i16_(d, o + 8)?])
    }

    fn glyph_data(&self, glyph: u16) -> Option<(usize, usize)> {
        if glyph >= self.num_glyphs {
            return None;
        }
        let d = &self.data;
        let g = glyph as usize;
        let (a, b) = if self.loca_long {
            (u32_(d, self.loca + 4 * g)? as usize, u32_(d, self.loca + 4 * g + 4)? as usize)
        } else {
            (u16_(d, self.loca + 2 * g)? as usize * 2, u16_(d, self.loca + 2 * g + 2)? as usize * 2)
        };
        (b > a && b <= self.glyf_len).then_some((self.glyf + a, b - a))
    }

    /// Sends the glyph's outline to `out`. False if the glyph is empty or malformed (nothing, or part, was sent).
    pub fn outline(&self, glyph: u16, out: &mut impl Outline) -> bool {
        self.outline_at(glyph, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], out, 0).is_some()
    }

    /// `m` = [a, b, c, d, dx, dy]: x' = a x + c y + dx, y' = b x + d y + dy (composite components).
    fn outline_at(&self, glyph: u16, m: [f32; 6], out: &mut impl Outline, depth: u32) -> Option<()> {
        let (o, len) = self.glyph_data(glyph)?;
        let d = self.data.get(o..o + len)?;
        let contours = i16_(d, 0)?;
        let tf = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        if contours < 0 {
            if depth > 8 {
                return None;
            }
            // Its parts first (a variable font moves each part's offset), then each part's outline.
            let mut parts: Vec<(u16, [f32; 4], (f32, f32))> = vec![];
            let mut p = 10;
            loop {
                let flags = u16_(d, p)?;
                let sub = u16_(d, p + 2)?;
                p += 4;
                let (dx, dy) = if flags & 1 != 0 {
                    let v = (i16_(d, p)? as f32, i16_(d, p + 2)? as f32);
                    p += 4;
                    v
                } else {
                    let v = (*d.get(p)? as i8 as f32, *d.get(p + 1)? as i8 as f32);
                    p += 2;
                    v
                };
                // Point-matched placement (ARGS_ARE_XY_VALUES clear) is not supported: placed at the origin.
                let (dx, dy) = if flags & 2 != 0 { (dx, dy) } else { (0.0, 0.0) };
                let f2 = |p: usize| Some(i16_(d, p)? as f32 / 16384.0);
                let (a, b, c, dd) = if flags & 0x08 != 0 {
                    let s = f2(p)?;
                    p += 2;
                    (s, 0.0, 0.0, s)
                } else if flags & 0x40 != 0 {
                    let v = (f2(p)?, 0.0, 0.0, f2(p + 2)?);
                    p += 4;
                    v
                } else if flags & 0x80 != 0 {
                    let v = (f2(p)?, f2(p + 2)?, f2(p + 4)?, f2(p + 6)?);
                    p += 8;
                    v
                } else {
                    (1.0, 0.0, 0.0, 1.0)
                };
                parts.push((sub, [a, b, c, dd], (dx, dy)));
                if flags & 0x20 == 0 || parts.len() >= MAX_PARTS {
                    break;
                }
            }
            if let Some(v) = self.varied() {
                let mut at: Vec<(f32, f32)> = parts.iter().map(|p| p.2).collect();
                at.extend([(0.0, 0.0); 4]);
                if let Some(moved) = v.glyph_deltas(&self.data, glyph, &self.coords, &at, None) {
                    for (part, by) in parts.iter_mut().zip(&moved) {
                        part.2 = (part.2.0 + by.0, part.2.1 + by.1);
                    }
                }
            }
            for (sub, [a, b, c, dd], (dx, dy)) in parts {
                let (ox, oy) = tf(dx, dy);
                let mm = [m[0] * a + m[2] * b, m[1] * a + m[3] * b, m[0] * c + m[2] * dd, m[1] * c + m[3] * dd, ox, oy];
                // An empty component (a space) is fine; a broken one ends the glyph.
                if self.glyph_data(sub).is_some() {
                    self.outline_at(sub, mm, out, depth + 1)?;
                }
            }
            return Some(());
        }
        let n = contours as usize;
        let ends: Vec<usize> = (0..n).map(|i| u16_(d, 10 + 2 * i).map(|v| v as usize)).collect::<Option<_>>()?;
        let points = ends.last().map_or(0, |e| e + 1);
        let mut p = 10 + 2 * n;
        p += 2 + u16_(d, p)? as usize; // instructions
        let mut flags = Vec::with_capacity(points);
        while flags.len() < points {
            let f = *d.get(p)?;
            p += 1;
            flags.push(f);
            if f & 8 != 0 {
                let r = *d.get(p)?;
                p += 1;
                for _ in 0..r {
                    flags.push(f);
                }
            }
        }
        flags.truncate(points);
        let mut coords = |short: u8, same: u8| -> Option<Vec<f32>> {
            let mut v = 0i32;
            let mut out = Vec::with_capacity(points);
            for &f in &flags {
                if f & short != 0 {
                    let b = *d.get(p)? as i32;
                    p += 1;
                    v += if f & same != 0 { b } else { -b };
                } else if f & same == 0 {
                    v += i16_(d, p)? as i32;
                    p += 2;
                }
                out.push(v as f32);
            }
            Some(out)
        };
        let mut xs = coords(2, 16)?;
        let mut ys = coords(4, 32)?;
        if let Some(v) = self.varied() {
            let mut at: Vec<(f32, f32)> = xs.iter().copied().zip(ys.iter().copied()).collect();
            at.extend([(0.0, 0.0); 4]);
            if let Some(moved) = v.glyph_deltas(&self.data, glyph, &self.coords, &at, Some(&ends)) {
                for ((x, y), by) in xs.iter_mut().zip(ys.iter_mut()).zip(&moved) {
                    *x += by.0;
                    *y += by.1;
                }
            }
        }
        let mut start = 0;
        for &end in &ends {
            if end < start || end >= points {
                return None;
            }
            let pts: Vec<(f32, f32, bool)> = (start..=end)
                .map(|i| {
                    let (x, y) = tf(*xs.get(i)?, *ys.get(i)?);
                    Some((x, y, flags.get(i)? & 1 != 0))
                })
                .collect::<Option<_>>()?;
            contour(&pts, out);
            start = end + 1;
        }
        Some(())
    }

    /// The ligature replacing `glyphs[0..k]` (k >= 2), if the font's standard ligatures have one: (glyph, k).
    pub fn ligature(&self, glyphs: &[u16]) -> Option<(u16, usize)> {
        let d = &self.data[..];
        let first = *glyphs.first()?;
        for &st in self.liga.iter().flatten() {
            if u16_(d, st)? != 1 {
                continue;
            }
            let Some(ci) = coverage(d, st + u16_(d, st + 2)? as usize, first) else { continue };
            let set = st + u16_(d, st + 6 + 2 * ci)? as usize;
            for li in 0..u16_(d, set)? as usize {
                let lig = set + u16_(d, set + 2 + 2 * li)? as usize;
                let n = u16_(d, lig + 2)? as usize;
                let rest = glyphs.get(1..n).filter(|_| n >= 2);
                if rest.is_some_and(|r| r.iter().enumerate().all(|(k, &g)| u16_(d, lig + 4 + 2 * k) == Some(g))) {
                    return Some((u16_(d, lig)?, n));
                }
            }
        }
        None
    }

    /// Kerning between two glyphs (added to the first one's advance), font units.
    pub fn kerning(&self, a: u16, b: u16) -> i16 {
        // Each lookup applies once: its first subtable that covers the pair.
        let varied = self.varied();
        let k = self.kern.iter().filter_map(|l| l.iter().find_map(|&st| pair_x_advance(&self.data, st, a, b))).fold(
            0.0f32,
            |k, (v, device)| {
                // A variable font keeps how the pair's kerning changes in a table of its own.
                let moved = varied.zip(device).map_or(0.0, |(var, o)| var.value_delta(&self.data, o, &self.coords));
                k + v as f32 + moved
            },
        );
        k.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
    }
}

/// Parts of a composite glyph read (fonts use a handful).
const MAX_PARTS: usize = 64;

/// The box around an outline's points (its curves lie inside their control points).
struct Around {
    lo: (f32, f32),
    hi: (f32, f32),
}

impl Around {
    fn add(&mut self, x: f32, y: f32) {
        self.lo = (self.lo.0.min(x), self.lo.1.min(y));
        self.hi = (self.hi.0.max(x), self.hi.1.max(y));
    }
}

impl Outline for Around {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.add(cx, cy);
        self.add(x, y);
    }
    fn close(&mut self) {}
}

/// TrueType contour points (quadratic; between two off-curve points an on-curve midpoint is implied) to commands.
fn contour(pts: &[(f32, f32, bool)], out: &mut impl Outline) {
    let n = pts.len();
    if n == 0 {
        return;
    }
    // Start on an on-curve point (or the midpoint of the first two off-curve ones).
    let first_on = pts.iter().position(|p| p.2);
    let (sx, sy, from) = match first_on.and_then(|i| pts.get(i).map(|p| (p.0, p.1, i))) {
        Some(at) => at,
        None => {
            let (Some(a), Some(b)) = (pts.first(), pts.last()) else { return };
            ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5, n - 1)
        }
    };
    out.move_to(sx, sy);
    let mut ctrl: Option<(f32, f32)> = None;
    // Once round, starting after `from`.
    for &(x, y, on) in pts.iter().cycle().skip(from + 1).take(n) {
        match (on, ctrl) {
            (true, None) => out.line_to(x, y),
            (true, Some((cx, cy))) => {
                out.quad_to(cx, cy, x, y);
                ctrl = None;
            }
            (false, None) => ctrl = Some((x, y)),
            (false, Some((cx, cy))) => {
                out.quad_to(cx, cy, (cx + x) * 0.5, (cy + y) * 0.5);
                ctrl = Some((x, y));
            }
        }
    }
    // An all-off-curve contour ends on a control point: curve back to the implied start.
    if let Some((cx, cy)) = ctrl {
        out.quad_to(cx, cy, sx, sy);
    }
    out.close();
}

/// The Unicode cmap subtable: full repertoire (3,10 / 0,4+ format 12) first, then BMP (3,1 / 0,x format 4).
fn pick_cmap(d: &[u8], cmap: usize) -> Option<(usize, u16)> {
    let n = u16_(d, cmap + 2)? as usize;
    let mut best: Option<(u8, usize, u16)> = None;
    for i in 0..n {
        let r = cmap + 4 + 8 * i;
        let (plat, enc) = (u16_(d, r)?, u16_(d, r + 2)?);
        let o = cmap + u32_(d, r + 4)? as usize;
        let format = u16_(d, o)?;
        let rank = match (plat, enc, format) {
            (3, 10, 12) | (0, 4 | 6, 12) => 2,
            (3, 1, 4) | (0, 0..=3, 4) => 1,
            _ => continue,
        };
        if best.is_none_or(|b| rank > b.0) {
            best = Some((rank, o, format));
        }
    }
    best.map(|b| (b.1, b.2))
}

/// Per lookup of feature `tag` (lookup order): its subtables of type `want` (extensions of type `ext` resolved).
fn feature_subtables(d: &[u8], table: usize, tag: &[u8; 4], want: u16, ext: u16) -> Vec<Vec<usize>> {
    let go = || -> Option<Vec<Vec<usize>>> {
        let features = table + u16_(d, table + 6)? as usize;
        let lookups = table + u16_(d, table + 8)? as usize;
        let mut idx: Vec<u16> = vec![];
        for i in 0..u16_(d, features)? as usize {
            let r = features + 2 + 6 * i;
            if d.get(r..r + 4)? != tag {
                continue;
            }
            let f = features + u16_(d, r + 4)? as usize;
            for k in 0..u16_(d, f + 2)? as usize {
                idx.push(u16_(d, f + 4 + 2 * k)?);
            }
        }
        idx.sort_unstable();
        idx.dedup();
        let mut out = vec![];
        for li in idx {
            let l = lookups + u16_(d, lookups + 2 + 2 * li as usize)? as usize;
            let ty = u16_(d, l)?;
            let mut subs = vec![];
            for s in 0..u16_(d, l + 4)? as usize {
                let st = l + u16_(d, l + 6 + 2 * s)? as usize;
                if ty == want {
                    subs.push(st);
                } else if ty == ext && u16_(d, st)? == 1 && u16_(d, st + 2)? == want {
                    subs.push(st + u32_(d, st + 4)? as usize);
                }
            }
            if !subs.is_empty() {
                out.push(subs);
            }
        }
        Some(out)
    };
    go().unwrap_or_default()
}

/// The coverage index of `g` in the coverage table at `o`.
fn coverage(d: &[u8], o: usize, g: u16) -> Option<usize> {
    match u16_(d, o)? {
        1 => {
            let n = u16_(d, o + 2)? as usize;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let v = u16_(d, o + 4 + 2 * mid)?;
                match v.cmp(&g) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => return Some(mid),
                }
            }
            None
        }
        2 => {
            let n = u16_(d, o + 2)? as usize;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let r = o + 4 + 6 * mid;
                let (s, e) = (u16_(d, r)?, u16_(d, r + 2)?);
                if g < s {
                    hi = mid;
                } else if g > e {
                    lo = mid + 1;
                } else {
                    return Some(u16_(d, r + 4)? as usize + (g - s) as usize);
                }
            }
            None
        }
        _ => None,
    }
}

/// The class of `g` in the class definition at `o` (0 when not listed).
fn class(d: &[u8], o: usize, g: u16) -> Option<u16> {
    match u16_(d, o)? {
        1 => {
            let (start, n) = (u16_(d, o + 2)?, u16_(d, o + 4)?);
            if g >= start && g - start < n { u16_(d, o + 6 + 2 * (g - start) as usize) } else { Some(0) }
        }
        2 => {
            let n = u16_(d, o + 2)? as usize;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let r = o + 4 + 6 * mid;
                let (s, e) = (u16_(d, r)?, u16_(d, r + 2)?);
                if g < s {
                    hi = mid;
                } else if g > e {
                    lo = mid + 1;
                } else {
                    return u16_(d, r + 4);
                }
            }
            Some(0)
        }
        _ => None,
    }
}

/// Bytes of a GPOS value record of `format`, and where XAdvance sits in it.
fn value_size(format: u16) -> usize {
    2 * (format & 0xFF).count_ones() as usize
}
/// The XAdvance of the value record at `rec`, and where its device table is (how it varies), if it has one:
/// that offset counts from `base`, the table the record is in.
fn x_advance(d: &[u8], rec: usize, format: u16, base: usize) -> Option<(i16, Option<usize>)> {
    if format & 4 == 0 {
        return Some((0, None));
    }
    let value = i16_(d, rec + 2 * (format & 3).count_ones() as usize)?;
    let device = if format & 0x40 != 0 {
        let o = u16_(d, rec + 2 * (format & 0x3F).count_ones() as usize)? as usize;
        (o != 0).then_some(base + o)
    } else {
        None
    };
    Some((value, device))
}

/// The XAdvance of the first glyph from one PairPos subtable; None if the subtable does not apply to the pair.
fn pair_x_advance(d: &[u8], st: usize, a: u16, b: u16) -> Option<(i16, Option<usize>)> {
    let format = u16_(d, st)?;
    let ci = coverage(d, st + u16_(d, st + 2)? as usize, a)?;
    let (vf1, vf2) = (u16_(d, st + 4)?, u16_(d, st + 6)?);
    let rec = value_size(vf1) + value_size(vf2) + if format == 1 { 2 } else { 0 };
    match format {
        1 => {
            let set = st + u16_(d, st + 10 + 2 * ci)? as usize;
            let n = u16_(d, set)? as usize;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let r = set + 2 + rec * mid;
                let second = u16_(d, r)?;
                match second.cmp(&b) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => return x_advance(d, r + 2, vf1, set),
                }
            }
            None
        }
        2 => {
            let c1 = class(d, st + u16_(d, st + 8)? as usize, a)? as usize;
            let c2 = class(d, st + u16_(d, st + 10)? as usize, b)? as usize;
            let (n1, n2) = (u16_(d, st + 12)? as usize, u16_(d, st + 14)? as usize);
            if c1 >= n1 || c2 >= n2 {
                return None;
            }
            x_advance(d, st + 16 + rec * (c1 * n2 + c2), vf1, st)
        }
        _ => None,
    }
}
