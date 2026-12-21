//! Colour maths for the style: OKLCH (lightness, chroma, hue; Björn Ottosson's Oklab) to sRGB with the chroma
//! brought into gamut, and WCAG 2.2 contrast. A colour is straight (not premultiplied) sRGB, as the renderer
//! takes it.

/// Red, green, blue, alpha; each 0 to 1, sRGB-encoded, not premultiplied.
pub type Color = [f32; 4];

/// sRGB-encoded channel to linear light.
fn linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Linear light to an sRGB-encoded channel.
fn encoded(c: f32) -> f32 {
    if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// OKLCH to linear sRGB, which may lie outside 0 to 1 (a colour no screen of ours shows).
fn oklch_linear(l: f32, c: f32, h: f32) -> [f32; 3] {
    let (sin, cos) = h.to_radians().sin_cos();
    let (a, b) = (c * cos, c * sin);
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    [
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_93 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_4 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
    ]
}

fn in_gamut(rgb: &[f32; 3]) -> bool {
    rgb.iter().all(|v| (-0.0005..=1.0005).contains(v))
}

/// The opaque sRGB colour of lightness `l` (0 black to 1 white), chroma `c` (0 grey; about 0.3 is the most any
/// hue reaches) and hue `h` in degrees. A chroma the screen cannot show at this lightness is lowered until it
/// can: the lightness and the hue are kept, so contrast worked out from the lightness holds.
pub fn oklch(l: f32, c: f32, h: f32) -> Color {
    let l = l.clamp(0.0, 1.0);
    let mut rgb = oklch_linear(l, c.max(0.0), h);
    if !in_gamut(&rgb) {
        // Bisect the chroma: `lo` is always in gamut (0 is a grey).
        let (mut lo, mut hi) = (0.0, c.max(0.0));
        for _ in 0..20 {
            let mid = (lo + hi) / 2.0;
            if in_gamut(&oklch_linear(l, mid, h)) { lo = mid } else { hi = mid }
        }
        rgb = oklch_linear(l, lo, h);
    }
    let [r, g, b] = rgb.map(|v| encoded(v.clamp(0.0, 1.0)));
    [r, g, b, 1.0]
}

/// The hue of a colour in degrees (0 to 360, as [`oklch`] takes it); None for a grey, which has none.
pub fn hue(c: Color) -> Option<f32> {
    let [r, g, b] = [linear(c[0]), linear(c[1]), linear(c[2])];
    // Linear sRGB to Oklab (the inverse of `oklch_linear`).
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    let a = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
    let b = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;
    (a.hypot(b) > 0.005).then(|| b.atan2(a).to_degrees().rem_euclid(360.0))
}

/// WCAG relative luminance of an opaque colour (alpha is not looked at).
pub fn luminance(c: Color) -> f32 {
    let [r, g, b, _] = c;
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// WCAG contrast ratio of two opaque colours: 1 (the same) to 21 (black on white).
pub fn contrast(a: Color, b: Color) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `c` with another alpha.
pub const fn alpha(c: Color, a: f32) -> Color {
    [c[0], c[1], c[2], a]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_colours() {
        let near = |a: Color, b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.004);
        assert!(near(oklch(1.0, 0.0, 0.0), [1.0, 1.0, 1.0]));
        assert!(near(oklch(0.0, 0.0, 0.0), [0.0, 0.0, 0.0]));
        // sRGB red is oklch(0.628, 0.2577, 29.23); blue oklch(0.452, 0.3132, 264.05).
        assert!(near(oklch(0.628, 0.2577, 29.23), [1.0, 0.0, 0.0]), "{:?}", oklch(0.628, 0.2577, 29.23));
        assert!(near(oklch(0.452, 0.3132, 264.05), [0.0, 0.0, 1.0]), "{:?}", oklch(0.452, 0.3132, 264.05));
    }

    #[test]
    fn out_of_gamut_keeps_lightness() {
        // No screen shows chroma 0.4 at any hue: every channel still lands in range and the luminance is the
        // grey's of that lightness within a little (hue changes luminance only slightly at equal Oklab L).
        for h in (0..360).step_by(15) {
            let c = oklch(0.7, 0.4, h as f32);
            assert!(c.iter().all(|v| (0.0..=1.0).contains(v)), "{h}: {c:?}");
            let grey = luminance(oklch(0.7, 0.0, 0.0));
            assert!((luminance(c) - grey).abs() < 0.08, "{h}: {} vs {grey}", luminance(c));
        }
    }

    #[test]
    fn contrast_ends() {
        assert!((contrast([0.0, 0.0, 0.0, 1.0], [1.0; 4]) - 21.0).abs() < 0.01);
        assert_eq!(contrast([0.3, 0.4, 0.5, 1.0], [0.3, 0.4, 0.5, 1.0]), 1.0);
    }
}
