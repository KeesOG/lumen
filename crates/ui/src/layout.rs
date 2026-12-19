//! Stack layout (D32): one measure pass (the size a view wants inside a limit) and one place pass (the frame it
//! gets). Everything here is in pixels: units times `unit`.

use crate::view::{Axis, Cross, Label, Main, Size, View};
use render::Rect;
use std::collections::HashMap;

/// A view's frame in pixels, in pre-order (a view, then its children's subtrees).
pub fn layout<M>(root: &View<M>, frame: Rect, unit: f32) -> Vec<Rect> {
    layout_with(root, frame, unit, &mut Texts::default())
}

/// [`layout`], measuring text through `texts` (kept between layouts: a rebuild measures only new text).
pub fn layout_with<M>(root: &View<M>, frame: Rect, unit: f32, texts: &mut Texts) -> Vec<Rect> {
    texts.next();
    let mut out = Vec::new();
    place(root, frame, unit, texts, &mut out);
    out
}

/// What text measured to: (font, pixel size, width limit, text) -> laid-out width and height. Holds what the last
/// two layouts used, so it stays the size of what is on screen.
#[derive(Default)]
pub struct Texts {
    now: HashMap<(usize, u32, u32, String), [f32; 2]>,
    last: HashMap<(usize, u32, u32, String), [f32; 2]>,
    /// Text laid out (not found) since this was made: for tests and logs.
    pub misses: u64,
}

impl Texts {
    fn next(&mut self) {
        self.last = std::mem::take(&mut self.now);
    }

    fn size(&mut self, lb: &Label, px: f32, max_w: f32) -> [f32; 2] {
        let key = (lb.font.key(), px.to_bits(), max_w.to_bits(), lb.text.clone());
        if let Some(&s) = self.now.get(&key) {
            return s;
        }
        let s = match self.last.remove(&key) {
            Some(s) => s,
            None => {
                self.misses += 1;
                let lay = text::layout(&lb.font.0, &lb.text, px, max_w);
                [lay.width, lay.height]
            }
        };
        self.now.insert(key, s);
        s
    }
}

fn fixed(s: Size, unit: f32) -> Option<f32> {
    match s {
        Size::Fixed(v) => Some(v * unit),
        _ => None,
    }
}

/// The size `v` wants when it may be at most `max` (either side may be infinite).
pub fn measure<M>(v: &View<M>, max: [f32; 2], unit: f32, tx: &mut Texts) -> [f32; 2] {
    let [l, t, r, b] = v.padding.map(|p| p * unit);
    let (fw, fh) = (fixed(v.width, unit), fixed(v.height, unit));
    if let (Some(w), Some(h)) = (fw, fh) {
        return [w, h];
    }
    let inner = [fw.unwrap_or(max[0]) - l - r, fh.unwrap_or(max[1]) - t - b].map(|x| x.max(0.0));
    let mut content = [0.0f32; 2];
    if let Some(lb) = &v.label {
        content = tx.size(lb, lb.size * unit, inner[0]);
    }
    let gap = v.spacing * unit * v.children.len().saturating_sub(1) as f32;
    let kids = v.children.iter().map(|c| measure(c, inner, unit, tx));
    let kids = match v.axis {
        Axis::Column => kids.fold([0.0f32, gap], |a, k| [a[0].max(k[0]), a[1] + k[1]]),
        Axis::Row => kids.fold([gap, 0.0f32], |a, k| [a[0] + k[0], a[1].max(k[1])]),
        Axis::Stack => kids.fold([0.0f32; 2], |a, k| [a[0].max(k[0]), a[1].max(k[1])]),
    };
    if !v.children.is_empty() {
        content = [content[0].max(kids[0]), content[1].max(kids[1])];
    }
    [fw.unwrap_or(content[0] + l + r), fh.unwrap_or(content[1] + t + b)]
}

fn place<M>(v: &View<M>, frame: Rect, unit: f32, tx: &mut Texts, out: &mut Vec<Rect>) {
    out.push(frame);
    let [l, t, r, b] = v.padding.map(|p| p * unit);
    let c = Rect::new(frame.x + l, frame.y + t, (frame.w - l - r).max(0.0), (frame.h - t - b).max(0.0));
    if v.children.is_empty() {
        return;
    }
    // Along (main) and across (cross) the stacking direction, as (position, length) pairs of the content box.
    let along = v.axis == Axis::Row;
    let (m0, mlen, c0, clen) = if along { (c.x, c.w, c.y, c.h) } else { (c.y, c.h, c.x, c.w) };
    let pick = |s: [f32; 2]| if along { (s[0], s[1]) } else { (s[1], s[0]) };
    let rule = |k: &View<M>| if along { (k.width, k.height) } else { (k.height, k.width) };
    let cross_place = |len: f32, avail: f32, start: f32, how: Cross| match how {
        Cross::Start | Cross::Stretch => start,
        Cross::Center => start + (avail - len) * 0.5,
        Cross::End => start + avail - len,
    };
    // A scrolling view's children are as long as they want along it.
    let mut limit = [c.w, c.h];
    if v.scroll && v.axis != Axis::Stack {
        limit[along as usize ^ 1] = f32::INFINITY;
    }
    if v.axis == Axis::Stack {
        for k in &v.children {
            let want = measure(k, limit, unit, tx);
            let side = |s: Size, want: f32, avail: f32| match s {
                Size::Fixed(x) => x * unit,
                Size::Grow(_) => avail,
                Size::Auto if v.cross == Cross::Stretch => avail,
                Size::Auto => want.min(avail),
            };
            let (w, h) = (side(k.width, want[0], c.w), side(k.height, want[1], c.h));
            let x = cross_place(w, c.w, c.x, v.cross);
            let y = cross_place(h, c.h, c.y, v.cross);
            place(k, Rect::new(x, y, w, h), unit, tx, out);
        }
        return;
    }
    let wants: Vec<[f32; 2]> = v.children.iter().map(|k| measure(k, limit, unit, tx)).collect();
    let gap = v.spacing * unit;
    let n = v.children.len();
    // In a scrolling view there is no room to share: growing children are their own length.
    let grows = |k: &View<M>| !v.scroll && matches!(rule(k).0, Size::Grow(_));
    let weights: f32 = v
        .children
        .iter()
        .filter(|k| grows(k))
        .map(|k| if let Size::Grow(w) = rule(k).0 { w.max(0.0) } else { 0.0 })
        .sum();
    let fixed_len: f32 = v.children.iter().zip(&wants).filter(|(k, _)| !grows(k)).map(|(_, s)| pick(*s).0).sum();
    let room = (mlen - fixed_len - gap * (n - 1) as f32).max(0.0);
    let (mut pos, between) = if weights > 0.0 {
        (m0, gap)
    } else {
        match v.main {
            Main::Start => (m0, gap),
            Main::Center => (m0 + room * 0.5, gap),
            Main::End => (m0 + room, gap),
            Main::Between if n > 1 => (m0, gap + room / (n - 1) as f32),
            Main::Between => (m0, gap),
        }
    };
    for (k, want) in v.children.iter().zip(&wants) {
        let (rm, rc) = rule(k);
        let (wm, wc) = pick(*want);
        let len = match rm {
            Size::Grow(w) if grows(k) => room * w.max(0.0) / weights,
            _ => wm,
        };
        let across = match rc {
            Size::Fixed(x) => x * unit,
            Size::Grow(_) => clen,
            Size::Auto if v.cross == Cross::Stretch => clen,
            Size::Auto => wc.min(clen),
        };
        let cpos = cross_place(across, clen, c0, v.cross);
        let r = if along { Rect::new(pos, cpos, len, across) } else { Rect::new(cpos, pos, across, len) };
        place(k, r, unit, tx, out);
        pos += len + between;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{column, row, spacer, stack};

    type V = View<()>;

    #[test]
    fn columns_stack_children_with_padding_and_spacing() {
        let v: V = column(vec![spacer().size(50.0, 20.0), spacer().size(30.0, 10.0)]).padding(5.0).spacing(4.0);
        assert_eq!(measure(&v, [1000.0; 2], 1.0, &mut Texts::default()), [60.0, 44.0]);
        let f = layout(&v, Rect::new(0.0, 0.0, 200.0, 300.0), 2.0);
        // Unit 2: padding 10, spacing 8; stretch keeps fixed widths.
        assert_eq!(f[1], Rect::new(10.0, 10.0, 100.0, 40.0));
        assert_eq!(f[2], Rect::new(10.0, 58.0, 60.0, 20.0));
    }

    #[test]
    fn grow_shares_the_room_left_by_weight() {
        let v: V = row(vec![spacer().size(40.0, 10.0), spacer().grow(1.0), spacer().grow(3.0)]).spacing(10.0);
        let f = layout(&v, Rect::new(0.0, 0.0, 240.0, 50.0), 1.0);
        // 240 - 40 - 2*10 = 180 left: 45 and 135; across, grow fills.
        assert_eq!(f[1], Rect::new(0.0, 0.0, 40.0, 10.0));
        assert_eq!(f[2], Rect::new(50.0, 0.0, 45.0, 50.0));
        assert_eq!(f[3], Rect::new(105.0, 0.0, 135.0, 50.0));
    }

    #[test]
    fn alignment_along_and_across() {
        let kids = || vec![spacer::<()>().size(20.0, 10.0), spacer().size(20.0, 30.0)];
        let f = layout(&row(kids()).main(Main::End).cross(Cross::Center), Rect::new(0.0, 0.0, 100.0, 50.0), 1.0);
        assert_eq!(f[1], Rect::new(60.0, 20.0, 20.0, 10.0));
        assert_eq!(f[2], Rect::new(80.0, 10.0, 20.0, 30.0));
        let f = layout(&row(kids()).main(Main::Between), Rect::new(0.0, 0.0, 100.0, 50.0), 1.0);
        assert_eq!((f[1].x, f[2].x), (0.0, 80.0));
        let f = layout(&column(kids()).main(Main::Center).cross(Cross::End), Rect::new(0.0, 0.0, 100.0, 100.0), 1.0);
        assert_eq!(f[1], Rect::new(80.0, 30.0, 20.0, 10.0));
    }

    #[test]
    fn stacks_overlay_and_nested_trees_come_out_in_pre_order() {
        let v: V = stack(vec![column(vec![spacer().size(10.0, 10.0)]).padding(2.0), spacer().size(5.0, 5.0)])
            .cross(Cross::Center);
        let f = layout(&v, Rect::new(0.0, 0.0, 100.0, 100.0), 1.0);
        assert_eq!(f.len(), 4);
        assert_eq!(f[1], Rect::new(43.0, 43.0, 14.0, 14.0));
        assert_eq!(f[2], Rect::new(45.0, 45.0, 10.0, 10.0));
        assert_eq!(f[3], Rect::new(47.5, 47.5, 5.0, 5.0));
    }
}
