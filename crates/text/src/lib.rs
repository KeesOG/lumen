//! Text, ours from the font file up (D14, D31): a TrueType font reader ([`Font`]), a rasterizer that gives every
//! pixel the exact area a glyph covers ([`raster`]), and layout of simple scripts (character map, standard
//! ligatures, kerning, line breaks: [`layout()`]). Kept free of any GPU code: the renderer caches what this makes.

// Init (PIN screen) and the shell draw text with this: a panic in init is a kernel panic. Tests exempt (O3).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

mod font;
pub mod layout;
pub mod raster;

pub use font::{Font, Metrics, Outline};
pub use layout::{Glyph, Layout, Line, layout};
pub use raster::{Bitmap, rasterize};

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
}
