//! Variable fonts (D127, OpenType Font Variations): the axes a font offers (`fvar`), how a value on an axis maps
//! to the design's own scale (`avar`), and what moves with it: every point of every glyph (`gvar`), advances
//! (`HVAR`) and kerning (the variation store in `GDEF`). Read in place from the file bytes like the rest of the
//! font. Malformed data never panics and never moves a point: a glyph whose variation data is bad keeps its
//! default shape.

use crate::font::{i16_, u16_, u32_};

/// Axes a [`Coords`] holds. A font with more keeps the rest at their defaults.
pub const MAX_AXES: usize = 4;

/// One axis of variation, in the font's own values (weight 100 to 900, optical size in points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Axis {
    pub tag: [u8; 4],
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

/// A place in the font's design space: each axis from -1 (its minimum) over 0 (the default) to 1 (its maximum),
/// in 1/16384 as the font's tables count. All zero is the font as its `glyf` table has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Coords(pub(crate) [i16; MAX_AXES]);

impl Coords {
    pub fn is_default(&self) -> bool {
        self.0 == [0; MAX_AXES]
    }

    fn at(&self, axis: usize) -> f32 {
        self.0.get(axis).copied().unwrap_or(0) as f32
    }
}

/// Where a variable font's tables are.
#[derive(Debug, Clone, Default)]
pub(crate) struct Var {
    pub axes: Vec<Axis>,
    avar: Option<usize>,
    gvar: Option<usize>,
    hvar: Option<usize>,
    /// The variation store kerning values point into (`GDEF` 1.3).
    gdef_store: Option<usize>,
}

/// More axes than this is no font of ours: not read as variable.
const AXES_READ: usize = 64;

fn fixed(d: &[u8], o: usize) -> Option<f32> {
    Some(u32_(d, o)? as i32 as f32 / 65536.0)
}

impl Var {
    /// The font's variation tables; None when it has no (usable) `fvar`.
    pub fn read(d: &[u8], table: impl Fn(&[u8; 4]) -> Option<usize>) -> Option<Var> {
        let f = table(b"fvar")?;
        let array = f.checked_add(u16_(d, f.checked_add(4)?)? as usize)?;
        let count = u16_(d, f + 8)? as usize;
        let size = u16_(d, f + 10)? as usize;
        if count == 0 || count > AXES_READ || size < 20 {
            return None;
        }
        let mut axes = Vec::with_capacity(count);
        for i in 0..count {
            let r = array.checked_add(i * size)?;
            let tag: [u8; 4] = d.get(r..r.checked_add(4)?)?.try_into().ok()?;
            let (min, default, max) = (fixed(d, r + 4)?, fixed(d, r + 8)?, fixed(d, r + 12)?);
            if !(min <= default && default <= max) {
                return None;
            }
            axes.push(Axis { tag, min, default, max });
        }
        let gdef_store = table(b"GDEF").and_then(|g| {
            let newer = u16_(d, g)? == 1 && u16_(d, g + 2)? >= 3;
            let o = u32_(d, g.checked_add(14)?).filter(|o| newer && *o != 0)?;
            g.checked_add(o as usize)
        });
        Some(Var { axes, avar: table(b"avar"), gvar: table(b"gvar"), hvar: table(b"HVAR"), gdef_store })
    }

    /// The place in the design space for axis values in the font's own scale (`(tag, value)`; an axis not named
    /// stays where `from` has it, a value outside the axis is brought to its end).
    pub fn coords(&self, d: &[u8], from: Coords, settings: &[([u8; 4], f32)]) -> Coords {
        let mut c = from;
        for (i, (a, slot)) in self.axes.iter().zip(c.0.iter_mut()).enumerate() {
            let Some(&(_, v)) = settings.iter().find(|s| s.0 == a.tag) else { continue };
            if !v.is_finite() {
                continue;
            }
            // `read` took only axes with min <= default <= max.
            let v = v.max(a.min).min(a.max);
            let n = if v < a.default {
                (v - a.default) / (a.default - a.min)
            } else if v > a.default {
                (v - a.default) / (a.max - a.default)
            } else {
                0.0
            };
            let n = self.avar_map(d, i, n).unwrap_or(n);
            *slot = (n.clamp(-1.0, 1.0) * 16384.0).round() as i16;
        }
        c
    }

    /// Where `coords` are on axis `axis`, in the font's own scale: what [`Var::coords`] was given for it (to the
    /// 1/16384 that coordinates keep). Found by halving, as the way there is piecewise and only goes up.
    pub fn value(&self, d: &[u8], axis: usize, coords: &Coords) -> f32 {
        let Some(a) = self.axes.get(axis) else { return 0.0 };
        let want = coords.at(axis);
        if want == 0.0 {
            return a.default;
        }
        let (mut lo, mut hi) = if want < 0.0 { (a.min, a.default) } else { (a.default, a.max) };
        for _ in 0..24 {
            let mid = (lo + hi) / 2.0;
            if (self.coords(d, Coords::default(), &[(a.tag, mid)]).0.get(axis).copied().unwrap_or(0) as f32) < want {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        hi
    }

    /// `avar`: the axis's own bend between -1, 0 and 1 (a weight axis is not even in its steps).
    fn avar_map(&self, d: &[u8], axis: usize, n: f32) -> Option<f32> {
        let a = self.avar?;
        if u16_(d, a)? != 1 || axis >= u16_(d, a.checked_add(6)?)? as usize {
            return None;
        }
        let mut p = a + 8;
        for _ in 0..axis {
            p = p.checked_add(2 + 4 * u16_(d, p)? as usize)?;
        }
        let pairs = u16_(d, p)? as usize;
        let pair =
            |k: usize| Some((i16_(d, p + 2 + 4 * k)? as f32 / 16384.0, i16_(d, p + 4 + 4 * k)? as f32 / 16384.0));
        let mut before = pair(0)?;
        if n <= before.0 {
            return Some(n);
        }
        for k in 1..pairs {
            let after = pair(k)?;
            if n <= after.0 {
                let span = after.0 - before.0;
                return Some(if span > 0.0 {
                    before.1 + (after.1 - before.1) * (n - before.0) / span
                } else {
                    after.1
                });
            }
            before = after;
        }
        Some(n)
    }

    /// How far every point of `glyph` moves at `coords`: one `(dx, dy)` per point of `orig` (the glyph's points in
    /// font units, its four phantom points last). `ends`: the last point of each contour, for a simple glyph
    /// (points a variation does not name move with their neighbours); None for a composite, whose "points" are
    /// its parts' offsets. None when the font has no such data or it is malformed.
    pub fn glyph_deltas(
        &self,
        d: &[u8],
        glyph: u16,
        coords: &Coords,
        orig: &[(f32, f32)],
        ends: Option<&[usize]>,
    ) -> Option<Vec<(f32, f32)>> {
        let g = self.gvar?;
        let axes = u16_(d, g.checked_add(4)?)? as usize;
        if axes != self.axes.len() {
            return None;
        }
        let shared_n = u16_(d, g + 6)? as usize;
        let shared = g.checked_add(u32_(d, g + 8)? as usize)?;
        if glyph >= u16_(d, g + 12)? {
            return None;
        }
        let long = u16_(d, g + 14)? & 1 != 0;
        let array = g.checked_add(u32_(d, g + 16)? as usize)?;
        let off = |i: usize| {
            if long {
                u32_(d, g + 20 + 4 * i).map(|v| v as usize)
            } else {
                u16_(d, g + 20 + 2 * i).map(|v| v as usize * 2)
            }
        };
        let (a, b) = (off(glyph as usize)?, off(glyph as usize + 1)?);
        let n = orig.len();
        let mut acc = vec![(0.0f32, 0.0f32); n];
        if b <= a {
            return Some(acc); // this glyph does not vary
        }
        // Everything of this glyph is read inside its own stretch of the table.
        let data = d.get(array.checked_add(a)?..array.checked_add(b)?)?;
        let head = u16_(data, 0)?;
        let mut at = u16_(data, 2)? as usize;
        let shared_points = if head & 0x8000 != 0 {
            let (pts, next) = packed_points(data, at)?;
            at = next;
            pts
        } else {
            Points::All
        };
        let mut p = 4;
        for _ in 0..head & 0x0FFF {
            let size = u16_(data, p)? as usize;
            let index = u16_(data, p + 2)?;
            p += 4;
            // The tuple's peak: its own, or one of the table's shared ones.
            let peak: (&[u8], usize) = if index & 0x8000 != 0 {
                let own = p;
                p += 2 * axes;
                (data, own)
            } else {
                let i = (index & 0x0FFF) as usize;
                if i >= shared_n {
                    return None;
                }
                (d, shared.checked_add(i * 2 * axes)?)
            };
            let between = if index & 0x4000 != 0 {
                let o = p;
                p += 4 * axes;
                Some((o, o + 2 * axes))
            } else {
                None
            };
            let tuple = data.get(at..at.checked_add(size)?)?;
            at += size;
            let s = tuple_scalar(coords, axes, peak, between.map(|b| (data, b.0, b.1)))?;
            if s == 0.0 {
                continue;
            }
            let (own_points, mut q) = if index & 0x2000 != 0 { packed_points(tuple, 0)? } else { (Points::All, 0) };
            let points = if index & 0x2000 != 0 { &own_points } else { &shared_points };
            match points {
                Points::All => {
                    let dx = packed_deltas(tuple, &mut q, n)?;
                    let dy = packed_deltas(tuple, &mut q, n)?;
                    for (acc, (x, y)) in acc.iter_mut().zip(dx.iter().zip(&dy)) {
                        *acc = (acc.0 + s * x, acc.1 + s * y);
                    }
                }
                Points::Some(list) => {
                    let dx = packed_deltas(tuple, &mut q, list.len())?;
                    let dy = packed_deltas(tuple, &mut q, list.len())?;
                    let mut own = vec![(0.0f32, 0.0f32); n];
                    let mut touched = vec![false; n];
                    for (&pt, (x, y)) in list.iter().zip(dx.iter().zip(&dy)) {
                        // A point number the glyph does not have names nothing.
                        if let (Some(o), Some(t)) = (own.get_mut(pt as usize), touched.get_mut(pt as usize)) {
                            *o = (*x, *y);
                            *t = true;
                        }
                    }
                    if let Some(ends) = ends {
                        infer(orig, &mut own, &touched, ends)?;
                    }
                    for (acc, o) in acc.iter_mut().zip(&own) {
                        *acc = (acc.0 + s * o.0, acc.1 + s * o.1);
                    }
                }
            }
        }
        Some(acc)
    }

    /// How much wider `glyph`'s advance is at `coords`, in font units. None when the font has no `HVAR`.
    pub fn advance_delta(&self, d: &[u8], glyph: u16, coords: &Coords) -> Option<f32> {
        let h = self.hvar?;
        let store = h.checked_add(u32_(d, h.checked_add(4)?)? as usize)?;
        let (outer, inner) = match u32_(d, h + 8)? {
            0 => (0, glyph as usize),
            map => delta_set_index(d, h.checked_add(map as usize)?, glyph as usize)?,
        };
        store_delta(d, store, outer, inner, coords)
    }

    /// The change at `coords` of a positioning value whose device table is at `o` (a kerning pair's advance).
    /// 0 when the table is no variation index or the font has no store for it.
    pub fn value_delta(&self, d: &[u8], o: usize, coords: &Coords) -> f32 {
        let go = || {
            if u16_(d, o.checked_add(4)?)? != 0x8000 {
                return None;
            }
            store_delta(d, self.gdef_store?, u16_(d, o)? as usize, u16_(d, o + 2)? as usize, coords)
        };
        go().unwrap_or(0.0)
    }
}

/// Which points a tuple's deltas are for.
enum Points {
    All,
    Some(Vec<u16>),
}

/// Packed point numbers at `at`: the points, and where the data after them starts.
fn packed_points(data: &[u8], mut at: usize) -> Option<(Points, usize)> {
    let first = *data.get(at)?;
    at += 1;
    if first == 0 {
        return Some((Points::All, at));
    }
    let count = if first & 0x80 != 0 {
        let low = *data.get(at)? as usize;
        at += 1;
        ((first & 0x7F) as usize) << 8 | low
    } else {
        first as usize
    };
    // At most 32767 by its two bytes; each takes at least one byte of what is left.
    if count > data.len().saturating_sub(at) {
        return None;
    }
    let mut points = Vec::with_capacity(count);
    let mut point = 0u16;
    while points.len() < count {
        let control = *data.get(at)?;
        at += 1;
        for _ in 0..(control & 0x7F) as usize + 1 {
            if points.len() == count {
                break;
            }
            let step = if control & 0x80 != 0 {
                at += 2;
                u16_(data, at - 2)?
            } else {
                at += 1;
                *data.get(at - 1)? as u16
            };
            point = point.wrapping_add(step);
            points.push(point);
        }
    }
    Some((Points::Some(points), at))
}

/// `count` packed deltas at `*at` (moved past them). `count` is a number of points the glyph was read with or
/// of point numbers just read: never larger than the font file allows.
fn packed_deltas(data: &[u8], at: &mut usize, count: usize) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let control = *data.get(*at)?;
        *at += 1;
        for _ in 0..(control & 0x3F) as usize + 1 {
            if out.len() == count {
                break;
            }
            out.push(if control & 0x80 != 0 {
                0.0
            } else if control & 0x40 != 0 {
                *at += 2;
                i16_(data, *at - 2)? as f32
            } else {
                *at += 1;
                *data.get(*at - 1)? as i8 as f32
            });
        }
    }
    Some(out)
}

/// How much of a tuple applies at `coords`: 1 at its peak, falling to 0 at the default (or, with `between`, at
/// the start and end given for each axis), 0 outside. `peak` and `between`: the bytes they are in and where.
fn tuple_scalar(
    coords: &Coords,
    axes: usize,
    peak: (&[u8], usize),
    between: Option<(&[u8], usize, usize)>,
) -> Option<f32> {
    let mut s = 1.0f32;
    for a in 0..axes {
        let p = i16_(peak.0, peak.1.checked_add(2 * a)?)? as f32;
        let range = match between {
            Some((d, start, end)) => Some((i16_(d, start + 2 * a)? as f32, i16_(d, end + 2 * a)? as f32)),
            None => None,
        };
        s *= axis_scalar(coords.at(a), p, range);
        if s == 0.0 {
            return Some(0.0);
        }
    }
    Some(s)
}

/// One axis's part of a region's weight: the value `v`, the region's peak `p` and, when given, its start and end.
fn axis_scalar(v: f32, p: f32, range: Option<(f32, f32)>) -> f32 {
    if p == 0.0 || v == p {
        return 1.0;
    }
    match range {
        None => {
            if v == 0.0 || (v < 0.0) != (p < 0.0) || v.abs() > p.abs() {
                0.0
            } else {
                v / p
            }
        }
        Some((start, end)) => {
            // A region that is out of order or spans the default says nothing about this axis (the spec).
            if start > p || p > end || (start < 0.0 && end > 0.0) {
                1.0
            } else if v <= start || v >= end {
                0.0
            } else if v < p {
                (v - start) / (p - start)
            } else {
                (end - v) / (end - p)
            }
        }
    }
}

/// Deltas for the points a tuple does not name (`touched` false), from the named ones before and after on the
/// same contour: inside their span in proportion, outside it the nearer one's (the spec's "inferred deltas").
fn infer(orig: &[(f32, f32)], delta: &mut [(f32, f32)], touched: &[bool], ends: &[usize]) -> Option<()> {
    let one = |c: f32, c1: f32, c2: f32, d1: f32, d2: f32| {
        if c1 == c2 {
            return if d1 == d2 { d1 } else { 0.0 };
        }
        let (c1, c2, d1, d2) = if c1 > c2 { (c2, c1, d2, d1) } else { (c1, c2, d1, d2) };
        if c <= c1 {
            d1
        } else if c >= c2 {
            d2
        } else {
            d1 + (d2 - d1) * (c - c1) / (c2 - c1)
        }
    };
    let mut start = 0;
    for &end in ends {
        if end < start || end >= touched.len() {
            return None;
        }
        let len = end - start + 1;
        let Some(first) = (start..=end).find(|&i| touched.get(i) == Some(&true)) else {
            start = end + 1;
            continue;
        };
        // Once round the contour from the first named point: each stretch of unnamed points lies between two
        // named ones (the same one, when it is the only one).
        let mut before = first;
        for k in 1..=len {
            let cur = start + (first - start + k) % len;
            if !*touched.get(cur)? {
                continue;
            }
            let (o1, o2, d1, d2) = (*orig.get(before)?, *orig.get(cur)?, *delta.get(before)?, *delta.get(cur)?);
            let mut j = start + (before - start + 1) % len;
            while j != cur {
                let o = *orig.get(j)?;
                *delta.get_mut(j)? = (one(o.0, o1.0, o2.0, d1.0, d2.0), one(o.1, o1.1, o2.1, d1.1, d2.1));
                j = start + (j - start + 1) % len;
            }
            before = cur;
        }
        start = end + 1;
    }
    Some(())
}

/// A delta-set index map's entry for `i` (the last entry stands for all beyond it): (outer, inner).
fn delta_set_index(d: &[u8], map: usize, i: usize) -> Option<(usize, usize)> {
    let entry_format = *d.get(map.checked_add(1)?)?;
    let (count, entries) = match *d.get(map)? {
        0 => (u16_(d, map + 2)? as usize, map + 4),
        1 => (u32_(d, map + 2)? as usize, map + 6),
        _ => return None,
    };
    let i = i.min(count.checked_sub(1)?);
    let size = ((entry_format >> 4) & 3) as usize + 1;
    let at = entries.checked_add(i.checked_mul(size)?)?;
    let e = d.get(at..at.checked_add(size)?)?.iter().fold(0u32, |e, b| e << 8 | *b as u32);
    let inner_bits = (entry_format & 0x0F) as u32 + 1;
    Some(((e >> inner_bits) as usize, (e & ((1u32 << inner_bits) - 1)) as usize))
}

/// The value at `coords` of row `inner` of sub-table `outer` in the item variation store at `store`.
fn store_delta(d: &[u8], store: usize, outer: usize, inner: usize, coords: &Coords) -> Option<f32> {
    if u16_(d, store)? != 1 {
        return None;
    }
    let regions = store.checked_add(u32_(d, store.checked_add(2)?)? as usize)?;
    if outer >= u16_(d, store + 6)? as usize {
        return None;
    }
    let sub = store.checked_add(u32_(d, store + 8 + 4 * outer)? as usize)?;
    if inner >= u16_(d, sub)? as usize {
        return None;
    }
    let word_count = u16_(d, sub.checked_add(2)?)?;
    let (long, words) = (word_count & 0x8000 != 0, (word_count & 0x7FFF) as usize);
    let columns = u16_(d, sub + 4)? as usize;
    if words > columns {
        return None;
    }
    let (wide, narrow) = if long { (4, 2) } else { (2, 1) };
    let row = words * wide + (columns - words) * narrow;
    let mut p = sub.checked_add(6 + 2 * columns)?.checked_add(inner.checked_mul(row)?)?;
    let region_axes = u16_(d, regions)? as usize;
    let region_count = u16_(d, regions.checked_add(2)?)? as usize;
    let mut sum = 0.0f32;
    for c in 0..columns {
        let region = u16_(d, sub + 6 + 2 * c)? as usize;
        if region >= region_count {
            return None;
        }
        let size = if c < words { wide } else { narrow };
        let delta = match size {
            4 => u32_(d, p)? as i32 as f32,
            2 => i16_(d, p)? as f32,
            _ => *d.get(p)? as i8 as f32,
        };
        p = p.checked_add(size)?;
        if delta == 0.0 {
            continue;
        }
        let at = regions.checked_add(4)?.checked_add(region.checked_mul(region_axes)?.checked_mul(6)?)?;
        let mut s = 1.0f32;
        for a in 0..region_axes {
            let r = at.checked_add(6 * a)?;
            let (start, peak, end) = (i16_(d, r)? as f32, i16_(d, r + 2)? as f32, i16_(d, r + 4)? as f32);
            s *= axis_scalar(coords.at(a), peak, Some((start, end)));
            if s == 0.0 {
                break;
            }
        }
        sum += s * delta;
    }
    Some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_region_weighs_most_at_its_peak_and_nothing_outside() {
        // From the default to the axis's end (how most of a font's variation is stored).
        assert_eq!(axis_scalar(8192.0, 16384.0, None), 0.5);
        assert_eq!(axis_scalar(16384.0, 16384.0, None), 1.0);
        assert_eq!(axis_scalar(0.0, 16384.0, None), 0.0);
        assert_eq!(axis_scalar(-8192.0, 16384.0, None), 0.0, "the other side of the default");
        assert_eq!(axis_scalar(100.0, 0.0, None), 1.0, "an axis the region does not use");
        // A region between two masters.
        let mid = Some((0.0, 16384.0));
        assert_eq!(axis_scalar(4096.0, 8192.0, mid), 0.5);
        assert_eq!(axis_scalar(12288.0, 8192.0, mid), 0.5);
        assert_eq!(axis_scalar(16384.0, 8192.0, mid), 0.0);
        assert_eq!(axis_scalar(5.0, 8192.0, Some((-100.0, 16384.0))), 1.0, "spans the default: not used");
    }

    #[test]
    fn points_not_named_move_with_their_neighbours() {
        // A square contour 0..3 and a lone point 4 on its own contour; points 0 and 2 named.
        let orig = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (50.0, 200.0), (7.0, 7.0)];
        let mut delta = [(10.0, 0.0), (0.0, 0.0), (30.0, 40.0), (0.0, 0.0), (0.0, 0.0)];
        let touched = [true, false, true, false, false];
        infer(&orig, &mut delta, &touched, &[3, 4]).unwrap();
        // Point 1: x at the far end of the span (the far one's dx), y at the near end.
        assert_eq!(delta[1], (30.0, 0.0));
        // Point 3: x halfway between the two, y beyond the span (the nearer one's).
        assert_eq!(delta[3], (20.0, 40.0));
        assert_eq!(delta[4], (0.0, 0.0), "a contour with no named point stays");
        // One named point moves its whole contour.
        let mut delta = [(5.0, -5.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)];
        infer(&orig[..4], &mut delta, &[true, false, false, false], &[3]).unwrap();
        assert!(delta.iter().all(|d| *d == (5.0, -5.0)));
        // Contour ends that do not fit the points: refused, not followed.
        assert!(infer(&orig, &mut [(0.0, 0.0); 5], &touched, &[9]).is_none());
        assert!(infer(&orig, &mut [(0.0, 0.0); 5], &touched, &[3, 2]).is_none());
    }

    #[test]
    fn packed_numbers_read_as_the_spec_packs_them() {
        // Points: count 4; a run of 2 bytes (1, +2), a run of 2 words (+256, +1).
        let (p, next) = packed_points(&[4, 0x01, 1, 2, 0x81, 1, 0, 0, 1, 0xAA], 0).unwrap();
        assert!(matches!(p, Points::Some(v) if v == [1, 3, 259, 260]));
        assert_eq!(next, 9);
        assert!(matches!(packed_points(&[0, 9], 0), Some((Points::All, 1))));
        assert!(packed_points(&[0xFF, 0xFF, 1], 0).is_none(), "more points than bytes");
        assert!(packed_points(&[3, 0x02, 1], 0).is_none(), "cut short");
        // Deltas: 2 zeros, 2 bytes (-1, 5), 1 word (-300).
        let mut at = 0;
        let d = packed_deltas(&[0x81, 0x01, 0xFF, 5, 0x40, 0xFE, 0xD4], &mut at, 5).unwrap();
        assert_eq!((d, at), (vec![0.0, 0.0, -1.0, 5.0, -300.0], 7));
        assert!(packed_deltas(&[0x01, 1], &mut 0, 2).is_none(), "cut short");
    }
}
