//! Exact-area-coverage rasterizing (D31). Every edge of the outline adds, to the cells it crosses, the signed area
//! between it and the cell's right side; a running sum along each row then gives each pixel the share of its
//! square the shape covers (non-zero winding, clamped). Curves are flattened finely enough (< 1/20 px off) that
//! the error is below what 8-bit coverage can show.

use crate::font::{Font, Outline};

/// One channel of coverage, rows top first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bitmap {
    pub width: usize,
    pub height: usize,
    /// Where the bitmap's top-left corner sits from the glyph origin (pen position on the baseline), pixels, y down.
    pub left: i32,
    pub top: i32,
    pub data: Vec<u8>,
}

/// The coverage accumulator of a `w` x `h` bitmap.
pub struct Raster {
    w: usize,
    h: usize,
    acc: Vec<f32>,
}

impl Raster {
    pub fn new(w: usize, h: usize) -> Raster {
        // Two spare cells: an edge on the right border of the last row writes up to two past its end (cells past a
        // row's end are the next row's start, where a closed shape's row sum is back at 0). Rounded up to whole
        // groups of 4 for the NEON running sum, which reads and writes whole groups.
        Raster { w, h, acc: vec![0.0; (w * h + 2).next_multiple_of(4)] }
    }

    /// Adds an edge, pixel coordinates (y down). Parts outside the bitmap are clamped onto its sides.
    pub fn line(&mut self, p0: (f32, f32), p1: (f32, f32)) {
        let (w, h) = (self.w as f32, self.h as f32);
        let clamp = |p: (f32, f32)| (p.0.clamp(0.0, w), p.1.clamp(0.0, h));
        let (p0, p1) = (clamp(p0), clamp(p1));
        if p0.1 == p1.1 {
            return;
        }
        let (dir, a, b) = if p0.1 < p1.1 { (1.0, p0, p1) } else { (-1.0, p1, p0) };
        let dxdy = (b.0 - a.0) / (b.1 - a.1);
        let mut x = a.0;
        let y_end = (b.1.ceil() as usize).min(self.h);
        for y in a.1 as usize..y_end {
            // This row and the two spare cells past it (the next row's start, or the spares at the end).
            let Some(cells) = self.acc.get_mut(y * self.w..) else { return };
            let dy = (y as f32 + 1.0).min(b.1) - (y as f32).max(a.1);
            let xnext = x + dxdy * dy;
            let d = dy * dir;
            let (x0, x1) = if x < xnext { (x, xnext) } else { (xnext, x) };
            let x0f = x0.floor();
            let x0i = x0f as usize;
            let x1c = x1.ceil();
            let x1i = x1c as usize;
            // Columns are clamped onto the bitmap, so every cell below is inside `cells`; `add` checks anyway.
            if x1i <= x0i + 1 {
                // Within one column: the area right of the edge's mean x in this cell, the rest to the next.
                let xm = 0.5 * (x + xnext) - x0f;
                add(cells, x0i, d - d * xm);
                add(cells, x0i + 1, d * xm);
            } else {
                // Across columns: a triangle in the first, trapezoids in between, the remainder in the last.
                let s = 1.0 / (x1 - x0);
                let fx0 = x0 - x0f;
                let a0 = 0.5 * s * (1.0 - fx0) * (1.0 - fx0);
                let fx1 = x1 - x1c + 1.0;
                let am = 0.5 * s * fx1 * fx1;
                add(cells, x0i, d * a0);
                if x1i == x0i + 2 {
                    add(cells, x0i + 1, d * (1.0 - a0 - am));
                } else {
                    let a1 = s * (1.5 - fx0);
                    add(cells, x0i + 1, d * (a1 - a0));
                    for c in cells.get_mut(x0i + 2..x1i - 1).into_iter().flatten() {
                        *c += d * s;
                    }
                    let a2 = a1 + (x1i - x0i - 3) as f32 * s;
                    add(cells, x1i - 1, d * (1.0 - a2 - am));
                }
                add(cells, x1i, d * am);
            }
            x = xnext;
        }
    }

    /// Adds a quadratic curve, flattened into lines.
    pub fn quad(&mut self, p0: (f32, f32), c: (f32, f32), p1: (f32, f32)) {
        // A quadratic flattened into n chords is off by at most |p0 - 2c + p1| / (8 n^2): keep that under 1/20 px.
        let dev = ((p0.0 - 2.0 * c.0 + p1.0).powi(2) + (p0.1 - 2.0 * c.1 + p1.1).powi(2)).sqrt();
        let n = ((dev * 2.5).sqrt().ceil() as usize).clamp(1, 64);
        let mut prev = p0;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let p = (u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p1.0, u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p1.1);
            self.line(prev, p);
            prev = p;
        }
    }

    /// The coverage, 0..=255 per pixel.
    pub fn finish(self) -> Vec<u8> {
        let n = self.w * self.h;
        let mut out = vec![0u8; self.acc.len()];
        coverage(&self.acc, &mut out);
        out.truncate(n);
        out
    }
}

/// The running sum of `acc` as 8-bit coverage into `out` (as long as `acc`): NEON on arm64 (D129), else
/// [`coverage_ref`].
fn coverage(acc: &[f32], out: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        let n = acc.len().min(out.len()) & !3;
        if n > 0 {
            // SAFETY: `n` is a whole number of groups of 4 and both slices hold at least `n` elements; the
            // assembly reads `n` floats from `acc` and writes `n` bytes to `out`, nothing else (D129, NEON is part
            // of every arm64 processor).
            unsafe { coverage_neon(acc.as_ptr(), out.as_mut_ptr(), n) };
        }
        if let (Some(a), Some(o)) = (acc.get(n..), out.get_mut(n..)) {
            // The tail after the last whole group (none from `Raster`, whose length is a multiple of 4), its
            // running sum restarted: only reached by other callers.
            coverage_ref(a, o);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    coverage_ref(acc, out);
}

/// The running sum both ways, for the speed audit (dev): `fast` picks [`coverage`], else [`coverage_ref`].
#[doc(hidden)]
pub fn coverage_for_bench(acc: &[f32], out: &mut [u8], fast: bool) {
    if fast { coverage(acc, out) } else { coverage_ref(acc, out) }
}

/// The reference for [`coverage`]: one cell at a time.
fn coverage_ref(acc: &[f32], out: &mut [u8]) {
    let mut sum = 0.0f32;
    for (a, o) in acc.iter().zip(out) {
        sum += a;
        *o = (sum.abs().min(1.0) * 255.0 + 0.5) as u8;
    }
}

/// Four cells a step: the running sum inside the group in two shifted adds, the sum before it added from a
/// register holding it in every lane, then |sum| clamped to 1, scaled to 0..255, rounded and narrowed to bytes.
///
/// # Safety
/// `n` is a positive multiple of 4; `acc` is readable for `n` floats and `out` writable for `n` bytes.
#[cfg(target_arch = "aarch64")]
unsafe fn coverage_neon(acc: *const f32, out: *mut u8, n: usize) {
    // SAFETY: the caller's contract; the loop touches exactly `n` floats of `acc` and `n` bytes of `out`.
    unsafe {
        core::arch::asm!(
            "movi v3.4s, #0",            // zero, shifted in
            "movi v4.4s, #0",            // the running sum, in every lane
            "fmov v5.4s, #1.0",
            "mov {t:w}, #0x437f0000",    // 255.0
            "dup v6.4s, {t:w}",
            "fmov v7.4s, #0.5",
            "2:",
            "ld1 {{v0.4s}}, [{acc}], #16",
            "ext v1.16b, v3.16b, v0.16b, #12", // [0, a0, a1, a2]
            "fadd v0.4s, v0.4s, v1.4s",
            "ext v1.16b, v3.16b, v0.16b, #8",  // [0, 0, b0, b1]
            "fadd v0.4s, v0.4s, v1.4s",        // the sums inside the group
            "fadd v0.4s, v0.4s, v4.4s",        // and the sum before it
            "dup v4.4s, v0.s[3]",
            "fabs v1.4s, v0.4s",
            "fminnm v1.4s, v1.4s, v5.4s",    // as Rust's `min`: a NaN gives the other side
            "fmul v1.4s, v1.4s, v6.4s",
            "fadd v1.4s, v1.4s, v7.4s",
            "fcvtzu v1.4s, v1.4s",
            "xtn v1.4h, v1.4s",
            "xtn v1.8b, v1.8h",
            "st1 {{v1.s}}[0], [{out}], #4",
            "subs {n}, {n}, #4",
            "b.ne 2b",
            acc = inout(reg) acc => _,
            out = inout(reg) out => _,
            n = inout(reg) n => _,
            t = out(reg) _,
            out("v0") _, out("v1") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            options(nostack),
        );
    }
}

/// Adds `v` to cell `i` (a cell past the accumulator is left out: it cannot be one of the bitmap's).
#[inline(always)]
fn add(cells: &mut [f32], i: usize, v: f32) {
    if let Some(c) = cells.get_mut(i) {
        *c += v;
    }
}

/// Font units to bitmap pixels: scale, flip y, shift.
struct Place<'a> {
    r: &'a mut Raster,
    scale: f32,
    dx: f32,
    dy: f32,
    start: (f32, f32),
    at: (f32, f32),
}

impl Place<'_> {
    fn p(&self, x: f32, y: f32) -> (f32, f32) {
        (x * self.scale + self.dx, self.dy - y * self.scale)
    }
}

impl Outline for Place<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.start = self.p(x, y);
        self.at = self.start;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.r.line(self.at, p);
        self.at = p;
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (c, p) = (self.p(cx, cy), self.p(x, y));
        self.r.quad(self.at, c, p);
        self.at = p;
    }
    fn close(&mut self) {
        if self.at != self.start {
            self.r.line(self.at, self.start);
        }
        self.at = self.start;
    }
}

/// Rasterizes `glyph` at `size` pixels per em, its origin `x_frac` (0..1) of a pixel right of a pixel edge
/// (sub-pixel placement). An empty glyph gives an empty bitmap.
pub fn rasterize(font: &Font, glyph: u16, size: f32, x_frac: f32) -> Bitmap {
    let Some([x0, y0, x1, y1]) = font.bounds(glyph) else { return Bitmap::default() };
    let scale = size / font.metrics.units_per_em as f32;
    // One spare pixel each side: antialiasing and composite parts may poke past the stated box.
    let left = ((x0 as f32 * scale + x_frac).floor() as i32).saturating_sub(1);
    let right = ((x1 as f32 * scale + x_frac).ceil() as i32).saturating_add(1);
    let top = ((-(y1 as f32) * scale).floor() as i32).saturating_sub(1);
    let bottom = ((-(y0 as f32) * scale).ceil() as i32).saturating_add(1);
    // The size is the caller's (an app's text may ask for any): the casts above stop at the ends of i32, so the
    // differences are taken without overflow, and a bitmap past the limit is not made.
    let (w, h) = (right.saturating_sub(left).max(0) as usize, bottom.saturating_sub(top).max(0) as usize);
    if w == 0 || h == 0 || w.saturating_mul(h) > 4096 * 4096 {
        return Bitmap::default();
    }
    let mut r = Raster::new(w, h);
    let mut place =
        Place { r: &mut r, scale, dx: x_frac - left as f32, dy: -top as f32, start: (0.0, 0.0), at: (0.0, 0.0) };
    font.outline(glyph, &mut place);
    Bitmap { width: w, height: h, left, top, data: r.finish() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D129: the NEON running sum gives the reference's coverage on random cells, broken cells (NaN, infinities,
    /// huge values) and every length. The sum inside a group of 4 is added in another order, so a level may differ
    /// by one where a sum lands on a rounding edge; nothing more.
    #[test]
    fn coverage_matches_the_reference_on_random_and_broken_cells() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for len in [4usize, 8, 12, 64, 1000, 4096] {
            for round in 0..20 {
                let acc: Vec<f32> = (0..len)
                    .map(|_| match (round, rnd() % 50) {
                        (0, 0) => f32::NAN,
                        (0, 1) => f32::INFINITY,
                        (0, 2) => -1e30,
                        _ => (rnd() % 2001) as f32 / 1000.0 - 1.0,
                    })
                    .collect();
                let (mut fast, mut slow) = (vec![0u8; len], vec![0u8; len]);
                coverage(&acc, &mut fast);
                coverage_ref(&acc, &mut slow);
                for (i, (f, s)) in fast.iter().zip(&slow).enumerate() {
                    assert!(f.abs_diff(*s) <= 1, "len {len} round {round} cell {i}: {f} vs {s}");
                }
            }
        }
        // Lengths that are not whole groups take the reference for the tail.
        let acc = [0.25f32; 7];
        let (mut fast, mut slow) = ([0u8; 7], [0u8; 7]);
        coverage(&acc, &mut fast);
        coverage_ref(&acc, &mut slow);
        assert_eq!(fast[..4], slow[..4]);
    }

    fn rect(r: &mut Raster, x0: f32, y0: f32, x1: f32, y1: f32) {
        r.line((x0, y0), (x1, y0));
        r.line((x1, y0), (x1, y1));
        r.line((x1, y1), (x0, y1));
        r.line((x0, y1), (x0, y0));
    }

    #[test]
    fn a_pixel_aligned_square_is_solid() {
        let mut r = Raster::new(4, 4);
        rect(&mut r, 1.0, 1.0, 3.0, 3.0);
        let px = r.finish();
        #[rustfmt::skip]
        assert_eq!(px, [0, 0, 0, 0,  0, 255, 255, 0,  0, 255, 255, 0,  0, 0, 0, 0]);
    }

    #[test]
    fn coverage_is_the_covered_area() {
        // A square from 0.5 to 2.5: edge pixels half covered, corners a quarter.
        let mut r = Raster::new(3, 3);
        rect(&mut r, 0.5, 0.5, 2.5, 2.5);
        let px = r.finish();
        assert_eq!(px[0], 64, "corner: 1/4");
        assert_eq!(px[1], 128, "edge: 1/2");
        assert_eq!(px[4], 255, "inside");
        // A triangle (0,0) (2,0) (0,2): the diagonal pixels are half covered.
        let mut r = Raster::new(2, 2);
        r.line((0.0, 0.0), (2.0, 0.0));
        r.line((2.0, 0.0), (0.0, 2.0));
        r.line((0.0, 2.0), (0.0, 0.0));
        let px = r.finish();
        assert_eq!(px, [255, 128, 128, 0]);
        // Winding either way gives the same coverage.
        let mut r = Raster::new(3, 3);
        r.line((0.5, 0.5), (0.5, 2.5));
        r.line((0.5, 2.5), (2.5, 2.5));
        r.line((2.5, 2.5), (2.5, 0.5));
        r.line((2.5, 0.5), (0.5, 0.5));
        assert_eq!(r.finish()[0], 64);
    }

    #[test]
    fn a_circle_has_its_area() {
        let mut r = Raster::new(40, 40);
        let (cx, cy, rad) = (20.0f32, 20.0f32, 15.0f32);
        let n = 720;
        for i in 0..n {
            let a0 = i as f32 / n as f32 * std::f32::consts::TAU;
            let a1 = (i + 1) as f32 / n as f32 * std::f32::consts::TAU;
            r.line((cx + rad * a0.cos(), cy + rad * a0.sin()), (cx + rad * a1.cos(), cy + rad * a1.sin()));
        }
        let area: f32 = r.finish().iter().map(|&v| v as f32 / 255.0).sum();
        let want = std::f32::consts::PI * rad * rad;
        assert!((area - want).abs() < want * 0.002, "{area} vs {want}");
    }

    #[test]
    fn edges_outside_are_clamped_not_crashing() {
        let mut r = Raster::new(4, 4);
        rect(&mut r, -3.0, -3.0, 9.0, 9.0);
        assert!(r.finish().iter().all(|&v| v == 255));
    }
}
