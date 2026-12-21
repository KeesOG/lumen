//! Text, ours from the font file up (D14, D31): a TrueType font reader ([`Font`]), a rasterizer that gives every
//! pixel the exact area a glyph covers ([`raster`]), and layout of simple scripts (character map, standard
//! ligatures, kerning, line breaks: [`layout()`]). Kept free of any GPU code: the renderer caches what this makes.

// Init (PIN screen) and the shell draw text with this: a panic in init is a kernel panic. Tests exempt (O3).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

mod font;
pub mod layout;
pub mod raster;
mod var;

pub use font::{Font, Metrics, Outline};
pub use layout::{Glyph, Layout, Line, layout};
pub use raster::{Bitmap, rasterize};
pub use var::{Axis, Coords};

#[cfg(test)]
mod tests {
    use super::*;

    fn inter() -> Font {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/fonts/inter/Inter-Regular.ttf");
        Font::new(std::fs::read(p).unwrap()).unwrap()
    }

    /// Sizes no screen has (an app's text may ask for any): nothing drawn, no overflow, no memory taken.
    #[test]
    fn an_absurd_size_gives_no_bitmap() {
        let f = inter();
        for size in [1e9, 1e30, f32::MAX, f32::INFINITY, f32::NAN, -1e30, f32::NEG_INFINITY] {
            for frac in [0.0, f32::NAN, f32::INFINITY] {
                // Nothing, or (not a number) the two spare pixels alone.
                let b = rasterize(&f, f.glyph('o'), size, frac);
                assert!(b.data.len() <= 4 && b.data.iter().all(|p| *p == 0), "{size} {frac}: {}", b.data.len());
            }
        }
        // And the layout of text at such sizes does not fail either.
        for size in [0.0, 1e30, f32::NAN] {
            let _ = layout(&f, "an app's text\nof any size", size, 100.0);
        }
    }

    #[test]
    fn inter_reads() {
        let f = inter();
        assert_eq!(f.metrics.units_per_em, 2048);
        assert!(f.metrics.ascender > 0 && f.metrics.descender < 0);
        let a = f.glyph('A');
        assert_ne!(a, 0);
        assert_eq!(f.glyph('\u{10FFFF}'), 0, "no glyph: .notdef");
        assert!(f.advance(a) > 1000 && f.advance(a) < 1600, "{}", f.advance(a));
        assert!(f.bounds(f.glyph(' ')).is_none(), "a space has no outline");
        // Characters beyond the BMP or in Latin Extended resolve too (cmap 4/12).
        assert_ne!(f.glyph('é'), 0);
        assert_ne!(f.glyph('Ж'), 0);
    }

    /// A text laid out again in the width it measured to keeps its lines, at any size (the toolkit measures a
    /// label, then the renderer lays it out in that box): fractional sizes once wrapped a lone word.
    #[test]
    fn measured_width_holds_the_text() {
        let f = inter();
        for text in ["Later", "Continue", "Low battery", "AV To Wa.", "A hint in a sunken field"] {
            for tenth in 80..400 {
                let size = tenth as f32 / 10.0 * 1.5;
                let free = layout(&f, text, size, f32::INFINITY);
                let boxed = layout(&f, text, size, free.width);
                assert_eq!((boxed.lines.len(), boxed.width), (1, free.width), "{text:?} at {size}");
            }
        }
    }

    #[test]
    fn kerning_pulls_av_together() {
        let f = inter();
        let (a, v) = (f.glyph('A'), f.glyph('V'));
        assert!(f.kerning(a, v) < 0, "AV kerns: {}", f.kerning(a, v));
        assert!(f.kerning(f.glyph('V'), f.glyph('A')) < 0);
        assert_eq!(f.kerning(f.glyph('l'), f.glyph('l')), 0);
    }

    struct Count {
        contours: usize,
        quads: usize,
        lines: usize,
    }
    impl Outline for Count {
        fn move_to(&mut self, _: f32, _: f32) {
            self.contours += 1;
        }
        fn line_to(&mut self, _: f32, _: f32) {
            self.lines += 1;
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
            self.quads += 1;
        }
        fn close(&mut self) {}
    }

    #[test]
    fn outlines_have_their_contours() {
        let f = inter();
        let count = |c: char| {
            let mut k = Count { contours: 0, quads: 0, lines: 0 };
            assert!(f.outline(f.glyph(c), &mut k), "{c}");
            k
        };
        assert_eq!(count('o').contours, 2);
        assert_eq!(count('B').contours, 3);
        assert_eq!(count('i').contours, 2);
        let l = count('l');
        assert_eq!((l.contours, l.quads), (1, 0), "a straight stem");
        assert!(count('O').quads > 4);
        // A composite glyph (é = e + acute) gives both parts.
        assert!(count('é').contours >= 2);
    }

    #[test]
    fn glyphs_rasterize_with_ink_where_expected() {
        let f = inter();
        let b = rasterize(&f, f.glyph('l'), 32.0, 0.0);
        assert!(b.width >= 3 && b.height > 20, "{}x{}", b.width, b.height);
        // The stem: a column with full coverage over most of the height; the baseline is just below the bitmap.
        assert!(b.top < -20 && b.top + b.height as i32 >= 0 && b.top + (b.height as i32) <= 2);
        let solid = (0..b.width).filter(|&x| (0..b.height).filter(|&y| b.data[y * b.width + x] == 255).count() > 15);
        assert!(solid.count() >= 1);
        // The ink of 'o' at 64 px is a ring: the centre is empty.
        let o = rasterize(&f, f.glyph('o'), 64.0, 0.0);
        assert_eq!(o.data[(o.height / 2) * o.width + o.width / 2], 0);
        // Sub-pixel placement shifts the coverage, not the ink total.
        let ink = |b: &Bitmap| b.data.iter().map(|&v| v as u32).sum::<u32>();
        let o2 = rasterize(&f, f.glyph('o'), 64.0, 0.5);
        assert!(ink(&o).abs_diff(ink(&o2)) < ink(&o) / 100);
        assert_eq!(rasterize(&f, f.glyph(' '), 32.0, 0.0), Bitmap::default());
    }

    #[test]
    fn lines_wrap_at_spaces() {
        let f = inter();
        let one = layout(&f, "Hello world", 20.0, f32::INFINITY);
        assert_eq!(one.lines.len(), 1);
        let w = one.width;
        assert!(w > 80.0 && w < 140.0, "{w}");
        let two = layout(&f, "Hello world", 20.0, w * 0.7);
        assert_eq!(two.lines.len(), 2);
        assert_eq!(two.lines[1].glyphs[0].cluster, 6, "the second line starts with 'world'");
        assert!(two.lines[0].width < w * 0.7);
        assert_eq!(two.lines[1].baseline - two.lines[0].baseline, two.line_height);
        let nl = layout(&f, "a\nb", 20.0, f32::INFINITY);
        assert_eq!(nl.lines.len(), 2);
        assert_eq!(nl.lines[1].glyphs[0].cluster, 2);
        // A word longer than the line breaks inside it.
        let long = layout(&f, "Wwwwwwwwwwwwwwww", 20.0, 60.0);
        assert!(long.lines.len() > 2 && long.lines.iter().all(|l| l.width <= 60.0 + 1.0));
        // Kerning shows in layout: "AV" is narrower than "A" + "V".
        let av = layout(&f, "AV", 40.0, f32::INFINITY).width;
        let a = layout(&f, "A", 40.0, f32::INFINITY).width;
        let v = layout(&f, "V", 40.0, f32::INFINITY).width;
        assert!(av < a + v - 0.5, "{av} vs {a} + {v}");
    }

    fn file(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/../../data/fonts/inter/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn variable() -> Font {
        Font::new(file("InterVariable.ttf")).unwrap()
    }

    /// The box around a glyph's points, as [`Font::bounds`] of a varied font gives it.
    fn around(f: &Font, c: char) -> [i16; 4] {
        f.bounds(f.glyph(c)).unwrap()
    }

    #[test]
    fn the_variable_font_has_its_axes_and_is_the_regular_at_rest() {
        let v = variable();
        let axes: Vec<_> = v.axes().iter().map(|a| (&a.tag, a.min, a.default, a.max)).collect();
        assert_eq!(axes, [(b"opsz", 14.0, 14.0, 32.0), (b"wght", 100.0, 400.0, 900.0)]);
        assert!(inter().axes().is_empty(), "a fixed font has none");
        assert!(v.coords().is_default() && v.with(&[(*b"wght", 400.0)]).coords().is_default());
        // At its default it is the fixed Regular, glyph for glyph.
        let r = inter();
        for c in "aegBQ@%é&0Ж".chars() {
            assert_eq!(v.advance(v.glyph(c)), r.advance(r.glyph(c)), "{c}");
            assert_eq!(v.bounds(v.glyph(c)), r.bounds(r.glyph(c)), "{c}");
        }
    }

    /// Advances and boxes at four places in the design space, from fontTools' instancer (the reference
    /// implementation) on this file: light at a middle size, the far corner, and both ends of the weight axis.
    #[test]
    fn glyphs_move_with_the_axes_as_the_reference_says() {
        type Row = (char, u16, [i16; 4]);
        let places: [(f32, f32, [Row; 5]); 4] = [
            (
                250.0,
                20.0,
                [
                    ('a', 1086, [92, -22, 924, 1113]),
                    ('g', 1195, [101, -438, 1033, 1113]),
                    ('@', 1983, [119, -395, 1864, 1440]),
                    ('é', 1146, [101, -23, 1051, 1535]),
                    ('%', 1807, [189, -22, 1618, 1510]),
                ],
            ),
            (
                900.0,
                32.0,
                [
                    ('a', 1194, [50, -19, 1108, 1080]),
                    ('g', 1280, [46, -432, 1194, 1080]),
                    ('@', 2120, [40, -457, 2080, 1513]),
                    ('é', 1194, [46, -24, 1152, 1507]),
                    ('%', 2084, [124, -24, 1960, 1514]),
                ],
            ),
            (
                600.0,
                14.0,
                [
                    ('a', 1176, [76, -23, 1038, 1132]),
                    ('g', 1281, [89, -442, 1143, 1132]),
                    ('@', 2046, [103, -417, 1943, 1465]),
                    ('é', 1211, [89, -23, 1126, 1567]),
                    ('%', 2057, [200, -27, 1856, 1514]),
                ],
            ),
            (
                100.0,
                14.0,
                [
                    ('a', 1076, [110, -24, 878, 1134]),
                    ('g', 1190, [130, -442, 992, 1134]),
                    ('@', 2010, [148, -396, 1862, 1432]),
                    ('é', 1172, [130, -24, 1050, 1557]),
                    ('%', 1734, [200, -16, 1534, 1506]),
                ],
            ),
        ];
        let v = variable();
        for (wght, opsz, rows) in places {
            let f = v.with(&[(*b"wght", wght), (*b"opsz", opsz)]);
            for (c, advance, bounds) in rows {
                let got = f.advance(f.glyph(c));
                assert!(got.abs_diff(advance) <= 1, "{c} at {wght}/{opsz}: advance {got}, not {advance}");
                // The reference rounds each point; this keeps fractions and rounds the box outward.
                let b = around(&f, c);
                for (g, w) in b.iter().zip(&bounds) {
                    assert!(g.abs_diff(*w) <= 2, "{c} at {wght}/{opsz}: box {b:?}, not {bounds:?}");
                }
            }
        }
        // Past an axis's end is its end; an axis the font does not have, or no number, changes nothing.
        let heavy = v.with(&[(*b"wght", 5000.0)]);
        assert_eq!(heavy.coords(), v.with(&[(*b"wght", 900.0)]).coords());
        assert!(v.with(&[(*b"slnt", -10.0), (*b"wght", f32::NAN)]).coords().is_default());
        // An axis not named stays: the weight set first is still there after the size is set, and reads back.
        let both = v.with(&[(*b"wght", 250.0)]).with(&[(*b"opsz", 20.0)]);
        assert_eq!(both.coords(), v.with(&[(*b"wght", 250.0), (*b"opsz", 20.0)]).coords());
        for (tag, want) in [(b"wght", 250.0), (b"opsz", 20.0)] {
            let got = both.value(tag).unwrap();
            assert!((got - want).abs() < 0.1, "{got}, not {want}");
        }
        assert_eq!((v.value(b"wght"), v.value(b"slnt"), inter().value(b"wght")), (Some(400.0), None, None));
    }

    #[test]
    fn at_600_it_is_the_fixed_semibold() {
        let s = Font::new(file("Inter-SemiBold.ttf")).unwrap();
        let v = variable().with(&[(*b"wght", 600.0)]);
        for c in "aegBQ@%é&0".chars() {
            assert!(v.advance(v.glyph(c)).abs_diff(s.advance(s.glyph(c))) <= 1, "{c}");
            let (a, b) = (around(&v, c), s.bounds(s.glyph(c)).unwrap());
            assert!(a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= 2), "{c}: {a:?} {b:?}");
        }
        // Kerning changes with the weight too: the pair as the fixed file has it.
        let pair = |f: &Font, a: char, b: char| f.kerning(f.glyph(a), f.glyph(b));
        for (a, b) in [('A', 'V'), ('T', 'o'), ('L', 'T'), ('r', '.')] {
            assert!(pair(&v, a, b).abs_diff(pair(&s, a, b)) <= 1, "{a}{b}: {} {}", pair(&v, a, b), pair(&s, a, b));
        }
        // The ink grows with the weight, and text set heavier is wider.
        let ink = |f: &Font| rasterize(f, f.glyph('a'), 48.0, 0.0).data.iter().map(|&p| p as u32).sum::<u32>();
        let thin = variable().with(&[(*b"wght", 100.0)]);
        assert!(ink(&thin) < ink(&variable()) && ink(&variable()) < ink(&v));
        let width = |f: &Font| layout(f, "Living type", 20.0, f32::INFINITY).width;
        assert!(width(&variable()) < width(&v));
    }

    /// A font file is foreign bytes when an app brings its own: whatever its variation tables say, no panic,
    /// no endless loop, no huge allocation.
    #[test]
    fn broken_variation_tables_never_panic() {
        let good = file("InterVariable.ttf");
        let table = |tag: &[u8; 4]| {
            let n = u16::from_be_bytes([good[4], good[5]]) as usize;
            (0..n).map(|i| 12 + 16 * i).find(|&r| &good[r..r + 4] == tag).map(|r| {
                let at = |o: usize| u32::from_be_bytes(good[r + o..r + o + 4].try_into().unwrap()) as usize;
                (at(8), at(12))
            })
        };
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let glyphs: Vec<char> = "aé@g%&Qfi".chars().collect();
        for round in 0..300 {
            let mut bad = good.clone();
            // A few bytes changed in one of the tables that vary the font (headers and data alike).
            let (o, len) = table([b"gvar", b"HVAR", b"fvar", b"avar", b"GDEF", b"glyf"][round % 6]).unwrap();
            let head = if round % 2 == 0 { len.min(64) } else { len };
            for _ in 0..1 + rnd() % 6 {
                bad[o + rnd() as usize % head] = rnd() as u8;
            }
            let Ok(f) = Font::new(bad) else { continue };
            let f = f.with(&[(*b"wght", 100.0 + (rnd() % 800) as f32), (*b"opsz", 14.0 + (rnd() % 18) as f32)]);
            for &c in &glyphs {
                let g = f.glyph(c);
                let _ = (f.advance(g), f.bounds(g), f.kerning(g, f.glyph('V')));
                let b = rasterize(&f, g, 24.0, 0.0);
                assert!(b.data.len() < 1 << 20, "a glyph of {} bytes", b.data.len());
            }
            let _ = layout(&f, "Living type fi", 18.0, 200.0);
        }
        // Cut short anywhere in its variation tables.
        let (o, len) = table(b"gvar").unwrap();
        for cut in [o + 3, o + 20, o + len / 2, o + len - 1] {
            if let Ok(f) = Font::new(good[..cut].to_vec()) {
                let f = f.with(&[(*b"wght", 700.0)]);
                let _ = rasterize(&f, f.glyph('a'), 24.0, 0.0);
            }
        }
    }
}
