//! Layout of simple scripts (D31): characters to glyphs by the font's cmap, standard ligatures, kerning, and lines
//! broken greedily at spaces (or inside a word too long for a line). Left to right only. Positions are in pixels,
//! y down, from the box's top-left; a full OpenType shaper can replace the glyph step without changing this API.

use crate::font::Font;

/// A placed glyph: its pen position on the baseline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph {
    pub id: u16,
    pub x: f32,
    pub y: f32,
    /// Byte index in the text of the first character it shows.
    pub cluster: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub glyphs: Vec<Glyph>,
    /// Ink advance without trailing spaces.
    pub width: f32,
    pub baseline: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Layout {
    pub lines: Vec<Line>,
    /// The widest line.
    pub width: f32,
    /// From the top of the first line's ascender to the bottom of the last line's descender.
    pub height: f32,
    pub line_height: f32,
}

impl Layout {
    pub fn glyphs(&self) -> impl Iterator<Item = &Glyph> {
        self.lines.iter().flat_map(|l| &l.glyphs)
    }
}

/// One glyph of a paragraph before lines: id, advance (kerning included), source byte index, whether it is a space.
struct Shaped {
    id: u16,
    adv: f32,
    cluster: usize,
    space: bool,
}

fn shape(font: &Font, text: &str, start: usize, scale: f32) -> Vec<Shaped> {
    let chars: Vec<(usize, char)> = text.char_indices().map(|(i, c)| (start + i, c)).collect();
    let ids: Vec<u16> = chars.iter().map(|&(_, c)| font.glyph(c)).collect();
    let mut out: Vec<Shaped> = Vec::with_capacity(ids.len());
    let mut i = 0;
    while let (Some(rest), Some(&(cluster, c))) = (ids.get(i..), chars.get(i)) {
        let Some(&own) = rest.first() else { break };
        let (id, n) = font.ligature(rest).unwrap_or((own, 1));
        out.push(Shaped { id, adv: 0.0, cluster, space: c.is_whitespace() });
        i += n.max(1);
    }
    let mut next = out.iter().skip(1).map(|g| g.id).collect::<Vec<_>>().into_iter();
    for g in &mut out {
        let kern = next.next().map_or(0, |n| font.kerning(g.id, n));
        g.adv = (font.advance(g.id) as f32 + kern as f32) * scale;
    }
    out
}

/// Lays `text` out at `size` pixels per em in lines no wider than `max_width` (`f32::INFINITY`: no wrapping).
pub fn layout(font: &Font, text: &str, size: f32, max_width: f32) -> Layout {
    let m = font.metrics;
    let scale = size / m.units_per_em as f32;
    let (asc, desc) = (m.ascender as f32 * scale, -(m.descender as f32) * scale);
    let line_height = (asc + desc + m.line_gap as f32 * scale).ceil();
    let mut lines: Vec<Vec<(u16, f32, usize, bool)>> = vec![]; // (id, x, cluster, space)
    let mut start = 0;
    for para in text.split('\n') {
        let shaped = shape(font, para, start, scale);
        start += para.len() + 1;
        let mut line: Vec<(u16, f32, usize, bool)> = vec![];
        let mut x = 0.0f32;
        let mut i = 0;
        while i < shaped.len() {
            // The next word: non-spaces, then the spaces after it.
            let mut j = i;
            while shaped.get(j).is_some_and(|g| !g.space) {
                j += 1;
            }
            let word = shaped.get(i..j).unwrap_or_default();
            // Where the word would end: the right edge of its last glyph, summed the way the glyphs are placed and
            // the line's width is reported below. So a text laid out again in the width it measured to breaks at
            // the same places (a sum in another order differs in the last bit, and wrapped a lone word).
            let edge = |from: f32, g: &Shaped| from + font.advance(g.id) as f32 * scale;
            let (mut end, mut right) = (x, x);
            for g in word {
                right = edge(end, g);
                end += g.adv;
            }
            if right > max_width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                x = 0.0;
            }
            for g in word {
                // A word wider than a whole line breaks where it must.
                if edge(x, g) > max_width && !line.is_empty() && x > 0.0 {
                    lines.push(std::mem::take(&mut line));
                    x = 0.0;
                }
                line.push((g.id, x, g.cluster, false));
                x += g.adv;
            }
            // Spaces stay on the line they end (a wrap only ever comes before a word).
            while let Some(g) = shaped.get(j).filter(|g| g.space) {
                line.push((g.id, x, g.cluster, true));
                x += g.adv;
                j += 1;
            }
            i = j;
        }
        lines.push(line);
    }
    let mut out = Layout { line_height, ..Layout::default() };
    for (n, l) in lines.into_iter().enumerate() {
        let baseline = (asc + n as f32 * line_height).round();
        // Width up to the end of the last non-space glyph.
        let width = l.iter().rev().find(|g| !g.3).map_or(0.0, |g| g.1 + font.advance(g.0) as f32 * scale);
        out.width = out.width.max(width);
        let glyphs = l.into_iter().map(|(id, x, cluster, _)| Glyph { id, x, y: baseline, cluster }).collect();
        out.lines.push(Line { glyphs, width, baseline });
    }
    out.height =
        if out.lines.is_empty() { 0.0 } else { (asc + desc + (out.lines.len() - 1) as f32 * line_height).ceil() };
    out
}
