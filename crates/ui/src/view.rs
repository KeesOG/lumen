//! Views (D32): a UI is a tree of plain data built by `view(&State)`; sizes are in units (`Ui::unit` pixels each).

use crate::spring::Spring;
pub use render::{Align, FontRef};
use std::rc::Rc;

/// How children are stacked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Top to bottom.
    Column,
    /// Left to right.
    Row,
    /// On top of each other, back to front.
    Stack,
}

/// Where children sit across the stacking direction (and, in a Stack, in both directions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cross {
    Start,
    Center,
    End,
    /// As wide (Column) or tall (Row) as the parent's content.
    Stretch,
}

/// Where the children sit along the stacking direction when there is room left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Main {
    Start,
    Center,
    End,
    /// The room between the children.
    Between,
}

/// One side's size rule.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Size {
    /// As big as the content.
    Auto,
    /// This many units.
    Fixed(f32),
    /// A share of the room left along the parent's direction (weight); across it, as much as there is.
    Grow(f32),
}

/// A rounded, filled box behind the view's children (a card), with its shadow when `elevation` > 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fill {
    pub color: [f32; 4],
    pub radius: f32,
    pub elevation: f32,
    /// Living glass (D121): what lies behind shows through, blurred by `[0]` and bent at the edge by `[1]` units,
    /// `color` its tint (alpha: how much). None: a card of `color`.
    pub glass: Option<[f32; 2]>,
    /// A wash: the flat colour alone, with no sheen and no rim (what dims the screen behind something).
    pub wash: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: String,
    pub font: FontRef,
    pub size: f32,
    pub color: [f32; 4],
    pub align: Align,
    /// Living type (D127): the weight it is set in (None: the font's own), and how much heavier it is while
    /// the control it is in shows pressed. A change of either moves on a spring. Only a variable font moves.
    pub weight: Option<f32>,
    pub firm: f32,
}

/// A finger resting on a view with [`View::on_hold`] sends its message after this long (s)…
pub const HOLD_FIRST: f64 = 0.45;
/// …then again this often (s) until it lifts.
pub const HOLD_REPEAT: f64 = 0.07;

/// A finger dragging a view: totals since it went down, in units; velocity in units per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drag {
    pub phase: Phase,
    pub dx: f32,
    pub dy: f32,
    pub vx: f32,
    pub vy: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Start,
    Move,
    /// Lifted: the view's springs take over with the finger's velocity.
    End,
}

/// Turns a drag into the app's message.
pub type OnDrag<M> = Rc<dyn Fn(Drag) -> M>;

pub struct View<M> {
    pub key: Option<u64>,
    pub axis: Axis,
    pub cross: Cross,
    pub main: Main,
    pub width: Size,
    pub height: Size,
    /// Left, top, right, bottom.
    pub padding: [f32; 4],
    pub spacing: f32,
    pub fill: Option<Fill>,
    pub label: Option<Label>,
    /// Pixels drawn elsewhere (D65: an app's own surface), over the fill, from the frame's top-left corner.
    pub pixels: Option<render::Pixels>,
    pub opacity: f32,
    pub scale: f32,
    /// Moved by this many units after layout, its children with it (the room it takes stays where it was).
    pub offset: [f32; 2],
    /// None: inherited (the mode's default at the root).
    pub spring: Option<Spring>,
    pub on_tap: Option<M>,
    /// Sent while a finger rests on the view: once after [`HOLD_FIRST`] s, then every [`HOLD_REPEAT`] s until it
    /// lifts (a key that repeats); a tap that held does not tap too.
    pub on_hold: Option<M>,
    pub on_drag: Option<OnDrag<M>>,
    /// Out of reach (a disabled control): a finger on it or on anything inside it taps, holds and presses
    /// nothing, and the touch ends there (it does not reach what is behind). Drags and scrolling still pass.
    pub disabled: bool,
    /// The thing this view stands for (D122): a view that arrives with the id of one already there grows out of
    /// that one, and shrinks back into it when it leaves, in place of fading where it is. See [`View::morph`].
    pub morph: Option<u64>,
    /// Scrolls its children along its axis (Column: up and down, Row: sideways) inside its frame, which clips them.
    pub scroll: bool,
    /// Rows built on demand (a long list): only those near the viewport exist; see [`list`].
    pub lazy: Option<Lazy<M>>,
    pub children: Vec<View<M>>,
}

/// A lazy list's rows: `count` of them, each `extent` units long along the list (spacing included), built by
/// `row(i)` when near the viewport.
pub struct Lazy<M> {
    pub count: usize,
    pub extent: f32,
    pub row: Rc<dyn Fn(usize) -> View<M>>,
}

impl<M> View<M> {
    fn new(axis: Axis, children: Vec<View<M>>) -> View<M> {
        View {
            key: None,
            axis,
            cross: Cross::Stretch,
            main: Main::Start,
            width: Size::Auto,
            height: Size::Auto,
            padding: [0.0; 4],
            spacing: 0.0,
            fill: None,
            label: None,
            pixels: None,
            opacity: 1.0,
            scale: 1.0,
            offset: [0.0; 2],
            spring: None,
            on_tap: None,
            on_hold: None,
            on_drag: None,
            disabled: false,
            morph: None,
            scroll: false,
            lazy: None,
            children,
        }
    }

    /// A stable identity among its siblings (lists that reorder): the view keeps its layers and motion.
    pub fn key(mut self, k: u64) -> Self {
        self.key = Some(k);
        self
    }
    pub fn cross(mut self, c: Cross) -> Self {
        self.cross = c;
        self
    }
    pub fn main(mut self, m: Main) -> Self {
        self.main = m;
        self
    }
    pub fn width(mut self, s: Size) -> Self {
        self.width = s;
        self
    }
    pub fn height(mut self, s: Size) -> Self {
        self.height = s;
        self
    }
    /// Fixed width and height.
    pub fn size(self, w: f32, h: f32) -> Self {
        self.width(Size::Fixed(w)).height(Size::Fixed(h))
    }
    /// A share of the room left along the parent's direction.
    pub fn grow(mut self, weight: f32) -> Self {
        self.width = Size::Grow(weight);
        self.height = Size::Grow(weight);
        self
    }
    pub fn padding(mut self, p: f32) -> Self {
        self.padding = [p; 4];
        self
    }
    pub fn padding_each(mut self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        self.padding = [left, top, right, bottom];
        self
    }
    pub fn spacing(mut self, s: f32) -> Self {
        self.spacing = s;
        self
    }
    pub fn fill(mut self, color: [f32; 4], radius: f32, elevation: f32) -> Self {
        self.fill = Some(Fill { color, radius, elevation, glass: None, wash: false });
        self
    }
    /// A flat colour over the view's box, with none of a card's sheen or rim: what dims the screen behind a
    /// sheet, a menu or the lock.
    pub fn wash(mut self, color: [f32; 4]) -> Self {
        self.fill = Some(Fill { color, radius: 0.0, elevation: 0.0, glass: None, wash: true });
        self
    }
    /// A glass pane (D121): what lies behind it blurred by `blur` units and bent at its edge by `bend`, tinted by
    /// `tint` (its alpha: how much), its rim lit by the scene's light.
    pub fn glass(mut self, tint: [f32; 4], radius: f32, blur: f32, bend: f32) -> Self {
        self.fill = Some(Fill { color: tint, radius, elevation: 0.0, glass: Some([blur, bend]), wash: false });
        self
    }
    pub fn opacity(mut self, o: f32) -> Self {
        self.opacity = o;
        self
    }
    /// Moves the view and its children by (dx, dy) units after layout (a dragged view).
    pub fn offset(mut self, dx: f32, dy: f32) -> Self {
        self.offset = [dx, dy];
        self
    }
    /// Scale around the view's centre, its children included.
    pub fn scale(mut self, s: f32) -> Self {
        self.scale = s;
        self
    }
    /// How changes of this view and its children move (`Spring::NONE`: they jump, e.g. under a finger).
    pub fn spring(mut self, s: Spring) -> Self {
        self.spring = Some(s);
        self
    }
    /// Out of reach: see [`View::disabled`] (the field). How it looks is the caller's (the style's dimming).
    pub fn disabled(mut self, yes: bool) -> Self {
        self.disabled = yes;
        self
    }
    /// Marks the view as "the thing" `id` (D122: what is tapped becomes what it opens). Give the same id to the
    /// small view (an icon, a row) and to what it opens (a window, a page): the new one grows out of the one
    /// that is there, on its spring, and shrinks back into it when it goes. With no other view of that id on
    /// screen, the view comes and goes as any other.
    pub fn morph(mut self, id: u64) -> Self {
        self.morph = Some(id);
        self
    }

    pub fn on_tap(mut self, m: M) -> Self {
        self.on_tap = Some(m);
        self
    }
    pub fn on_hold(mut self, m: M) -> Self {
        self.on_hold = Some(m);
        self
    }
    pub fn on_drag(mut self, f: impl Fn(Drag) -> M + 'static) -> Self {
        self.on_drag = Some(Rc::new(f));
        self
    }
    /// Scrolls its children (they may be longer than it); a finger drags them, a flick glides them, the ends
    /// spring back. The position is kept by the toolkit, per view (key it if siblings come and go).
    pub fn scroll(mut self) -> Self {
        self.scroll = true;
        self
    }
}

/// A scrolling column of `count` rows, each `extent` units tall (its gap to the next included): only the rows near
/// what is shown are built, so its length doesn't matter. Each row is keyed by its index unless it has a key.
pub fn list<M>(count: usize, extent: f32, row: impl Fn(usize) -> View<M> + 'static) -> View<M> {
    let mut v = View::new(Axis::Column, vec![]).scroll();
    v.lazy = Some(Lazy { count, extent, row: Rc::new(row) });
    v
}

pub fn column<M>(children: Vec<View<M>>) -> View<M> {
    View::new(Axis::Column, children)
}

pub fn row<M>(children: Vec<View<M>>) -> View<M> {
    View::new(Axis::Row, children)
}

pub fn stack<M>(children: Vec<View<M>>) -> View<M> {
    View::new(Axis::Stack, children)
}

/// Empty room: `spacer().grow(1.0)` pushes its siblings apart.
pub fn spacer<M>() -> View<M> {
    View::new(Axis::Stack, vec![])
}

/// Text in `font` at `size` units; wraps to the width it is given.
pub fn text<M>(s: impl Into<String>, font: &FontRef, size: f32) -> View<M> {
    let mut v = View::new(Axis::Stack, vec![]);
    v.label = Some(Label {
        text: s.into(),
        font: font.clone(),
        size,
        color: [1.0; 4],
        align: Align::Start,
        weight: None,
        firm: 0.0,
    });
    v
}

impl<M> View<M> {
    /// Shows `p` (one pixel per pixel; the view's frame should be the pixels' size).
    pub fn pixels(mut self, p: render::Pixels) -> Self {
        self.pixels = Some(p);
        self
    }

    /// The text's colour (text views).
    pub fn color(mut self, c: [f32; 4]) -> Self {
        if let Some(l) = &mut self.label {
            l.color = c;
        }
        self
    }
    /// The text's weight on the font's own scale (400 regular, 600 semibold): a change moves there on a spring
    /// (living type, D127). A font that is not variable stays as it is.
    pub fn weight(mut self, w: f32) -> Self {
        if let Some(l) = &mut self.label {
            l.weight = Some(w);
        }
        self
    }
    /// The text firms up by `by` of weight while the control it is in is pressed (D127: a label firms up under
    /// the finger). For a label of one line with room: heavier text is a little wider.
    pub fn firm(mut self, by: f32) -> Self {
        if let Some(l) = &mut self.label {
            l.firm = by;
        }
        self
    }
    /// The text's alignment in its box (text views).
    pub fn align(mut self, a: Align) -> Self {
        if let Some(l) = &mut self.label {
            l.align = a;
        }
        self
    }
}

/// The fonts the system style's weights are drawn with (D110). Two weights ship: Regular and SemiBold.
#[derive(Clone)]
pub struct Fonts {
    pub regular: FontRef,
    pub semibold: FontRef,
}

impl Fonts {
    /// The font for a weight (100 to 900): SemiBold from 550 up.
    pub fn weight(&self, weight: u16) -> &FontRef {
        if weight >= 550 { &self.semibold } else { &self.regular }
    }
}

/// Text in a text style of the system style, in `color`. (The style's line height is not used yet: lines are
/// set at the font's own.)
pub fn styled<M>(s: impl Into<String>, fonts: &Fonts, t: style::TextStyle, color: [f32; 4]) -> View<M> {
    text(s, fonts.weight(t.weight), t.size).color(color)
}
