//! Lumen's UI toolkit (D32). An [`App`] describes its UI as a tree of [`View`]s from its state; [`Ui`] lays it out
//! (stacks), diffs it against the last tree into renderer layers (D30: only changed paints are repainted), moves every
//! change with springs, and turns touch into taps and drags that become the app's messages.
//!
//! In-process first (D32 (4)): the shell runs `Ui` itself; in M3 the same tree crosses the D9 protocol.

// The shell runs this: a panic here ends the shell (it starts again at the lock screen). Tests exempt (O9).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

pub mod gesture;
pub mod layout;
pub mod scroll;
pub mod spring;
pub mod view;

pub use gesture::{Gesture, Recogniser};
pub use spring::{Spring, Value};
pub use view::*;

use render::{LayerId, Mode, Paint, Rect, Scene};
use scroll::Scroller;
use std::collections::HashMap;

/// An app: its state, the messages that change it, and the view of it.
pub trait App {
    type Msg: Clone;
    fn update(&mut self, msg: Self::Msg);
    fn view(&self) -> View<Self::Msg>;
    /// How strong shadows are, 0 to 1 (1: the renderer's own, made for dark pages; a light style asks for less).
    fn shade(&self) -> f32 {
        1.0
    }
    /// What the last message should feel like, if it made something land that the toolkit cannot see as a tap or a
    /// hold (a sheet let go past its mark): the motion token of what moves. Asked once after every message.
    fn feel(&mut self) -> Option<style::Motion> {
        None
    }
}

/// The layers a view may have, back to front.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Role {
    Shadow,
    Fill,
    Pixels,
    Label,
}

/// One view after layout, as it should look (targets for its springs).
struct Item<M> {
    path: u64,
    key: Option<u64>,
    /// The view's frame centre and size after its ancestors' scales; its layers' scale.
    centre: [f32; 2],
    size: [f32; 2],
    scale: f32,
    opacity: f32,
    spring: Spring,
    fill: Option<Fill>,
    label: Option<(Label, Rect)>,
    pixels: Option<render::Pixels>,
    on_tap: Option<M>,
    on_hold: Option<M>,
    on_drag: Option<OnDrag<M>>,
    /// Disabled, or inside a disabled view: takes no tap, hold or press, and stops them going further out.
    inert: bool,
    /// The thing it stands for or is part of (D122): the id and the path of the view marked with it.
    morph: Option<(u64, u64)>,
    /// Paths of this view and its ancestors (a fling moves all of them).
    line: Vec<u64>,
    /// The scrolling view it is in (innermost), and the lazy list it is a row of (or inside a row of).
    under: Option<u64>,
    list: Option<u64>,
    /// A scrolling view: its axis (0: x, 1: y), how far it scrolls and its viewport length (pixels).
    scroll: Option<(usize, f32, f32)>,
}

/// A scrolling view's state: where its content is, and its own frame moving with its springs (the clip).
struct Scrolling {
    s: Scroller,
    axis: usize,
    /// Centre x/y, width, height, (unused), scale: like a layer's.
    frame: [Value; 6],
    outer: Option<u64>,
    /// A lazy list: rows, row length (px), and the rows built [first, end).
    lazy: Option<(usize, f32, usize, usize)>,
}

/// What a moving finger moves: an app's draggable view (with its path), or a scrolling view (with the finger's
/// travel when the drag began: the content follows from there, no jump by the slop).
#[derive(Clone)]
enum Target<M> {
    App(OnDrag<M>, u64),
    Scroll(u64, Option<f32>),
}

/// What a layer is doing: its springs (centre x/y, width, height, opacity, scale). Labels don't animate their size
/// (it would re-wrap the text every frame); their width and height springs stay unused.
struct Live {
    id: LayerId,
    v: [Value; 6],
    under: Option<u64>,
    list: Option<u64>,
    /// The group layer it fades in or out with (D35).
    group: Option<LayerId>,
    /// Removed with the scrolling view it was in: that view's last offset and clip, kept while it fades out.
    kept: Option<([f32; 2], Rect)>,
    /// Shrinking back into the thing it came from (D122): the frame it leaves, the frame it goes to, how much
    /// smaller that is, and its own scale when it left. Its kept offset and clip shrink with it.
    shrink: Option<([f32; 2], [f32; 2], f32, f32)>,
    /// Its opacity when it began to shrink.
    shrink_from: f32,
    /// Growing out of the thing it came from: how much smaller that is, and the scale it grows to. It is solid
    /// for most of the way (see [`solid`]), not see-through until it has arrived.
    grow: Option<(f32, f32)>,
}

/// How solid a view is that grows out of (or shrinks into) a thing `k` times its size, at `r` of its full size:
/// see-through only over the first third of the way from the small end, so the page reads as a page while it
/// moves and never lies half-seen over the home.
fn solid(r: f32, k: f32) -> f32 {
    if k >= 1.0 {
        return 1.0;
    }
    ((r - k) / ((1.0 - k) * 0.33)).clamp(0.0, 1.0)
}

/// How the light glides to each new reading: quick and without overshoot (a light swinging past where the phone
/// points would look wrong).
const LIGHT_SPRING: Spring = Spring { response: 0.12, damping: 1.0 };

/// Where a shadow of blur `blur` sits from its card's centre under `light` (where the light comes from): away from
/// it, as far as 0.6 of the blur for the light of a scene nobody tilts (from above), more when the light is low.
fn drop(light: [f32; 2], blur: f32) -> [f32; 2] {
    let k = 0.6 * blur / -render::LIGHT[1];
    [-light[0] * k, -light[1] * k]
}

/// A subtree arriving or leaving, faded as one layer (D35): its layers are drawn into the group's cache and the
/// group is composed at the subtree's opacity, so the window under a row never shows through it and one layer is
/// composed instead of all of them.
struct Group {
    id: LayerId,
    /// The subtree's root view.
    root: u64,
    /// The opacity of the whole subtree, from 0 (arriving) or 1 (leaving) to `to`.
    fade: Value,
    to: f32,
    spring: Spring,
    /// 0: made this frame (its members are painted); 1: its cache is painted, still at its first opacity (a frame
    /// ahead of showing it); 2: fading.
    stage: u8,
    /// Leaving: its layers go with it when it has faded out.
    leaving: bool,
    /// Faded in, it stays whole (composed as one layer, its members not) until something in it changes: then it
    /// splits into its members, which shows the same pixels (at once if it holds glass, which a group cannot show).
    /// What it held when it came to rest.
    rest: Option<u64>,
    /// The renderer is still painting it ahead (D36): it stays hidden, its fade not started.
    waiting: bool,
    /// Carried as one picture out of or into the thing it stands for (D122), in place of fading where it is.
    morph: Option<Carried>,
}

/// A group's way between the small thing and its own place: a scaling about one fixed point, from `k` times
/// its size (fade 0) to its own (fade 1).
#[derive(Clone, Copy)]
struct Carried {
    fixed: [f32; 2],
    k: f32,
    /// The group's box at its own place, once its picture is painted (it is not worked out again on the way:
    /// off the screen's edge the picture would be cut and painted anew).
    rest: Option<Rect>,
    /// How far its members and the group are moved together in this frame, and its size (1: its own).
    shift: [f32; 2],
    r: f32,
}

impl Carried {
    fn new((from, to, k): ([f32; 2], [f32; 2], f32)) -> Carried {
        // Every point p of the frame `from` is at c + (p - from) * r on the way, c on the line to `to`: that
        // is a scaling about the one point that stays where it is.
        let fixed = [from[0] + (to[0] - from[0]) / (1.0 - k), from[1] + (to[1] - from[1]) / (1.0 - k)];
        Carried { fixed, k, rest: None, shift: [0.0; 2], r: 1.0 }
    }
}

impl Group {
    /// The fade was started and is over: at rest, or within a hundredth of where it goes. The eye sees no step that small, and a
    /// spring takes a second or more to come to rest from there: glass, which shows as a stand-in while its
    /// group fades, waited that long to become glass (its lit edge came late after every change of page).
    fn faded(&self, t: f64) -> bool {
        // A picture growing to its place is there only within half a pixel: it splits into its layers then,
        // and a hundredth short would show as a step.
        if self.morph.is_some() && !self.leaving {
            // (Past its place counts as there: the picture never grows beyond its own size, so while its spring
            // swings past and back nothing moves, and the panes would wait a quarter of a second to be glass.)
            return self.stage == 2 && (self.fade.settled(t) || self.fade.at(t).0 > self.to - 0.0005);
        }
        self.stage == 2 && (self.fade.settled(t) || (self.fade.at(t).0 - self.to).abs() < 0.01)
    }
}

/// A colour change in flight (D32 (3)): the layer in its new colour, and the layer it was (its old paint, still
/// in its cache) right over it, following it exactly and fading out. A card's or text's pixels are linear in its
/// colour, so the two together show the colour between them; nothing is repainted while it moves (D30).
struct Ghost {
    id: LayerId,
    /// How much of the old colour shows, 1 to 0.
    fade: Value,
}

/// A colour change being made ready (D36): the new paint in a hidden layer of its own under the layer it will
/// replace, painted ahead within the renderer's budget while the old one still shows. When every one is painted
/// they take their layers' places in one frame that paints nothing, and the old layers fade out over them as
/// [`Ghost`]s. So a change of every colour on the screen at once (the user switches the style) costs no frame
/// its time: before this, each layer was painted twice in the frame of the change.
struct Fresh {
    id: LayerId,
    /// The spring of the fade to come.
    spring: Spring,
    /// Frames since it was made or its paint last changed: it has been through the renderer once at 1.
    age: u32,
    /// The renderer has not painted it yet ([`Ui::waiting`]).
    waiting: bool,
}

/// A paint's colour, if it is one a change can animate (cards and text).
fn color_of(p: &Paint) -> Option<[f32; 4]> {
    match p {
        Paint::Card { color, .. }
        | Paint::Wash { color }
        | Paint::Text { color, .. }
        | Paint::Glass { tint: color, .. } => Some(*color),
        _ => None,
    }
}

/// The paint with another colour.
fn with_color(p: &Paint, c: [f32; 4]) -> Paint {
    let mut p = p.clone();
    if let Paint::Card { color, .. }
    | Paint::Wash { color }
    | Paint::Text { color, .. }
    | Paint::Glass { tint: color, .. } = &mut p
    {
        *color = c;
    }
    p
}

pub struct Ui<A: App> {
    pub app: A,
    pub scene: Scene,
    /// Pixels per unit.
    pub unit: f32,
    size: [f32; 2],
    items: Vec<Item<A::Msg>>,
    live: HashMap<(u64, Role), Live>,
    /// Layers of removed views fading out, on top; dropped once invisible.
    dying: Vec<(Role, Live)>,
    groups: Vec<Group>,
    order: Vec<LayerId>,
    dirty: bool,
    built: bool,
    /// The last frame moved something (the frame after it must be drawn too: it settles).
    moved: bool,
    /// The scene's light on its way to the last one measured ([`Ui::set_light`]): x and y, drawn every frame.
    light: [Value; 2],
    gestures: Recogniser,
    /// What the leading finger is on: its tap message, its drag handler and that view's path.
    tap: Option<A::Msg>,
    drag: Option<Target<A::Msg>>,
    /// Scrolling views by path, outer before inner; the one a finger holds still.
    scrolls: HashMap<u64, Scrolling>,
    scroll_order: Vec<u64>,
    held: Option<u64>,
    /// A finger moved a scrolling view since the last frame.
    scrolled: bool,
    /// Text measured by recent layouts.
    pub texts: layout::Texts,
    /// A released drag's velocity (px/s) for the view it moved, applied when the new tree is diffed.
    fling: Option<(u64, f32, f32)>,
    /// The latest time seen (s), for springs started by input.
    now: f64,
    /// The view a finger presses (its path), from when it shows pressed (s), and whether it does yet.
    press: Option<(u64, f64, bool)>,
    /// Living type (D127): the weight each text view with one is at, by its path.
    weights: HashMap<u64, Value>,
    /// The view a finger drags (its path): drawn over the others, with what it holds, until it is back at rest.
    lifted: Option<u64>,
    /// The view a finger drags now (path, from the drag's start to its end): it and what it holds follow the
    /// finger exactly, no spring (a spring trails the finger); let go, they settle on their springs.
    dragging: Option<u64>,
    /// A finger is down and moving (a drag of any kind: a view's own, a list's scroll), from the drag's start
    /// to its end.
    following: bool,
    /// Colour changes in flight, by the layer they belong to.
    ghosts: HashMap<(u64, Role), Ghost>,
    /// Colour changes being made ready, by the layer they will replace.
    fresh: HashMap<(u64, Role), Fresh>,
    /// What a resting finger sends ([`View::on_hold`]), when next (s), and whether it has sent it yet.
    hold: Option<(A::Msg, f64, bool)>,
    /// What has happened since [`Ui::take_feel`] that is felt (D124): the heaviest of it.
    feel: Option<style::Motion>,
}

/// Press feedback: a pressed view sinks in by this much on each side (units), at most [`PRESS_MOST`] of its size, so
/// a tile shrinks visibly and a whole window barely. Only its layers' scale changes: nothing is repainted (D30).
const PRESS_IN: f32 = 2.0;
const PRESS_MOST: f32 = 0.04;
/// Only views up to this share of the screen sink (controls: a tile, a row, a button). A surface (a whole window)
/// would barely show it, yet every frame of its press would redraw the screen.
const PRESS_AREA: f32 = 0.25;
/// Where a finger could also start scrolling, the press shows only once it has stayed this long (s) without
/// dragging, so a scroll does not flash every row it starts on.
const PRESS_WAIT: f64 = 0.09;

/// The scale a view of `w` x `h` pixels has while pressed.
fn pressed_scale(w: f32, h: f32, unit: f32) -> f32 {
    1.0 - (2.0 * PRESS_IN * unit / w.max(h).max(1.0)).min(PRESS_MOST)
}

fn mix(h: u64, k: u64) -> u64 {
    // FNV-1a over the 8 bytes of k, from h.
    let mut h = h ^ 0xcbf2_9ce4_8422_2325;
    for b in k.to_le_bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

impl<A: App> Ui<A> {
    /// `size` in pixels; `unit` pixels per unit (from the display's density, read by the caller).
    pub fn new(app: A, size: [f32; 2], unit: f32, mode: Mode) -> Ui<A> {
        Ui {
            app,
            scene: Scene::new(mode),
            unit,
            size,
            items: vec![],
            live: HashMap::new(),
            dying: vec![],
            groups: vec![],
            order: vec![],
            dirty: true,
            built: false,
            moved: false,
            light: render::LIGHT.map(Value::new),
            gestures: Recogniser::new(8.0 * unit),
            tap: None,
            drag: None,
            scrolls: HashMap::new(),
            scroll_order: vec![],
            held: None,
            scrolled: false,
            texts: layout::Texts::default(),
            fling: None,
            now: 0.0,
            press: None,
            weights: HashMap::new(),
            lifted: None,
            dragging: None,
            following: false,
            ghosts: HashMap::new(),
            fresh: HashMap::new(),
            hold: None,
            feel: None,
        }
    }

    /// What the hand should feel now (D124), once: the motion token of the heaviest thing that happened since the
    /// last call (a control tapped, a hold that took, what the app said landed). The caller plays its pulse.
    pub fn take_feel(&mut self) -> Option<style::Motion> {
        self.feel.take()
    }

    fn felt(&mut self, m: style::Motion) {
        // Motion's spatial tokens are in order of weight.
        self.feel = Some(self.feel.map_or(m, |was| if (m as usize) > (was as usize) { m } else { was }));
    }

    /// How far the scrolling view with `key` is scrolled at its latest time (pixels), if it is in the tree.
    pub fn scrolled(&self, key: u64) -> Option<f32> {
        let it = self.items.iter().find(|it| it.key == Some(key) && it.scroll.is_some())?;
        Some(self.scrolls.get(&it.path)?.s.at(self.now).0)
    }

    /// Each scrolling view's offset for what is in it (pixels, whole ones) and its clip on screen, at `t`.
    fn scroll_fx(&self, t: f64) -> HashMap<u64, ([f32; 2], Rect)> {
        let mut fx: HashMap<u64, ([f32; 2], Rect)> = HashMap::new();
        for p in &self.scroll_order {
            let Some(s) = self.scrolls.get(p) else { continue };
            let outer = s.outer.and_then(|o| fx.get(&o).copied());
            let o0 = outer.map_or([0.0; 2], |o| o.0);
            let [cx, cy, w, h, _, k] = s.frame.map(|v| v.at(t).0);
            let r = Rect::new(cx - w * k * 0.5 + o0[0], cy - h * k * 0.5 + o0[1], w * k, h * k);
            let clip = outer.map_or(r, |o| o.1.intersect(&r));
            let mut o = o0;
            *along_mut(&mut o, s.axis) -= (s.s.at(t).0 * k).round();
            fx.insert(*p, (o, clip));
        }
        fx
    }

    /// Tells the toolkit which hidden layers the renderer has not made ready yet ([`render::Renderer::waiting`],
    /// after each frame drawn): a group's fade and a colour change wait until theirs are (D36).
    pub fn waiting(&mut self, layers: &[LayerId]) {
        for g in &mut self.groups {
            g.waiting = layers.contains(&g.id);
        }
        for f in self.fresh.values_mut() {
            f.waiting = layers.contains(&f.id);
        }
    }

    /// Colour changes made ready take their layers' places, all in one frame, once every one is painted (and has
    /// been through the renderer at all): the old layers stay over them and fade out.
    fn swap_fresh(&mut self, t: f64) {
        if self.fresh.is_empty() || !self.fresh.values().all(|f| f.age >= 1 && !f.waiting) {
            return;
        }
        for (key, f) in std::mem::take(&mut self.fresh) {
            let Some(l) = self.live.get_mut(&key) else {
                self.scene.remove(f.id);
                continue;
            };
            let old = std::mem::replace(&mut l.id, f.id);
            // A change still fading when the next one lands ends there: one old layer fades at a time.
            if let Some(g) = self.ghosts.remove(&key) {
                self.scene.remove(g.id);
                self.order.retain(|id| *id != g.id);
            }
            let mut fade = Value::new(1.0);
            fade.retarget(0.0, f.spring, t);
            self.ghosts.insert(key, Ghost { id: old, fade });
        }
    }

    /// Keeps each colour change in the making exactly under the layer it will replace, hidden.
    fn place_fresh(&mut self) {
        for (k, f) in &self.fresh {
            let owner = self.live.get(k).and_then(|l| self.scene.get(l.id));
            let Some(o) = owner.map(|o| (o.at, o.size, o.scale, o.clip)) else { continue };
            let Some(layer) = self.scene.place(f.id) else { continue };
            (layer.at, layer.scale, layer.opacity, layer.clip) = (o.0, o.2, 0.0, o.3);
            self.scene.resize(f.id, o.1);
        }
        for f in self.fresh.values_mut() {
            f.age = f.age.saturating_add(1);
        }
    }

    /// The finger lets go of what it pressed (a rebuild springs it back).
    fn release(&mut self) {
        let shown = self.press.take().is_some_and(|(_, _, shown)| shown);
        self.dirty |= shown;
    }

    /// The finger that held a scrolling view still has gone (a tap, or a drag of something else).
    fn let_go(&mut self) {
        if let Some(s) = self.held.take().and_then(|p| self.scrolls.get_mut(&p)) {
            s.s.release(0.0, self.now);
            self.scrolled = true;
        }
    }

    /// The app's state, to read.
    pub fn app(&self) -> &A {
        &self.app
    }

    /// Changes the app's state from outside (a clock ticking); the view is rebuilt on the next frame.
    pub fn with(&mut self, f: impl FnOnce(&mut A)) {
        f(&mut self.app);
        self.dirty = true;
    }

    /// Whether the view with `key` is at rest: in the tree, its layers and those of the views it is in where they are
    /// going (not moving, scaling or fading), and not in a subtree fading in or out (D35). Content that changes every
    /// frame (an app's own surface, D65) changes only then: in motion, each new frame would be drawn with everything
    /// around it (a window still settling does not hide what is under it). A change of state not built yet (a tap
    /// that closes the window) may start motion, so it is not rest either.
    pub fn at_rest(&self, key: u64) -> bool {
        if self.dirty {
            return false;
        }
        let Some(it) = self.items.iter().find(|it| it.key == Some(key)) else { return false };
        let t = self.now;
        self.live.iter().filter(|((p, _), _)| it.line.contains(p)).all(|(_, l)| l.v.iter().all(|v| v.settled(t)))
            && !self.groups.iter().any(|g| g.rest.is_none() && it.line.contains(&g.root))
    }

    /// Whether views taken out of the tree are still on screen, on their way out (fading, or shrinking back into
    /// what they came from), or a change of state has yet to be built. What they show must stay alive that long.
    pub fn leaving(&self) -> bool {
        self.dirty || !self.dying.is_empty()
    }

    /// Where the view with `key` will be on screen (its target frame), if it is in the tree.
    pub fn rect(&self, key: u64) -> Option<Rect> {
        let it = self.items.iter().find(|it| it.key == Some(key))?;
        let (w, h) = (it.size[0] * it.scale, it.size[1] * it.scale);
        Some(Rect::new(it.centre[0] - w * 0.5, it.centre[1] - h * 0.5, w, h))
    }

    /// A finger is down and moving: what is drawn follows it, and a frame is the better the later it starts
    /// (it shows the finger nearer to where it is). Not so for a finger that only presses, or for motion nobody
    /// holds: the frame after a tap may build a whole page.
    pub fn following(&self) -> bool {
        self.following
    }

    /// Sends the app a message; the view is rebuilt on the next frame.
    pub fn send(&mut self, m: A::Msg) {
        self.app.update(m);
        if let Some(m) = self.app.feel().filter(|m| m.is_spatial()) {
            self.felt(m);
        }
        self.dirty = true;
    }

    /// Fingers down now at `time_ns` (CLOCK_MONOTONIC, as frames).
    pub fn touch(&mut self, time_ns: u64, points: &[input::Point]) {
        self.now = self.now.max(time_ns as f64 / 1e9);
        for g in self.gestures.touch(time_ns, points) {
            match g {
                Gesture::Down { x, y } => {
                    let items = &self.items;
                    let hit: Vec<&Item<A::Msg>> = self.hit(x, y).into_iter().filter_map(|i| items.get(i)).collect();
                    // The innermost view that takes the tap; a disabled one takes it and does nothing with it.
                    let tapped = hit.iter().rev().find(|it| it.inert || it.on_tap.is_some()).copied();
                    let tapped = tapped.filter(|it| !it.inert);
                    self.tap = tapped.and_then(|it| it.on_tap.clone());
                    let held = hit.iter().rev().find(|it| it.inert || it.on_hold.is_some());
                    let held = held.filter(|it| !it.inert).and_then(|it| it.on_hold.clone());
                    self.hold = held.map(|m| (m, self.now + view::HOLD_FIRST, false));
                    // The innermost thing a finger moves: a draggable view, or a scrolling one.
                    self.drag = hit.iter().rev().find_map(|it| match (&it.on_drag, it.scroll) {
                        (Some(f), _) => Some(Target::App(f.clone(), it.path)),
                        (None, Some(_)) => Some(Target::Scroll(it.path, None)),
                        _ => None,
                    });
                    // A gliding list stops under the finger; that touch is not a tap on what glides by.
                    let list = hit.iter().rev().find(|it| it.scroll.is_some()).map(|it| it.path);
                    self.held = None;
                    let wait = if list.is_some() { PRESS_WAIT } else { 0.0 };
                    let screen = self.size[0] * self.size[1];
                    // Big views are not controls; nor is an app's own surface (D65), which draws its own feedback.
                    let control = |it: &&Item<A::Msg>| {
                        it.size[0] * it.size[1] * it.scale * it.scale <= screen * PRESS_AREA && it.pixels.is_none()
                    };
                    self.press = tapped.filter(control).map(|it| (it.path, self.now + wait, false));
                    if let Some(s) = list.and_then(|p| self.scrolls.get_mut(&p)) {
                        if s.s.moving(self.now) {
                            self.tap = None;
                            self.press = None;
                        }
                        s.s.hold(self.now);
                        self.held = list;
                        self.scrolled = true;
                    }
                }
                Gesture::Tap { .. } => {
                    // A control (what shows a press) ticks when its tap is taken; a page that takes taps does not.
                    let control = self.press.is_some();
                    self.release();
                    self.let_go();
                    let held = self.hold.take().is_some_and(|(_, _, sent)| sent);
                    if let Some(m) = self.tap.take().filter(|_| !held) {
                        if control {
                            self.felt(style::Motion::SpatialFast);
                        }
                        self.send(m);
                    }
                }
                Gesture::Drag { phase, dx, dy, vx, vy } => {
                    self.following = phase != Phase::End;
                    // A finger that moves is not pressing what it went down on.
                    if phase == Phase::Start {
                        self.hold = None;
                        self.release();
                        if let Some(Target::App(_, path)) = &self.drag {
                            self.lifted = Some(*path);
                        }
                    }
                    self.dragged(phase, dx, dy, vx, vy);
                }
                Gesture::Cancel => {
                    self.following = false;
                    self.dragging = None;
                    self.hold = None;
                    self.release();
                    (self.tap, self.drag) = (None, None);
                    self.let_go();
                }
            }
        }
    }

    /// The leading finger drags (totals since down, velocity; pixels): what it went down on moves.
    fn dragged(&mut self, phase: Phase, dx: f32, dy: f32, vx: f32, vy: f32) {
        match self.drag.clone() {
            Some(Target::App(f, path)) => {
                self.dragging = (phase != Phase::End).then_some(path);
                let u = self.unit;
                let m = f(Drag { phase, dx: dx / u, dy: dy / u, vx: vx / u, vy: vy / u });
                if phase == Phase::End {
                    self.fling = Some((path, vx, vy));
                    self.drag = None;
                    self.let_go();
                }
                self.send(m);
            }
            Some(Target::Scroll(p, base)) => {
                let Some(s) = self.scrolls.get_mut(&p) else { return };
                let (d, v) = (along([dx, dy], s.axis), along([vx, vy], s.axis));
                let base = base.unwrap_or(d);
                // The content moves with the finger: a finger going up scrolls further down.
                s.s.drag(base - d);
                self.drag = Some(Target::Scroll(p, Some(base)));
                if phase == Phase::End {
                    s.s.release(-v, self.now);
                    (self.drag, self.held) = (None, None);
                }
                self.scrolled = true;
            }
            None => {}
        }
    }

    /// Items under (x, y) as shown now, back to front: a filled view where its card is on screen, any other view
    /// where its frame will be.
    /// A view in a scrolling one counts only where its viewport shows it.
    fn hit(&self, x: f32, y: f32) -> Vec<usize> {
        let t = self.now;
        let fx = self.scroll_fx(t);
        self.items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                let (cx, cy, w, h) = match self.live.get(&(it.path, Role::Fill)) {
                    Some(l) => {
                        let [cx, cy, w, h, _, s] = l.v.map(|v| v.at(t).0);
                        (cx, cy, w * s, h * s)
                    }
                    None => (it.centre[0], it.centre[1], it.size[0] * it.scale, it.size[1] * it.scale),
                };
                let (o, clip) = match it.under.and_then(|p| fx.get(&p)) {
                    Some(&(o, c)) => (o, Some(c)),
                    None => ([0.0; 2], None),
                };
                let (cx, cy) = (cx + o[0], cy + o[1]);
                let inside = clip.is_none_or(|c| x >= c.x && x <= c.x + c.w && y >= c.y && y <= c.y + c.h);
                inside && (x - cx).abs() <= w * 0.5 && (y - cy).abs() <= h * 0.5
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Brings the scene to time `now_ns`: rebuilds and diffs the view if the state changed, then moves every layer
    /// along its springs. True when the scene changed (draw it); false when it is as last time (draw nothing).
    /// Turns the scene's one light (D121) toward `light`: glass rims follow it in the renderer, shadows move away
    /// from it here. It glides there on a short spring, a step every frame: a sensor measures more slowly than
    /// the screen draws, and a light jumping from reading to reading shows. Nothing is laid out again.
    pub fn set_light(&mut self, light: [f32; 2]) {
        if self.light.iter().zip(light).all(|(v, x)| v.target() == x) {
            return;
        }
        let t = self.now;
        for (v, x) in self.light.iter_mut().zip(light) {
            v.retarget(x, LIGHT_SPRING, t);
        }
        // (The next frame moves it and draws.)
        self.moved = true;
    }

    /// The light where its spring is at `t`: the scene lit from there, the shadows shifted by its turn.
    fn step_light(&mut self, t: f64) -> bool {
        let [x, y] = self.light.each_ref().map(|v| v.at(t).0);
        let len = (x * x + y * y).sqrt();
        // (Between two directions the springs cut the corner, a little short of length 1: made whole again.)
        let now = if (len - 1.0).abs() < 1e-3 || len < 1e-3 { [x, y] } else { [x / len, y / len] };
        let was = self.scene.light;
        if was == now {
            return false;
        }
        self.scene.light = now;
        for (_, l) in self.live.iter_mut().filter(|(k, _)| k.1 == Role::Shadow) {
            let Some(&Paint::Shadow { blur, .. }) = self.scene.get(l.id).map(|x| x.paint()) else { continue };
            let (a, b) = (drop(was, blur), drop(now, blur));
            for (v, d) in l.v.iter_mut().zip([b[0] - a[0], b[1] - a[1]]) {
                v.shift(d);
            }
        }
        true
    }

    pub fn frame(&mut self, now_ns: u64) -> bool {
        let t = now_ns as f64 / 1e9;
        self.now = self.now.max(t);
        // A lazy list scrolled past the rows it has builds the next ones (half a screen ahead each way).
        for s in self.scrolls.values() {
            if let Some((count, ext, first, end)) = s.lazy {
                let (pos, view) = (s.s.at(t).0, s.s.view);
                let a = ((pos / ext).floor().max(0.0) as usize).min(count);
                let b = (((pos + view) / ext).ceil().max(0.0) as usize).min(count);
                self.dirty |= a < first || b > end;
            }
        }
        // A press waiting out its time shows now (the view rebuilds with it), or keeps the frames coming until then.
        let mut waiting = false;
        if let Some((_, at, shown)) = &mut self.press
            && !*shown
        {
            if self.now >= *at {
                *shown = true;
                self.dirty = true;
            } else {
                waiting = true;
            }
        }
        // A finger resting on a view that repeats (a key): its message now, and the frames keep coming till then.
        if let Some((m, next, sent)) = &mut self.hold {
            if self.now >= *next {
                let m = m.clone();
                // From the planned time (no drift with the frame rate); after a stall, not a burst.
                let first = !*sent;
                (*next, *sent) = ((*next + view::HOLD_REPEAT).max(self.now), true);
                // The hold takes: felt once, not at every repeat.
                if first {
                    self.felt(style::Motion::Spatial);
                }
                self.send(m);
            }
            waiting = true;
        }
        let rebuilt = self.dirty;
        if self.dirty {
            self.dirty = false;
            self.rebuild(t);
        }
        let lit = self.step_light(t);
        // A dragged view let go is drawn in its place again once it has come to rest.
        if let Some(p) = self.lifted
            && !matches!(self.drag, Some(Target::App(..)))
        {
            let lines = self.items.iter().filter(|it| it.line.contains(&p));
            let mut layers = lines.flat_map(|it| [Role::Shadow, Role::Fill, Role::Label].map(|r| (it.path, r)));
            if layers.all(|k| self.live.get(&k).is_none_or(|l| l.v.iter().all(|v| v.settled(t)))) {
                // (Put back in the order by a rebuild on the next frame.)
                self.lifted = None;
                self.dirty = true;
            }
        }
        let mut moving = waiting || lit || self.light.iter().any(|v| !v.settled(t));
        // A weight on its way: the text is set anew each frame until it is there.
        if self.weights.values().any(|v| !v.settled(t)) {
            (moving, self.dirty) = (true, true);
        }
        for l in self.live.values().chain(self.dying.iter().map(|(_, l)| l)) {
            moving |= l.v.iter().any(|v| !v.settled(t));
        }
        moving |= self.scrolls.values().any(|s| s.s.moving(t));
        moving |= self.groups.iter().any(|g| g.stage < 2 || !g.faded(t));
        let (scene, before) = (&mut self.scene, self.dying.len());
        self.dying.retain(|(_, l)| {
            let gone = l.v[4].settled(t) && l.v[4].target() <= 0.0;
            if gone {
                scene.remove(l.id);
            }
            !gone
        });
        if self.dying.len() != before {
            let ids: std::collections::HashSet<LayerId> = self.scene.layers().map(|(id, _)| id).collect();
            self.order.retain(|id| ids.contains(id));
        }
        self.swap_fresh(t);
        let fx = self.scroll_fx(t);
        // Groups carried as one picture (D122): how far along each is, and how far its members move with it.
        let mut carried: HashMap<LayerId, [f32; 2]> = HashMap::new();
        for g in &mut self.groups {
            let p = if g.faded(t) { g.to } else { g.fade.at(t).0 }.clamp(0.0, 1.0);
            // Shown from this frame on (`place_groups` starts it): it is at its first place in this one already.
            let shown = g.stage == 2 || (g.stage == 1 && !g.waiting);
            let Some(m) = &mut g.morph else { continue };
            (m.shift, m.r) = ([0.0; 2], 1.0);
            if let Some(b) = m.rest.filter(|_| shown) {
                // Scaled about its own centre by the renderer, so moved by what the fixed point asks on top.
                let c = [b.x + b.w * 0.5, b.y + b.h * 0.5];
                m.r = m.k + (1.0 - m.k) * p;
                m.shift = [(m.fixed[0] - c[0]) * (1.0 - m.r), (m.fixed[1] - c[1]) * (1.0 - m.r)];
                carried.insert(g.id, m.shift);
            }
        }
        let all = self.live.iter().map(|(&(_, r), l)| (r, l)).chain(self.dying.iter().map(|(r, l)| (*r, l)));
        for (role, l) in all {
            let [cx, cy, w, h, o, s] = l.v.map(|v| v.at(t).0);
            let Some(layer) = self.scene.place(l.id) else { continue };
            let (w, h) = if role == Role::Label { (layer.size[0], layer.size[1]) } else { (w.max(0.0), h.max(0.0)) };
            let mut o = o;
            if let Some((k, full)) = l.grow.filter(|g| g.1 > 0.0) {
                o *= solid(s / full, k);
            }
            let (mut off, mut clip) = match l.under.and_then(|p| fx.get(&p)).or(l.kept.as_ref()) {
                Some(&(o, c)) => (o, Some(c)),
                None => ([0.0; 2], None),
            };
            if let Some((from, to, k, scale)) = l.shrink.filter(|m| m.3 > 0.0 && m.2 < 1.0) {
                // As far on its way as its own scale says: every point p of the frame it left is at
                // c + (p - from) * r, the frame's centre c on the line to where it goes.
                let r = (s / scale).clamp(k, 1.0);
                // Its own opacity only says when it is gone (its spring ends with the others'); what is seen
                // follows how far it has shrunk.
                o = l.shrink_from * solid(r, k);
                let f = (1.0 - r) / (1.0 - k);
                let c = [from[0] + (to[0] - from[0]) * f, from[1] + (to[1] - from[1]) * f];
                off = [off[0] * r, off[1] * r];
                clip =
                    clip.map(|q| Rect::new(c[0] + (q.x - from[0]) * r, c[1] + (q.y - from[1]) * r, q.w * r, q.h * r));
            }
            if let Some(d) = l.group.and_then(|g| carried.get(&g)) {
                off = [off[0] + d[0], off[1] + d[1]];
                clip = clip.map(|q| Rect::new(q.x + d[0], q.y + d[1], q.w, q.h));
            }
            layer.at = [cx - w * 0.5 + off[0], cy - h * 0.5 + off[1]];
            layer.clip = clip;
            layer.scale = s;
            layer.opacity = o.clamp(0.0, 1.0);
            if role != Role::Label {
                self.scene.resize(l.id, [w, h]);
            }
        }
        self.place_ghosts(t);
        // A colour change in the making keeps the frames coming: the renderer paints it over them.
        moving |= !self.fresh.is_empty();
        self.place_fresh();
        moving |= self.ghosts.values().any(|g| !g.fade.settled(t));
        self.place_groups(t);
        let scrolled = std::mem::take(&mut self.scrolled);
        let changed = moving || rebuilt || self.moved || scrolled;
        self.moved = moving;
        changed
    }

    /// Puts each colour change's old paint right over its layer, at the share of the old colour still showing; ends
    /// those that have faded out.
    fn place_ghosts(&mut self, t: f64) {
        let mut ended = vec![];
        for (k, g) in &self.ghosts {
            let owner = self.live.get(k).and_then(|l| self.scene.get(l.id));
            let Some(o) = owner.map(|o| (o.at, o.size, o.scale, o.opacity, o.clip)) else { continue };
            let f = g.fade.at(t).0.clamp(0.0, 1.0);
            if g.fade.settled(t) {
                ended.push(*k);
            }
            let Some(layer) = self.scene.place(g.id) else { continue };
            (layer.at, layer.scale, layer.opacity, layer.clip) = (o.0, o.2, o.3 * f, o.4);
            self.scene.resize(g.id, o.1);
        }
        for k in &ended {
            let Some(g) = self.ghosts.remove(k) else { continue };
            self.scene.remove(g.id);
            self.order.retain(|id| *id != g.id);
        }
    }

    /// Starts, places and ends the fading groups (D35). A group holds its members' layers on screen (their shown
    /// part, in whole pixels); one that has faded in splits into its members at the first change inside it, one that
    /// has faded out goes with them.
    fn place_groups(&mut self, t: f64) {
        if self.groups.is_empty() {
            return;
        }
        let mut boxes: HashMap<LayerId, Rect> = HashMap::new();
        let mode = self.scene.mode;
        for (_, l) in self.scene.layers() {
            if let Some(g) = l.group.filter(|_| l.opacity > 0.0 && l.paint().shown(mode)) {
                let r = l.shown(mode);
                if !r.is_empty() {
                    boxes.entry(g).and_modify(|b| *b = b.union(&r)).or_insert(r);
                }
            }
        }
        let mut ended = vec![];
        for g in &mut self.groups {
            match g.stage {
                0 => g.stage = 1,
                1 if g.waiting => {}
                1 => {
                    g.stage = 2;
                    g.fade.retarget(g.to, g.spring, t);
                }
                _ if g.faded(t) && g.leaving => {
                    ended.push((g.id, true));
                    continue;
                }
                _ => {}
            }
            let Some(layer) = self.scene.place(g.id) else { continue };
            // Members off screen are not drawn into it.
            let screen = Rect::new(0.0, 0.0, self.size[0], self.size[1]);
            let b = boxes.get(&g.id).map_or(Rect::default(), |b| b.intersect(&screen));
            let (mut x0, mut y0) = (b.x.floor(), b.y.floor());
            let (x1, y1) = ((b.x + b.w).ceil(), (b.y + b.h).ceil());
            let mut size = [(x1 - x0).max(1.0), (y1 - y0).max(1.0)];
            layer.opacity = if g.faded(t) { g.to } else { g.fade.at(t).0 }.clamp(0.0, 1.0);
            layer.scale = 1.0;
            if let Some(m) = &mut g.morph {
                match m.rest.filter(|_| g.stage == 2) {
                    // On its way: its box as it was painted, moved with its members, at its size on the way.
                    Some(r) => {
                        // (Its size to the bit: a picture of another size is another picture.)
                        (x0, y0, size) = (r.x + m.shift[0], r.y + m.shift[1], [r.w, r.h]);
                        layer.scale = m.r;
                        layer.opacity = solid(m.r, m.k);
                    }
                    // Not shown yet (its picture is being painted where its members are).
                    None => m.rest = Some(Rect::new(x0, y0, size[0], size[1])),
                }
            }
            layer.at = [x0, y0];
            // Arriving, the members show only through the group (at 0 until it fades); leaving, on their own until
            // the group's cache is painted.
            layer.live = !g.leaving || g.stage == 2;
            self.scene.resize(g.id, size);
            if g.stage == 2 && !g.leaving && g.faded(t) {
                // Glass cannot stay inside one: in a group's picture it is a card of its tint, not glass (D121).
                let glass = self.scene.members(g.id).any(|(_, m)| matches!(m.paint(), Paint::Glass { .. }));
                if glass {
                    ended.push((g.id, false));
                    continue;
                }
                let held = self.scene.get(g.id).map(|l| self.scene.version_of(g.id, l));
                match g.rest {
                    None => g.rest = held,
                    Some(r) if held != Some(r) => ended.push((g.id, false)),
                    _ => {}
                }
            }
        }
        if ended.is_empty() {
            return;
        }
        for &(gid, leaving) in &ended {
            self.scene.remove(gid);
            if leaving {
                let scene = &mut self.scene;
                self.dying.retain(|(_, l)| {
                    let mine = l.group == Some(gid);
                    if mine {
                        scene.remove(l.id);
                    }
                    !mine
                });
            } else {
                for l in self.live.values_mut().filter(|l| l.group == Some(gid)) {
                    l.group = None;
                    if let Some(layer) = self.scene.place(l.id) {
                        layer.group = None;
                    }
                }
                let more = self.ghosts.values().map(|g| g.id).chain(self.fresh.values().map(|f| f.id));
                for id in more.collect::<Vec<_>>() {
                    if let Some(layer) = self.scene.place(id).filter(|l| l.group == Some(gid)) {
                        layer.group = None;
                    }
                }
            }
        }
        self.groups.retain(|g| !ended.iter().any(|e| e.0 == g.id));
        let ids: std::collections::HashSet<LayerId> = self.scene.layers().map(|(id, _)| id).collect();
        self.order.retain(|id| ids.contains(id));
    }

    fn rebuild(&mut self, t: f64) {
        let mut view = self.app.view();
        let mut built = HashMap::new();
        let before = self.scroll_fx(t);
        let near = |p: u64| self.scrolls.get(&p).map(|s| (s.s.at(t).0, s.s.view));
        expand(&mut view, 0, 0, &near, self.size, self.unit, &mut built);
        // Living type (D127): each text at the weight it has reached; layout measures it there.
        let pressed = self.press.and_then(|(p, _, shown)| shown.then_some(p));
        let mut seen = std::collections::HashSet::new();
        weigh(&mut view, 0, 0, false, &mut Weigh { t, pressed, weights: &mut self.weights, seen: &mut seen });
        self.weights.retain(|p, _| seen.contains(p));
        let frames =
            layout::layout_with(&view, Rect::new(0.0, 0.0, self.size[0], self.size[1]), self.unit, &mut self.texts);
        let default = if self.scene.mode == Mode::Minimal { Spring::QUICK } else { Spring::SMOOTH };
        let mut items = vec![];
        let pressed = self.press.and_then(|(p, _, shown)| shown.then_some(p));
        let mut cx = Flat { frames: &frames, i: 0, unit: self.unit, out: &mut items, pressed, dragged: self.dragging };
        let root = Ctx {
            parent: 0,
            x: Xform { s: 1.0, t: [0.0; 2] },
            opacity: 1.0,
            spring: default,
            under: None,
            list: None,
            inert: false,
            morph: None,
        };
        flatten(&view, 0, root, &[], &mut cx);
        // Scrolling views: kept by path (new ones start at their start), their frames moved like layers.
        let old: std::collections::HashSet<u64> = self.scrolls.keys().copied().collect();
        let mut order = vec![];
        for it in &items {
            let Some((axis, max, len)) = it.scroll else { continue };
            let target = [it.centre[0], it.centre[1], it.size[0], it.size[1], 1.0, it.scale];
            let s = self.scrolls.entry(it.path).or_insert_with(|| Scrolling {
                s: Scroller::default(),
                axis,
                frame: target.map(Value::new),
                outer: None,
                lazy: None,
            });
            for (v, &x) in s.frame.iter_mut().zip(&target) {
                if v.target() != x {
                    v.retarget(x, it.spring, t);
                }
            }
            (s.axis, s.outer) = (axis, it.under);
            s.s.bounds(max, len, t);
            s.lazy = built.get(&it.path).copied();
            order.push(it.path);
        }
        self.scrolls.retain(|p, _| order.contains(p));
        self.scroll_order = order;
        let fling = self.fling.take();
        // Rows a list builds or drops as it scrolls just come and go (the list was there already).
        let instant = |list: Option<u64>| list.is_some_and(|p| old.contains(&p));
        let mut seen = std::collections::HashSet::new();
        let mut order = vec![];
        let first = !self.built;
        self.built = true;
        let mode = self.scene.mode;
        // Subtrees arriving (D35): each new view under no other new one, with the layers of its subtree when they fade
        // in; more than one fade in as a group. New views under a group still fading in join it.
        let old_lines: HashMap<u64, Vec<u64>> = self.items.iter().map(|it| (it.path, it.line.clone())).collect();
        let fades =
            |it: &Item<A::Msg>| !first && it.spring.response > 0.0 && mode == Mode::Beautiful && !instant(it.list);
        let layers_of = |it: &Item<A::Msg>| {
            it.fill.map_or(0, |f| 1 + (f.elevation > 0.0) as usize)
                + it.label.is_some() as usize
                + it.pixels.is_some() as usize
        };
        let top_new = |it: &Item<A::Msg>| it.line.iter().copied().find(|p| !old_lines.contains_key(p));
        let mut arriving: HashMap<u64, LayerId> =
            self.groups.iter().filter(|g| !g.leaving && g.rest.is_none()).map(|g| (g.root, g.id)).collect();
        let mut sizes: HashMap<u64, usize> = HashMap::new();
        for it in items.iter().filter(|it| !old_lines.contains_key(&it.path) && fades(it)) {
            // A new view is on its own line, so it has a top new path (its own at least).
            *sizes.entry(top_new(it).unwrap_or(it.path)).or_default() += layers_of(it);
        }
        // Morphs (D122): where each marked view is on screen, the old ones and the ones of this build (centre and
        // size in pixels, with its scrolling view's offset).
        let marked = |list: &[Item<A::Msg>]| -> Vec<(u64, u64, [f32; 2], [f32; 2])> {
            let roots = list.iter().filter(|it| it.morph.is_some_and(|(_, root)| root == it.path));
            roots
                .filter_map(|it| {
                    let off = it.under.and_then(|p| before.get(&p)).map_or([0.0; 2], |o| o.0);
                    let c = [it.centre[0] + off[0], it.centre[1] + off[1]];
                    Some((it.morph?.0, it.path, c, [it.size[0] * it.scale, it.size[1] * it.scale]))
                })
                .collect()
        };
        let (was, is) = (marked(&self.items), marked(&items));
        let old_morph: HashMap<u64, (u64, u64)> =
            self.items.iter().filter_map(|it| Some((it.path, it.morph?))).collect();
        // From a view's own frame to the frame of the other view of its id: p -> to + (p - from) * k.
        let carry = |(id, root): (u64, u64),
                     own: &[(u64, u64, [f32; 2], [f32; 2])],
                     other: &[(u64, u64, [f32; 2], [f32; 2])]| {
            let (_, _, from, size) = own.iter().find(|m| m.1 == root)?;
            let (_, _, to, small) = other.iter().find(|m| m.0 == id && m.1 != root)?;
            let k = if size[0] > 0.0 { small[0] / size[0] } else { return None };
            // Only the larger of the two moves: the small one (the icon) stays what it is.
            (k.is_finite() && k > 0.0 && k < 1.0).then_some((*from, *to, k))
        };
        // A thing that holds glass is carried as one picture (its group): glass that moved by itself would be made
        // anew in every frame, its backdrop blurred again.
        let glassy = |list: &[Item<A::Msg>]| -> std::collections::HashSet<u64> {
            let glass = list.iter().filter(|it| it.fill.is_some_and(|f| f.glass.is_some()));
            glass.filter_map(|it| Some(it.morph?.1)).collect()
        };
        let (glass_was, glass_is) = (glassy(&self.items), glassy(&items));
        // A scrolling view new with the thing it is in: its frame (the clip of its rows) grows with it.
        for it in items.iter().filter(|it| it.scroll.is_some() && !old.contains(&it.path)) {
            let alone = |m: &(u64, u64)| fades(it) && !old_lines.contains_key(&m.1) && !glass_is.contains(&m.1);
            let grows = it.morph.filter(alone).and_then(|m| carry(m, &is, &was));
            let (Some((from, to, k)), Some(s)) = (grows, self.scrolls.get_mut(&it.path)) else { continue };
            let start = [to[0] + (it.centre[0] - from[0]) * k, to[1] + (it.centre[1] - from[1]) * k, it.scale * k];
            for (i, x) in [(0, start[0]), (1, start[1]), (5, start[2])] {
                if let Some(v) = s.frame.get_mut(i) {
                    let end = v.target();
                    *v = Value::new(x);
                    v.retarget(end, it.spring, t);
                }
            }
        }
        let mut grouped = std::collections::HashSet::new();
        let shade = self.app.shade().clamp(0.0, 1.0);
        // A lifted view's layers go over all others (under what is leaving).
        let mut top = vec![];
        for it in &items {
            let flung = fling.filter(|f| it.line.contains(&f.0));
            let lifted = self.lifted.is_some_and(|p| it.line.contains(&p));
            let order = if lifted { &mut top } else { &mut order };
            let mut want: Vec<(Role, Paint, [f32; 2], [f32; 2])> = vec![];
            if let Some(f) = it.fill {
                if f.elevation > 0.0 {
                    let blur = f.elevation * self.unit;
                    let shadow = Paint::Shadow { radius: f.radius * self.unit, blur };
                    // Cast away from the scene's one light (D121), the light the glass rims show.
                    want.push((Role::Shadow, shadow, drop(self.scene.light, blur), it.size));
                }
                let card = match f.glass {
                    Some([blur, bend]) => Paint::Glass {
                        radius: f.radius * self.unit,
                        tint: f.color,
                        blur: blur * self.unit,
                        bend: bend * self.unit,
                    },
                    None if f.wash => Paint::Wash { color: f.color },
                    None => Paint::Card { color: f.color, radius: f.radius * self.unit, elevation: 0.0 },
                };
                want.push((Role::Fill, card, [0.0; 2], it.size));
            }
            if let Some(p) = &it.pixels {
                want.push((Role::Pixels, Paint::Pixels(p.clone()), [0.0; 2], it.size));
            }
            if let Some((lb, r)) = &it.label {
                let paint = Paint::Text {
                    text: lb.text.clone(),
                    font: lb.font.clone(),
                    size: lb.size * self.unit,
                    color: lb.color,
                    align: lb.align,
                };
                // Half a pixel of slack on the right: the same text never wraps differently in its own measured box.
                // The label box's centre relative to the view's centre, unscaled.
                let off = [r.x + (r.w + 0.5) * 0.5, r.y + r.h * 0.5];
                want.push((Role::Label, paint, off, [r.w + 0.5, r.h]));
            }
            for (role, paint, off, size) in want {
                let key = (it.path, role);
                seen.insert(key);
                // The label's offset scales with the view; the shadow's drop does not.
                let k = if role == Role::Label { it.scale } else { 1.0 };
                let centre = [it.centre[0] + off[0] * k, it.centre[1] + off[1] * k];
                let opacity = if role == Role::Shadow { it.opacity * shade } else { it.opacity };
                let target = [centre[0], centre[1], size[0], size[1], opacity, it.scale];
                match self.live.get_mut(&key) {
                    Some(l) => {
                        // Moved by something else now (a finger pushing it): it is here, solid.
                        if l.v[5].target() != target[5] {
                            l.grow = None;
                        }
                        for (v, &x) in l.v.iter_mut().zip(&target) {
                            if v.target() != x {
                                v.retarget(x, it.spring, t);
                            }
                        }
                        if let Some((_, vx, vy)) = flung {
                            l.v[0].kick(vx, t);
                            l.v[1].kick(vy, t);
                        }
                        if role == Role::Label {
                            self.scene.resize(l.id, size);
                        }
                        (l.under, l.list) = (it.under, it.list);
                        let old = self.scene.get(l.id).map(|x| x.paint().clone());
                        let recolour = old.as_ref().filter(|o| **o != paint).is_some_and(|o| {
                            color_of(o).is_some() && color_of(&paint).is_some_and(|now| with_color(o, now) == paint)
                        });
                        if recolour {
                            // Only its colour changed: the new paint is made ready in a hidden layer under it
                            // ([`Fresh`]); this layer shows the old one until then, and then fades out over it.
                            match self.fresh.get_mut(&key) {
                                Some(f) => {
                                    if self.scene.get(f.id).is_some_and(|x| *x.paint() != paint) {
                                        self.scene.set_paint(f.id, paint);
                                        f.age = 0;
                                    }
                                    f.spring = it.spring;
                                }
                                None => {
                                    let id = self.scene.add([0.0; 2], size, paint);
                                    if let Some(layer) = self.scene.place(id) {
                                        (layer.group, layer.opacity) = (l.group, 0.0);
                                    }
                                    let f = Fresh { id, spring: it.spring, age: 0, waiting: false };
                                    self.fresh.insert(key, f);
                                }
                            }
                        } else {
                            // The same paint as shown (a change taken back before it was ready), or more than
                            // the colour changed: nothing is in the making any more.
                            if let Some(f) = self.fresh.remove(&key) {
                                self.scene.remove(f.id);
                            }
                            self.scene.set_paint(l.id, paint);
                        }
                        if let Some(g) = l.group.filter(|g| grouped.insert(*g)) {
                            order.push(g);
                        }
                        if let Some(f) = self.fresh.get(&key) {
                            order.push(f.id);
                        }
                        order.push(l.id);
                        if let Some(g) = self.ghosts.get(&key) {
                            order.push(g.id);
                        }
                    }
                    None => {
                        let id = self.scene.add([centre[0] - size[0] * 0.5, centre[1] - size[1] * 0.5], size, paint);
                        let mut v = target.map(Value::new);
                        let new = !old_lines.contains_key(&it.path);
                        // The thing it opens from is there: it grows out of it (each layer from its place in
                        // the small frame), no group, since its layers move.
                        let grows = it
                            .morph
                            .filter(|m| new && fades(it) && !old_lines.contains_key(&m.1))
                            .and_then(|m| carry(m, &is, &was));
                        // With glass in it: as one picture, its group carried.
                        let carried =
                            grows.filter(|_| it.morph.is_some_and(|m| glass_is.contains(&m.1))).map(Carried::new);
                        let grows = grows.filter(|_| carried.is_none());
                        if let Some((from, to, k)) = grows {
                            let start =
                                [to[0] + (target[0] - from[0]) * k, to[1] + (target[1] - from[1]) * k, target[5] * k];
                            for (i, x) in [(0, start[0]), (1, start[1]), (5, start[2])] {
                                if let (Some(v), Some(&end)) = (v.get_mut(i), target.get(i)) {
                                    *v = Value::new(x);
                                    v.retarget(end, it.spring, t);
                                }
                            }
                        }
                        let grow = grows.map(|(_, _, k)| (k, target[5]));
                        let root = top_new(it)
                            .filter(|r| new && fades(it) && grows.is_none() && sizes.get(r).is_some_and(|&n| n > 1));
                        let joins = it.line.iter().find_map(|p| arriving.get(p)).copied().filter(|_| grows.is_none());
                        let group = joins.or_else(|| {
                            let root = root?;
                            let g = self.scene.add([0.0; 2], [1.0; 2], Paint::Group);
                            if let Some(layer) = self.scene.place(g) {
                                layer.opacity = 0.0;
                            }
                            let (to, spring) = (1.0, it.spring);
                            self.groups.push(Group {
                                id: g,
                                root,
                                fade: Value::new(0.0),
                                to,
                                spring,
                                stage: 0,
                                leaving: false,
                                rest: None,
                                waiting: false,
                                morph: carried,
                            });
                            arriving.insert(root, g);
                            Some(g)
                        });
                        if let Some(g) = group {
                            // Shown through its group only, at its own opacity.
                            if let Some(layer) = self.scene.place(id) {
                                layer.group = Some(g);
                            }
                            if grouped.insert(g) {
                                order.push(g);
                            }
                        } else if fades(it) && new && grows.is_none() {
                            // New views fade in (not on the first frame: the first screen is just there).
                            v[4] = Value::new(0.0);
                            v[4].retarget(target[4], it.spring, t);
                        }
                        self.live.insert(
                            key,
                            Live {
                                id,
                                v,
                                under: it.under,
                                list: it.list,
                                group,
                                kept: None,
                                shrink: None,
                                shrink_from: 1.0,
                                grow,
                            },
                        );
                        order.push(id);
                    }
                }
            }
        }
        order.extend(top);
        // Subtrees leaving fade out where they are, on top, then go: as a group (D35) when more than one layer goes
        // with the removed view under no other removed one.
        let now: std::collections::HashSet<u64> = items.iter().map(|it| it.path).collect();
        let top_gone = |p: u64| old_lines.get(&p).and_then(|line| line.iter().copied().find(|q| !now.contains(q)));
        // In the order they were drawn in (they stay over each other as they were).
        let mut gone: Vec<_> = self.live.keys().filter(|k| !seen.contains(k)).copied().collect();
        let rank: HashMap<LayerId, usize> = self.order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        gone.sort_by_key(|k| self.live.get(k).and_then(|l| rank.get(&l.id)).copied().unwrap_or(usize::MAX));
        let mut sizes: HashMap<u64, usize> = HashMap::new();
        for k in &gone {
            *sizes.entry(top_gone(k.0).unwrap_or(k.0)).or_default() += 1;
        }
        let mut leaving: HashMap<u64, LayerId> = HashMap::new();
        for k in gone {
            let Some(mut l) = self.live.remove(&k) else { continue };
            if let Some(g) = self.ghosts.remove(&k) {
                self.scene.remove(g.id);
            }
            if let Some(f) = self.fresh.remove(&k) {
                self.scene.remove(f.id);
            }
            // Where its scrolling view had it, if that view goes too.
            l.kept = l.under.filter(|p| !self.scrolls.contains_key(p)).and_then(|p| before.get(&p).copied());
            let list_stays = l.list.is_some_and(|p| self.scrolls.contains_key(&p));
            if mode != Mode::Beautiful || list_stays {
                self.scene.remove(l.id);
                continue;
            }
            // The thing it came from is still there: it shrinks back into it, from where it is now.
            let shrinks = old_morph.get(&k.0).filter(|m| !now.contains(&m.1)).and_then(|m| carry(*m, &was, &is));
            let carried =
                shrinks.filter(|_| old_morph.get(&k.0).is_some_and(|m| glass_was.contains(&m.1))).map(Carried::new);
            let shrinks = shrinks.filter(|_| carried.is_none());
            if let Some((from, to, s)) = shrinks {
                l.group = None;
                if let Some(layer) = self.scene.place(l.id) {
                    layer.group = None;
                }
                let [x, y, _, _, _, scale] = l.v.each_ref().map(|v| v.target());
                (l.shrink, l.shrink_from, l.grow) = (Some((from, to, s, scale)), l.v[4].at(t).0, None);
                let end = [(0, to[0] + (x - from[0]) * s), (1, to[1] + (y - from[1]) * s), (4, 0.0), (5, scale * s)];
                for (i, x) in end {
                    if let Some(v) = l.v.get_mut(i) {
                        v.retarget(x, default, t);
                    }
                }
                self.dying.push((k.1, l));
                continue;
            }
            let root = top_gone(k.0).unwrap_or(k.0);
            if sizes.get(&root).is_none_or(|&n| n < 2) {
                // Alone: fades on its own (out of any group it was arriving with).
                l.group = None;
                if let Some(layer) = self.scene.place(l.id) {
                    layer.group = None;
                }
                l.v[4].retarget(0.0, default, t);
                self.dying.push((k.1, l));
                continue;
            }
            let g = *leaving.entry(root).or_insert_with(|| {
                // Still arriving as a group from the same view: that group turns round.
                if let Some(g) = self.groups.iter_mut().find(|g| !g.leaving && g.root == root) {
                    // (It is live already: it fades out from where it is, at once.)
                    (g.leaving, g.to, g.stage) = (true, 0.0, 2);
                    g.morph = g.morph.or(carried);
                    g.fade.retarget(0.0, default, t);
                    return g.id;
                }
                let id = self.scene.add([0.0; 2], [1.0; 2], Paint::Group);
                if let Some(layer) = self.scene.place(id) {
                    layer.live = false;
                }
                let fade = Value::new(1.0);
                self.groups.push(Group {
                    id,
                    root,
                    fade,
                    to: 0.0,
                    spring: default,
                    stage: 0,
                    leaving: true,
                    rest: None,
                    waiting: false,
                    morph: carried,
                });
                id
            });
            // The group fades what left as it was when it left: its members stop where they are (one still moving,
            // let go from a press or mid-flight, would change the group's cache every frame and repaint it).
            for v in &mut l.v {
                v.set(v.at(t).0);
            }
            l.group = Some(g);
            if let Some(layer) = self.scene.place(l.id) {
                layer.group = Some(g);
            }
            self.dying.push((k.1, l));
        }
        for (_, l) in &self.dying {
            if let Some(g) = l.group.filter(|g| grouped.insert(*g)) {
                order.push(g);
            }
            order.push(l.id);
        }
        if order != self.order {
            self.scene.order(&order);
            self.order = order;
        }
        self.items = items;
    }
}

/// Position and scale from layout space to the screen: p -> p * s + t.
#[derive(Clone, Copy)]
struct Xform {
    s: f32,
    t: [f32; 2],
}

/// What a view inherits from its ancestors.
#[derive(Clone, Copy)]
struct Ctx {
    parent: u64,
    x: Xform,
    opacity: f32,
    spring: Spring,
    under: Option<u64>,
    list: Option<u64>,
    inert: bool,
    morph: Option<(u64, u64)>,
}

/// The flattening's input (frames in pre-order) and output.
struct Flat<'a, M> {
    frames: &'a [Rect],
    i: usize,
    unit: f32,
    out: &'a mut Vec<Item<M>>,
    /// The view a finger presses (path).
    pressed: Option<u64>,
    /// The view a finger drags (path): it and what it holds take no spring.
    dragged: Option<u64>,
}

fn path_of<M>(v: &View<M>, sibling: usize, parent: u64) -> u64 {
    // Unkeyed views are known by their place among their siblings.
    mix(parent, v.key.unwrap_or(sibling as u64 | 1 << 63))
}

/// Builds the rows of every lazy list near what it shows (`near`: a list's scroll position and viewport length,
/// if it is known; else it is at its start and as long as the screen). The rows not built are room in the padding,
/// so the list is as long as all of them. `built` gets each list's rows [first, end) and row length in pixels.
fn expand<M>(
    v: &mut View<M>,
    sibling: usize,
    parent: u64,
    near: &dyn Fn(u64) -> Option<(f32, f32)>,
    screen: [f32; 2],
    unit: f32,
    built: &mut HashMap<u64, (usize, f32, usize, usize)>,
) {
    let path = path_of(v, sibling, parent);
    if let Some(lz) = &v.lazy {
        let a = (v.axis == Axis::Column) as usize;
        let ext = lz.extent * unit;
        let (pos, view) = near(path).unwrap_or((0.0, along(screen, a)));
        let over = view * 0.5;
        let first = (((pos - over) / ext).floor().max(0.0) as usize).min(lz.count);
        let end = (((pos + view + over) / ext).ceil().max(0.0) as usize).min(lz.count).max(first);
        let len = Size::Fixed(lz.extent - v.spacing);
        v.children = (first..end)
            .map(|i| {
                let mut r = (lz.row)(i);
                r.key = r.key.or(Some(i as u64));
                if a == 1 {
                    r.height = len
                } else {
                    r.width = len
                }
                r
            })
            .collect();
        let (lead, trail) = padding_mut(&mut v.padding, a);
        *lead += first as f32 * lz.extent;
        *trail += (lz.count - end) as f32 * lz.extent;
        built.insert(path, (lz.count, ext, first, end));
    }
    for (n, k) in v.children.iter_mut().enumerate() {
        expand(k, n, path, near, screen, unit, built);
    }
}

/// Weights move in steps of this much (of 100 to 900): no eye sees one, and the glyphs of a step are kept.
const WEIGHT_STEP: f32 = 2.0;
/// How a weight moves: quick, no bounce (text that swings past its weight reads as a flicker).
const WEIGHT_SPRING: Spring = Spring { response: 0.22, damping: 1.0 };

struct Weigh<'a> {
    t: f64,
    pressed: Option<u64>,
    weights: &'a mut HashMap<u64, Value>,
    seen: &'a mut std::collections::HashSet<u64>,
}

/// Living type (D127): gives every text view with a weight (or one that firms up) its font at the weight it has
/// reached on the way to the one it should have, `held`: inside the control that shows pressed.
fn weigh<M>(v: &mut View<M>, sibling: usize, parent: u64, held: bool, w: &mut Weigh) {
    let path = path_of(v, sibling, parent);
    let held = held || w.pressed == Some(path);
    // Sizes picked for the screen: large text in the font's cut for large text (its optical size axis counts
    // in the units text sizes are given in, as on the web).
    if let Some(l) = &mut v.label
        && l.font.0.axes().iter().any(|a| &a.tag == b"opsz")
    {
        l.font = l.font.with(&[(*b"opsz", l.size)]);
    }
    if let Some(l) = &mut v.label
        && (l.weight.is_some() || l.firm != 0.0)
        && let Some(own) = l.font.0.value(b"wght")
    {
        let want = l.weight.unwrap_or(own) + if held { l.firm } else { 0.0 };
        if want.is_finite() {
            w.seen.insert(path);
            let value = w.weights.entry(path).or_insert_with(|| Value::new(want));
            if value.target() != want {
                value.retarget(want, WEIGHT_SPRING, w.t);
            }
            // Arrived once no further step can show (the spring has no overshoot): its long tail would keep
            // frames asked for that change nothing on screen.
            if !value.settled(w.t) && (value.at(w.t).0 - want).abs() < WEIGHT_STEP * 0.5 {
                value.set(want);
            }
            let now = if value.settled(w.t) { want } else { (value.at(w.t).0 / WEIGHT_STEP).round() * WEIGHT_STEP };
            if now != own {
                l.font = l.font.with(&[(*b"wght", now)]);
            }
        }
    }
    for (n, k) in v.children.iter_mut().enumerate() {
        weigh(k, n, path, held, w);
    }
}

fn flatten<M: Clone>(v: &View<M>, sibling: usize, cx: Ctx, line: &[u64], fl: &mut Flat<M>) {
    // `layout` made one frame per view, in this same order.
    let (unit, f) = (fl.unit, fl.frames.get(fl.i).copied().unwrap_or_default());
    fl.i += 1;
    let path = path_of(v, sibling, cx.parent);
    let x = cx.x;
    // Pressed, it sinks in quickly (what it holds with it); let go, it springs back as the tree's spring says.
    let press = if fl.pressed == Some(path) { pressed_scale(f.w, f.h, unit) } else { 1.0 };
    let spring = if fl.dragged == Some(path) {
        Spring::NONE
    } else {
        v.spring.unwrap_or(if press < 1.0 { Spring::QUICK } else { cx.spring })
    };
    let opacity = cx.opacity * v.opacity;
    // Its centre in layout, and where its offset puts it (the offset moves what it holds with it).
    let c0 = [f.x + f.w * 0.5, f.y + f.h * 0.5];
    let c = [c0[0] + v.offset[0] * unit, c0[1] + v.offset[1] * unit];
    let centre = [c[0] * x.s + x.t[0], c[1] * x.s + x.t[1]];
    let scale = x.s * v.scale * press;
    let mut line = line.to_vec();
    line.push(path);
    // The label sits in the content box: offset from the view's centre, in unscaled pixels.
    let label = v.label.clone().map(|lb| {
        let [l, t, r, b] = v.padding.map(|p| p * unit);
        let cw = (f.w - l - r).max(0.0);
        let ch = (f.h - t - b).max(0.0);
        (lb, Rect::new(l - f.w * 0.5, t - f.h * 0.5, cw, ch))
    });
    let morph = v.morph.map(|m| (m, path)).or(cx.morph);
    let me = fl.out.len();
    fl.out.push(Item {
        path,
        key: v.key,
        centre,
        size: [f.w, f.h],
        scale,
        opacity,
        spring,
        fill: v.fill,
        label,
        pixels: v.pixels.clone(),
        on_tap: v.on_tap.clone(),
        on_hold: v.on_hold.clone(),
        on_drag: v.on_drag.clone(),
        inert: cx.inert || v.disabled,
        morph,
        line: line.clone(),
        under: cx.under,
        list: cx.list,
        scroll: None,
    });
    // Children move with its offset and scale around its centre: p -> (c + (p - c0) * k) * s + t.
    let k = v.scale * press;
    let scrolls = v.scroll && v.axis != Axis::Stack;
    let child = Ctx {
        parent: path,
        x: Xform { s: x.s * k, t: [(c[0] - c0[0] * k) * x.s + x.t[0], (c[1] - c0[1] * k) * x.s + x.t[1]] },
        opacity,
        spring,
        under: if scrolls { Some(path) } else { cx.under },
        list: if v.lazy.is_some() { Some(path) } else { cx.list },
        inert: cx.inert || v.disabled,
        morph,
    };
    // A scrolling view's content ends after its last child and its own padding.
    let a = (v.axis == Axis::Column) as usize;
    let (start, len) = if a == 1 { (f.y, f.h) } else { (f.x, f.w) };
    let (lead, trail) = padding(v.padding, a);
    let mut end = start + lead * unit;
    for (n, ch) in v.children.iter().enumerate() {
        let r = fl.frames.get(fl.i).copied().unwrap_or_default();
        end = end.max(if a == 1 { r.y + r.h } else { r.x + r.w });
        flatten(ch, n, child, &line, fl);
    }
    if scrolls {
        let content = end + trail * unit - start;
        if let Some(it) = fl.out.get_mut(me) {
            it.scroll = Some((a, content - len, len));
        }
    }
}

/// A pair's value along axis `a` (0 across, 1 down).
fn along(v: [f32; 2], a: usize) -> f32 {
    let [x, y] = v;
    if a == 1 { y } else { x }
}

/// [`along`], to change it.
fn along_mut(v: &mut [f32; 2], a: usize) -> &mut f32 {
    let [x, y] = v;
    if a == 1 { y } else { x }
}

/// Padding `[left, top, right, bottom]` before and after along axis `a`.
fn padding(p: [f32; 4], a: usize) -> (f32, f32) {
    let [l, t, r, b] = p;
    if a == 1 { (t, b) } else { (l, r) }
}

/// [`padding`], to change it.
fn padding_mut(p: &mut [f32; 4], a: usize) -> (&mut f32, &mut f32) {
    let [l, t, r, b] = p;
    if a == 1 { (t, b) } else { (l, r) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::FontRef;

    const MS: u64 = 1_000_000;

    fn inter() -> FontRef {
        FontRef::new(text::Font::new(include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf").to_vec()).unwrap())
    }

    /// A list of cards; tapping one opens it (bigger), dragging one moves it while the finger is down.
    struct Cards {
        font: FontRef,
        names: Vec<&'static str>,
        open: Option<usize>,
        drag: Option<(usize, f32, f32)>,
        taps: u32,
        /// The dragged card asks for no spring itself (else it relies on the toolkit's rule for dragged views).
        own_spring: bool,
    }

    #[derive(Clone, Debug)]
    enum Msg {
        Tap(usize),
        Drag(usize, Drag),
    }

    impl App for Cards {
        type Msg = Msg;
        fn update(&mut self, m: Msg) {
            match m {
                Msg::Tap(i) => {
                    self.taps += 1;
                    self.open = if self.open == Some(i) { None } else { Some(i) };
                }
                Msg::Drag(i, d) => self.drag = if d.phase == Phase::End { None } else { Some((i, d.dx, d.dy)) },
            }
        }
        fn view(&self) -> View<Msg> {
            let cards = self.names.iter().enumerate().map(|(i, n)| {
                let h = if self.open == Some(i) { 120.0 } else { 40.0 };
                let mut v = column(vec![text(*n, &self.font, 14.0)])
                    .padding(8.0)
                    .height(Size::Fixed(h))
                    .fill([0.2, 0.3, 0.9, 1.0], 12.0, 4.0)
                    .key(i as u64 + 1)
                    .on_tap(Msg::Tap(i))
                    .on_drag(move |d| Msg::Drag(i, d));
                if let Some((j, dx, dy)) = self.drag
                    && j == i
                {
                    // Under the finger: follows it, with no spring.
                    v = v.scale(1.05).offset(dx, dy);
                    if self.own_spring {
                        v = v.spring(Spring::NONE);
                    }
                }
                v
            });
            column(cards.collect()).padding(10.0).spacing(10.0)
        }
    }

    fn ui() -> Ui<Cards> {
        let app = Cards {
            font: inter(),
            names: vec!["Phone", "Messages", "Camera"],
            open: None,
            drag: None,
            taps: 0,
            own_spring: true,
        };
        Ui::new(app, [360.0, 640.0], 1.0, Mode::Beautiful)
    }

    fn finger(x: f32, y: f32) -> Vec<input::Point> {
        vec![input::Point { id: 1, x, y, pressure: 1.0 }]
    }

    #[test]
    fn the_first_frame_makes_a_shadow_card_and_label_per_view() {
        let mut u = ui();
        // Drawn once, then nothing to draw until something changes.
        assert!(u.frame(0));
        assert!(!u.frame(MS));
        // 3 cards x (shadow, card, label), back to front in tree order.
        assert_eq!(u.scene.layers().count(), 9);
        let kinds: Vec<_> = u
            .scene
            .layers()
            .map(|(_, l)| match l.paint() {
                Paint::Shadow { .. } => 's',
                Paint::Card { .. } => 'c',
                Paint::Wash { .. } => 'w',
                Paint::Glass { .. } => 'l',
                Paint::Text { .. } => 't',
                Paint::Backdrop { .. } | Paint::Sky(_) => 'b',
                Paint::Group => 'g',
                Paint::Pixels(_) => 'p',
            })
            .collect();
        assert_eq!(kinds.iter().collect::<String>(), "sctsctsct");
        let card = u.scene.layers().nth(1).unwrap().1;
        assert_eq!((card.at, card.size), ([10.0, 10.0], [340.0, 40.0]));
        let label = u.scene.layers().nth(2).unwrap().1;
        assert_eq!(label.at, [18.0, 18.0]);
    }

    #[test]
    fn a_tap_changes_the_state_and_only_what_changed_moves() {
        let mut u = ui();
        u.frame(0);
        let versions: Vec<u64> = u.scene.layers().map(|(_, l)| l.version()).collect();
        // Tap "Messages" (y 60..100).
        u.touch(10 * MS, &finger(100.0, 80.0));
        u.touch(60 * MS, &[]);
        assert_eq!(u.app.taps, 1);
        assert_eq!(u.app.open, Some(1));
        // The frame after the tap starts the springs; later ones move along them.
        assert!(u.frame(70 * MS), "springs moving");
        u.frame(150 * MS);
        // Mid-way: the opened card grows, the one below moves down; the first card is untouched.
        let ls: Vec<_> = u.scene.layers().map(|(_, l)| l.clone()).collect();
        assert_eq!(ls[1].at, [10.0, 10.0]);
        assert_eq!(ls[1].version(), versions[1]);
        assert!(ls[4].size[1] > 40.0 && ls[4].size[1] < 120.0, "{:?}", ls[4].size);
        assert!(ls[7].at[1] > 110.0 && ls[7].at[1] < 190.0);
        // Labels keep their paint (only moved).
        assert_eq!(ls[8].version(), versions[8]);
        // Settled.
        // The settling frame is drawn; the one after it is not.
        assert!(u.frame(3000 * MS));
        assert!(!u.frame(3010 * MS));
        let ls: Vec<_> = u.scene.layers().map(|(_, l)| l.clone()).collect();
        assert_eq!(ls[4].size, [340.0, 120.0]);
        assert!((ls[7].at[1] - 190.0).abs() < 0.05, "{:?}", ls[7].at);
    }

    #[test]
    fn a_dragged_view_follows_the_finger_exactly_without_asking_and_springs_once_let_go() {
        let mut u = ui();
        u.app.own_spring = false;
        u.frame(0);
        u.touch(0, &finger(100.0, 30.0));
        for i in 1..=10u64 {
            u.touch(i * 8 * MS, &finger(100.0 + i as f32 * 8.0, 30.0));
        }
        // The frame right after the moves: under the finger already, not on its way there.
        u.frame(90 * MS);
        let card = u.scene.layers().nth(7).unwrap().1;
        assert_eq!((card.at, card.scale), ([90.0, 10.0], 1.05));
        // Let go: back to its place on the tree's spring, not in one jump.
        u.touch(96 * MS, &[]);
        u.frame(96 * MS);
        u.frame(112 * MS);
        let x = u.scene.layers().map(|(_, l)| l).find(|l| matches!(l.paint(), Paint::Card { .. }) && l.at[1] == 10.0);
        assert!(x.is_some_and(|l| l.at[0] > 10.5), "springs back: {:?}", x.map(|l| l.at));
    }

    #[test]
    fn a_drag_follows_the_finger_and_a_release_hands_over_its_velocity() {
        let mut u = ui();
        u.frame(0);
        u.touch(0, &finger(100.0, 30.0));
        for i in 1..=10u64 {
            u.touch(i * 8 * MS, &finger(100.0 + i as f32 * 8.0, 30.0));
        }
        assert_eq!(u.app.drag.map(|d| d.0), Some(0));
        assert_eq!(u.app.taps, 0);
        // Under the finger at once (spring NONE): moved by the drag, scaled up.
        u.frame(90 * MS);
        // Lifted: drawn over the other cards (its shadow, card and label last), while dragged and until at rest.
        let card = u.scene.layers().nth(7).unwrap().1;
        assert_eq!((card.at, card.scale), ([90.0, 10.0], 1.05));
        assert_eq!(u.scene.layers().nth(1).unwrap().1.at, [10.0, 60.0], "the next card is first now");
        // Its label goes with it (at rest at x 18, 8 px into the card): the offset moves what it holds.
        let label = u.scene.layers().nth(8).unwrap().1;
        let (lc, cc) = (label.at[0] + label.size[0] * 0.5, card.at[0] + card.size[0] * 0.5);
        let rest = (18.0 + label.size[0] * 0.5) - 180.0;
        assert!((lc - cc - rest * 1.05).abs() < 0.01, "label centre {lc}, card centre {cc}");
        let first = |u: &Ui<Cards>| u.scene.layers().map(|(_, l)| l.clone()).collect::<Vec<_>>();
        u.touch(96 * MS, &[]);
        assert_eq!(u.app.drag, None);
        // Released moving right at 1000 px/s: the card's spring starts with that velocity, so it swings on to the
        // right before coming back to its place.
        u.frame(96 * MS);
        // The dragged card: the one on the first row.
        let x = |u: &Ui<Cards>| {
            let card = |l: &&render::Layer| matches!(l.paint(), Paint::Card { .. }) && l.at[1] == 10.0;
            u.scene.layers().map(|(_, l)| l).find(card).unwrap().at[0]
        };
        let mut max = 0.0f32;
        for i in 0..40 {
            u.frame(96 * MS + i * 8 * MS);
            max = max.max(x(&u));
        }
        assert!(max > 100.0, "swung to {max}");
        assert_eq!(first(&u)[7].at[0], x(&u), "still lifted while it swings back");
        u.frame(5000 * MS);
        u.frame(5010 * MS);
        assert!((x(&u) - 10.0).abs() < 0.05);
        assert_eq!(first(&u)[1].at, [10.0, 10.0], "at rest: back in its place in the order");
    }

    #[test]
    fn removed_views_fade_out_and_new_ones_fade_in_as_one_group_layer() {
        let mut u = ui();
        u.frame(0);
        let group =
            |u: &Ui<Cards>| u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Group)).map(|(_, l)| l.clone());
        u.app.names.remove(0);
        u.send(Msg::Tap(5));
        u.frame(10 * MS);
        // Keys are index + 1 here: keys 1 and 2 stay (their labels repainted), key 3's three layers leave in a group
        // (D35), on top: this frame they still show on their own while its cache is painted, from the next one only
        // through it.
        assert_eq!(u.scene.layers().count(), 10);
        let g = group(&u).unwrap();
        assert!(!g.live && g.opacity == 1.0);
        let gid = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Group)).unwrap().0;
        let members: Vec<_> = u.scene.members(gid).map(|(_, l)| l.opacity).collect();
        assert_eq!(members, [1.0; 3]);
        assert_eq!(u.scene.layers().nth(6).unwrap().0, gid, "the group sits under its members, over the rest");
        u.frame(26 * MS);
        assert!(group(&u).unwrap().live);
        u.frame(100 * MS);
        let g = group(&u).unwrap();
        assert!(g.opacity < 1.0 && g.opacity > 0.0, "fading out: {}", g.opacity);
        assert!(u.scene.members(gid).all(|(_, l)| l.opacity == 1.0), "members stay as they are");
        // Its box holds them on screen: the card and its shadow below it.
        let card = u.scene.members(gid).map(|(_, l)| l.shown(Mode::Beautiful)).reduce(|a, b| a.union(&b)).unwrap();
        let card = card.intersect(&Rect::new(0.0, 0.0, 360.0, 640.0));
        assert!(card.h > 40.0);
        assert!(Rect::new(g.at[0], g.at[1], g.size[0], g.size[1]).contains(&card));
        assert!(u.frame(200 * MS));
        u.frame(3000 * MS);
        assert_eq!(u.scene.layers().count(), 6);
        u.app.names.push("Store");
        u.send(Msg::Tap(5));
        u.frame(3010 * MS);
        // Arriving: made at their own opacity, shown only through the group, which stays at 0 for one more frame
        // (its cache is painted then, a frame ahead).
        assert_eq!(u.scene.layers().count(), 10);
        let g = group(&u).unwrap();
        assert!(g.live && g.opacity == 0.0);
        assert_eq!(u.scene.layers().last().unwrap().1.opacity, 1.0);
        u.frame(3026 * MS);
        assert_eq!(group(&u).unwrap().opacity, 0.0);
        u.frame(3100 * MS);
        let o = group(&u).unwrap().opacity;
        assert!(o > 0.0 && o < 1.0, "fading in: {o}");
        // Faded in, the group stays whole while nothing in it changes: composed as one layer, recorded as its
        // members (it shows their pixels).
        u.frame(6000 * MS);
        u.frame(6016 * MS);
        let g = group(&u).unwrap();
        assert!(g.live && g.opacity == 1.0);
        let gid = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Group)).unwrap().0;
        let rest = u.scene.record();
        assert!(rest.iter().all(|d| d.id != gid) && u.scene.members(gid).all(|(m, _)| rest.iter().any(|d| d.id == m)));
        // A change inside splits it into its members: only what changed is damaged.
        u.app.names[2] = "Shop";
        u.send(Msg::Tap(5));
        u.frame(6032 * MS);
        assert!(group(&u).is_none());
        assert_eq!(u.scene.layers().count(), 9);
        assert!(u.scene.layers().all(|(_, l)| l.group.is_none() && l.opacity == 1.0));
        let dmg = render::damage(&rest, &u.scene.record(), Rect::new(0.0, 0.0, 360.0, 640.0));
        let label = u.scene.layers().last().unwrap().1.bounds();
        assert!(dmg.len() == 1 && dmg[0].contains(&label.inner()) && dmg[0].area() < label.area() * 2.0, "{dmg:?}");
    }

    #[test]
    fn shadows_move_away_from_the_light_without_a_new_layout() {
        let mut u = ui();
        u.frame(0);
        u.frame(3000 * MS);
        let shadow = |u: &Ui<Cards>| {
            let (_, l) = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Shadow { .. })).unwrap();
            (l.at, l.paint().clone())
        };
        let (at, paint) = shadow(&u);
        let Paint::Shadow { blur, .. } = paint else { unreachable!() };
        // Light from straight above, then from the right: the shadow goes left by as much as it dropped.
        u.set_light([0.0, -1.0]);
        u.frame(3016 * MS);
        u.frame(4000 * MS);
        let (above, _) = shadow(&u);
        // A new reading: the light glides there, a step each frame (a sensor measures more slowly than the
        // screen draws), and the frames keep coming until it is there.
        u.set_light([1.0, 0.0]);
        assert!(u.frame(4016 * MS), "a turn of the light is a frame to draw");
        let mid = u.scene.light;
        assert!(mid[0] > 0.0 && mid[0] < 0.9 && ((mid[0] * mid[0] + mid[1] * mid[1]).sqrt() - 1.0).abs() < 1e-3);
        assert!(u.frame(4032 * MS));
        u.frame(5000 * MS);
        u.frame(5016 * MS);
        assert!(!u.frame(5032 * MS), "there: nothing more to draw");
        let (right, _) = shadow(&u);
        let k = 0.6 * blur / -render::LIGHT[1];
        assert!((above[0] - at[0] + 0.45 * k).abs() < 0.01, "{at:?} -> {above:?}");
        assert!((right[0] - above[0] + k).abs() < 0.01 && (right[1] - above[1] + k).abs() < 0.01, "{right:?}");
        assert!(!u.dirty, "nothing was laid out again");
    }

    /// A button whose label is semibold while it is on, and firms up under the finger (D127).
    struct Living(bool, FontRef);
    impl App for Living {
        type Msg = ();
        fn update(&mut self, _: ()) {
            self.0 = !self.0;
        }
        fn view(&self) -> View<()> {
            let label = text("Wi-Fi", &self.1, 16.0).weight(if self.0 { 600.0 } else { 400.0 }).firm(80.0).key(3);
            let button = column(vec![label]).size(200.0, 60.0).fill([0.2, 0.2, 0.2, 1.0], 12.0, 0.0).on_tap(()).key(2);
            column(vec![button, text("Plain", &self.1, 30.0).key(4)]).padding(20.0).key(1)
        }
    }

    #[test]
    fn a_weight_moves_on_a_spring_and_a_label_firms_up_under_the_finger() {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/fonts/inter/InterVariable.ttf");
        let font = FontRef::new(text::Font::new(std::fs::read(p).unwrap()).unwrap());
        let mut u = Ui::new(Living(false, font), [360.0, 640.0], 1.0, Mode::Beautiful);
        let set = |u: &Ui<Living>, s: &str| {
            let found = u.scene.layers().find_map(|(_, l)| match l.paint() {
                Paint::Text { text, font, .. } if text == s => Some((font.0.value(b"wght").unwrap(), l.size[0])),
                _ => None,
            });
            found.unwrap()
        };
        u.frame(0);
        assert!((set(&u, "Wi-Fi").0 - 400.0).abs() < 0.1);
        assert!(!u.frame(16 * MS), "at rest nothing moves");
        // Large text is set in the font's cut for its size; text without a weight keeps the font's own.
        let plain = u.scene.layers().find_map(|(_, l)| match l.paint() {
            Paint::Text { text, font, .. } if text == "Plain" => Some(font.clone()),
            _ => None,
        });
        let plain = plain.unwrap();
        assert!(
            (plain.0.value(b"opsz").unwrap() - 30.0).abs() < 0.1
                && plain.0.value(b"wght").is_some_and(|w| (w - 400.0).abs() < 0.1)
        );
        // Switched on: the weight is on its way a frame later, and there within half a second.
        u.send(());
        u.frame(32 * MS);
        assert!(u.frame(80 * MS), "frames keep coming while it moves");
        let mid = set(&u, "Wi-Fi").0;
        assert!(mid > 400.0 && mid < 600.0, "{mid}");
        // It rests as soon as no step is left to show, not at the end of the spring's long tail.
        u.frame(360 * MS);
        u.frame(376 * MS);
        assert!((set(&u, "Wi-Fi").0 - 600.0).abs() < 0.1);
        assert!(!u.frame(392 * MS), "and rests");
        // A finger on the button: its label firms up, and lets go again when the finger lifts off it.
        u.touch(1000 * MS, &finger(100.0, 50.0));
        u.frame(1000 * MS);
        u.frame(1400 * MS);
        u.frame(1416 * MS);
        assert!((set(&u, "Wi-Fi").0 - 680.0).abs() < 0.1);
        u.touch(1500 * MS, &finger(100.0, 400.0));
        u.touch(1516 * MS, &[]);
        u.frame(1520 * MS);
        u.frame(2200 * MS);
        u.frame(2216 * MS);
        assert!((set(&u, "Wi-Fi").0 - 600.0).abs() < 0.1);
        // A font that is not variable: weights ask nothing of it.
        let mut fixed = Ui::new(Living(true, inter()), [360.0, 640.0], 1.0, Mode::Beautiful);
        fixed.frame(0);
        assert!(!fixed.frame(16 * MS) && fixed.weights.is_empty());
    }

    /// A pane of glass that comes and goes (D121).
    /// A small icon; a tap opens the window it stands for (the same morph id), another tap closes it.
    struct Opens(bool, FontRef);
    impl App for Opens {
        type Msg = ();
        fn update(&mut self, _: ()) {
            self.0 = !self.0;
        }
        fn view(&self) -> View<()> {
            let icon = column(vec![]).size(60.0, 60.0).fill([0.2, 0.4, 0.9, 1.0], 14.0, 0.0).morph(7).key(2);
            let home = column(vec![icon]).padding_each(20.0, 500.0, 0.0, 0.0).key(1);
            let mut layers = vec![home];
            if self.0 {
                let rows = column(vec![text("Mail", &self.1, 30.0).key(4)]).scroll().grow(1.0).key(5);
                let window = column(vec![rows]).padding(20.0).fill([0.1, 0.1, 0.1, 1.0], 0.0, 0.0).morph(7).key(3);
                layers.push(window);
            }
            stack(layers).key(9)
        }
    }

    #[test]
    fn a_window_grows_out_of_its_icon_and_shrinks_back_into_it() {
        let mut u = Ui::new(Opens(false, inter()), [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        let fill = |u: &Ui<Opens>| {
            let dark = |l: &render::Layer| matches!(l.paint(), Paint::Card { color, .. } if color[0] < 0.15);
            u.scene.layers().find(|(_, l)| dark(l)).map(|(_, l)| (l.at, l.size, l.scale, l.opacity))
        };
        let centre = |(at, size, ..): ([f32; 2], [f32; 2], f32, f32)| [at[0] + size[0] * 0.5, at[1] + size[1] * 0.5];
        u.send(());
        u.frame(16 * MS);
        // It starts on the icon (centre 50, 530), at the icon's width (60 of 360), unseen; no group: it moves.
        let w = fill(&u).unwrap();
        assert!(!u.scene.layers().any(|(_, l)| matches!(l.paint(), Paint::Group)));
        assert!((centre(w)[0] - 50.0).abs() < 1.0 && (centre(w)[1] - 530.0).abs() < 1.0, "{w:?}");
        assert!((w.2 - 60.0 / 360.0).abs() < 0.01 && w.3 < 0.05, "{w:?}");
        // What scrolls inside it is cut off where the small window ends, not where the full one will.
        let clip = |u: &Ui<Opens>| {
            u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Text { .. })).and_then(|(_, l)| l.clip)
        };
        let c = clip(&u).unwrap();
        assert!(c.w < 60.0 && c.h < 110.0 && c.y > 470.0, "{c:?}");
        // On its way it is in between, and catchable: its layers are live.
        u.frame(120 * MS);
        let mid = fill(&u).unwrap();
        assert!(mid.2 > 0.2 && mid.2 < 1.0 && centre(mid)[1] < 530.0 && centre(mid)[1] > 320.0, "{mid:?}");
        assert!(mid.2 < 0.44 || mid.3 == 1.0, "solid once it is a third of the way: {mid:?}");
        u.frame(2000 * MS);
        u.frame(2016 * MS);
        let open = fill(&u).unwrap();
        assert!(centre(open) == [180.0, 320.0] && open.2 == 1.0 && open.3 == 1.0, "{open:?}");
        assert_eq!(clip(&u), Some(Rect::new(20.0, 20.0, 320.0, 600.0)));
        assert!(!u.frame(2032 * MS));
        // Closed: it goes back into the icon, fading, and is gone when it is there.
        u.send(());
        u.frame(2100 * MS);
        u.frame(2200 * MS);
        let back = fill(&u).unwrap();
        let c = clip(&u).unwrap();
        assert!(c.w < 319.0 && c.w > 50.0 && c.y > 20.5, "the clip shrinks with it: {c:?}");
        assert!(u.leaving(), "what it shows is still needed");
        // Still solid at half its size: a page on its way, not a ghost over the home.
        assert!(back.2 < 1.0 && back.2 > 0.45 && back.3 == 1.0 && centre(back)[1] > 320.0, "{back:?}");
        u.frame(2700 * MS);
        if let Some(end) = fill(&u) {
            assert!((centre(end)[1] - 530.0).abs() < 4.0 && end.2 < 0.2, "{end:?}");
        }
        u.frame(5000 * MS);
        u.frame(5016 * MS);
        assert!(fill(&u).is_none());
        assert!(!u.leaving());
        // The icon itself never moves into the window, also when it leaves as the window comes.
        let icon = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Card { color, .. } if color[2] > 0.8));
        assert!(icon.is_some_and(|(_, l)| l.scale == 1.0 && l.size == [60.0, 60.0]));
        // In the plain look nothing moves: it is there, and then not.
        let mut plain = Ui::new(Opens(false, inter()), [360.0, 640.0], 1.0, Mode::Minimal);
        plain.frame(0);
        plain.send(());
        plain.frame(16 * MS);
        let w = plain.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Card { color, .. } if color[0] < 0.15));
        assert!(w.is_some_and(|(_, l)| l.scale == 1.0 && l.opacity == 1.0));
    }

    /// An icon and the page of glass panes it opens: one thing.
    struct Page(bool, FontRef);
    impl App for Page {
        type Msg = ();
        fn update(&mut self, _: ()) {
            self.0 = !self.0;
        }
        fn view(&self) -> View<()> {
            let icon = column(vec![]).size(60.0, 60.0).fill([0.2, 0.4, 0.9, 1.0], 14.0, 0.0).morph(7).key(2);
            let home = column(vec![icon]).padding_each(20.0, 500.0, 0.0, 0.0).key(1);
            let row = |k: u64| {
                column(vec![text("Wi-Fi", &self.1, 14.0).key(k + 1)])
                    .height(Size::Fixed(60.0))
                    .glass([1.0, 1.0, 1.0, 0.1], 20.0, 12.0, 8.0)
                    .key(k)
            };
            let page = column(vec![row(10), row(20)]).spacing(10.0).padding(20.0).cross(Cross::Stretch).morph(7).key(3);
            stack(if self.0 { vec![home, page] } else { vec![home] }).key(9)
        }
    }

    #[test]
    fn a_page_with_glass_is_carried_out_of_its_icon_as_one_picture() {
        let mut u = Ui::new(Page(false, inter()), [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        u.send(());
        let group = |u: &Ui<Page>| {
            let g = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Group));
            g.map(|(id, l)| (l.at, l.size, l.scale, l.opacity, l.live, u.scene.version_of(id, l)))
        };
        u.frame(10 * MS);
        // Its picture is painted where the page will be; then it shows, small and on the icon (the page is 360
        // wide and centred on 180, 320; the icon 60 wide at 50, 530).
        let painted = group(&u).unwrap();
        u.frame(26 * MS);
        u.frame(42 * MS);
        let first = group(&u).unwrap();
        let centre = |g: &([f32; 2], [f32; 2], f32, f32, bool, u64)| [g.0[0] + g.1[0] * 0.5, g.0[1] + g.1[1] * 0.5];
        assert!(first.4 && (first.2 - 60.0 / 360.0).abs() < 0.05 && first.3 < 0.15, "{first:?}");
        // Every point is on the line from the one point that stays (24, 572: the page's frame scaled onto the
        // icon's) to its own place, as far along as the picture's size says.
        let on_the_way = |g: &([f32; 2], [f32; 2], f32, f32, bool, u64)| {
            let (b, c) = (centre(&painted), centre(g));
            let want = [24.0 + (b[0] - 24.0) * g.2, 572.0 + (b[1] - 572.0) * g.2];
            (c[0] - want[0]).abs() < 0.5 && (c[1] - want[1]).abs() < 0.5
        };
        assert!(on_the_way(&first), "{first:?} {painted:?}");
        // On the way: larger, solid, and the same picture (nothing painted anew, no glass made).
        u.frame(150 * MS);
        let mid = group(&u).unwrap();
        assert!(mid.2 > first.2 + 0.1 && mid.2 < 1.0 && mid.3 > 0.9 && on_the_way(&mid), "{mid:?}");
        assert_eq!((mid.1, mid.5), (painted.1, painted.5), "one picture all the way");
        // There (its spring swings a little past: that is there too): the picture gives way to the panes
        // themselves at once, glass again, where they belong.
        let mut at = 150;
        while group(&u).is_some() && at < 1000 {
            at += 16;
            u.frame(at * MS);
        }
        assert!(at < 450, "the panes are glass when the picture has arrived, not when its spring rests: {at}");
        u.frame(3000 * MS);
        u.frame(3016 * MS);
        assert!(group(&u).is_none());
        let pane = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Glass { .. })).unwrap().1;
        assert!(pane.group.is_none() && pane.opacity == 1.0 && pane.at == [20.0, 20.0], "{:?}", pane.at);
        // Closed: carried back into the icon as one picture, and gone.
        u.send(());
        u.frame(3100 * MS);
        u.frame(3116 * MS);
        u.frame(3132 * MS);
        u.frame(3250 * MS);
        let back = group(&u).unwrap();
        assert!(back.2 < 1.0 && centre(&back)[1] > centre(&painted)[1], "{back:?}");
        u.frame(6000 * MS);
        u.frame(6016 * MS);
        assert!(group(&u).is_none() && !u.leaving());
    }

    struct Pane(bool, FontRef);
    impl App for Pane {
        type Msg = ();
        fn update(&mut self, _: ()) {
            self.0 = !self.0;
        }
        fn view(&self) -> View<()> {
            let pane = column(vec![text("Today", &self.1, 14.0).key(3)])
                .size(200.0, 80.0)
                .glass([1.0, 1.0, 1.0, 0.1], 20.0, 12.0, 8.0)
                .key(2);
            column(if self.0 { vec![pane] } else { vec![] }).padding(20.0).key(1)
        }
    }

    #[test]
    fn glass_that_faded_in_is_glass_again_not_a_group_picture() {
        let mut u = Ui::new(Pane(false, inter()), [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        u.send(());
        u.frame(10 * MS);
        let group = |u: &Ui<Pane>| u.scene.layers().any(|(_, l)| matches!(l.paint(), Paint::Group));
        assert!(group(&u), "it fades in as a group (D35)");
        u.frame(26 * MS);
        u.frame(3000 * MS);
        u.frame(3016 * MS);
        // At rest a group would stay whole, but its picture shows glass as a card of its tint: it splits.
        assert!(!group(&u));
        let pane = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Glass { .. })).unwrap().1;
        assert!(pane.group.is_none() && pane.opacity == 1.0);
    }

    #[test]
    fn glass_is_back_when_the_fade_looks_done_not_when_its_spring_rests() {
        let mut u = Ui::new(Pane(false, inter()), [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        u.send(());
        let group = |u: &Ui<Pane>| u.scene.layers().any(|(_, l)| matches!(l.paint(), Paint::Group));
        let mut split = None;
        for i in 1..200u64 {
            u.frame(i * 16 * MS);
            if i > 1 && !group(&u) {
                split = Some(i * 16);
                break;
            }
        }
        // The spring takes over a second to rest; the eye sees the fade done long before.
        let at = split.expect("the group splits");
        assert!(at <= 700, "split after {at} ms");
        let pane = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Glass { .. })).unwrap().1;
        assert!(pane.group.is_none() && pane.opacity == 1.0, "no step in opacity at the split");
    }

    #[test]
    fn a_group_the_renderer_still_paints_ahead_waits_to_fade() {
        let mut u = ui();
        u.frame(0);
        u.app.names.remove(0);
        u.send(Msg::Tap(5));
        u.frame(10 * MS);
        let gid = u.scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Group)).unwrap().0;
        let shown = |u: &Ui<Cards>| u.scene.get(gid).map(|l| (l.live, l.opacity));
        // The renderer reports it not ready (D36): it stays hidden, its members showing on their own, frames coming.
        for i in 1..=5 {
            u.waiting(&[gid]);
            assert!(u.frame((10 + 16 * i) * MS));
            assert_eq!(shown(&u), Some((false, 1.0)));
        }
        // Ready: it goes live and fades from then.
        u.waiting(&[]);
        u.frame(106 * MS);
        assert_eq!(shown(&u), Some((true, 1.0)));
        u.frame(200 * MS);
        assert!(shown(&u).unwrap().1 < 1.0);
    }

    /// A card and its text in colours of the app's state.
    struct Swatch {
        font: FontRef,
        fill: [f32; 4],
        ink: [f32; 4],
    }

    impl App for Swatch {
        type Msg = ();
        fn update(&mut self, _: ()) {}
        fn view(&self) -> View<()> {
            column(vec![text("Colour", &self.font, 16.0).color(self.ink)])
                .padding(12.0)
                .fill(self.fill, 12.0, 4.0)
                .key(1)
        }
    }

    #[test]
    fn a_colour_change_is_painted_ahead_then_the_old_paint_fades_out_over_the_new() {
        let (blue, red, green) = ([0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]);
        let (white, black) = ([1.0; 4], [0.0, 0.0, 0.0, 1.0]);
        let mut u = Ui::new(Swatch { font: inter(), fill: blue, ink: white }, [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        assert_eq!(u.scene.layers().count(), 3, "shadow, card, label");
        let color = |l: &render::Layer| color_of(l.paint()).unwrap();
        let layers = |u: &Ui<Swatch>| u.scene.layers().map(|(id, l)| (id, l.clone())).collect::<Vec<_>>();
        let was = layers(&u);
        u.with(|a| (a.fill, a.ink) = (red, black));
        assert!(u.frame(10 * MS));
        // The new paints are hidden layers right under the old ones, which show as before and are not repainted.
        let ls = layers(&u);
        assert_eq!(ls.len(), 5);
        let look = |l: &render::Layer| (color(l), l.opacity);
        assert_eq!((look(&ls[1].1), look(&ls[2].1)), ((red, 0.0), (blue, 1.0)));
        assert_eq!((look(&ls[3].1), look(&ls[4].1)), ((black, 0.0), (white, 1.0)));
        assert_eq!((ls[1].1.at, ls[1].1.size), (ls[2].1.at, ls[2].1.size));
        assert_eq!((ls[2].0, ls[2].1.version()), (was[1].0, was[1].1.version()), "the old card is as it was");
        // While the renderer has one of them still to paint, nothing changes, and the frames keep coming.
        u.waiting(&[ls[3].0]);
        assert!(u.frame(20 * MS));
        assert_eq!(
            layers(&u).iter().skip(1).map(|(_, l)| look(l)).collect::<Vec<_>>(),
            ls.iter().skip(1).map(|(_, l)| look(l)).collect::<Vec<_>>()
        );
        // Ready: they take the places in one frame that paints nothing (every layer is the version it was).
        u.waiting(&[]);
        assert!(u.frame(30 * MS));
        let swapped = layers(&u);
        assert_eq!(swapped.len(), 5);
        assert_eq!((look(&swapped[1].1), color(&swapped[2].1)), ((red, 1.0), blue));
        assert_eq!((look(&swapped[3].1), color(&swapped[4].1)), ((black, 1.0), white));
        assert!(swapped.iter().zip(&ls).all(|(a, b)| a.0 == b.0 && a.1.version() == b.1.version()));
        // Half-way: the old colour fading, nothing repainted.
        u.frame(180 * MS);
        let mid = layers(&u);
        assert!(mid[2].1.opacity > 0.05 && mid[2].1.opacity < 0.95, "{}", mid[2].1.opacity);
        assert!(mid.iter().zip(&ls).all(|(a, b)| a.1.version() == b.1.version()));
        // Changed again in flight: made ready the same way, under what shows.
        u.with(|a| a.fill = green);
        u.frame(190 * MS);
        let again = layers(&u);
        assert_eq!(again.len(), 6);
        assert_eq!((look(&again[1].1), color(&again[2].1), color(&again[3].1)), ((green, 0.0), red, blue));
        // Taken back before it was ready: nothing is in the making any more.
        u.with(|a| a.fill = red);
        u.frame(200 * MS);
        assert_eq!(layers(&u).len(), 5);
        // And changed for good: the layer that showed fades over the new one; the older fade ends.
        u.with(|a| a.fill = green);
        u.frame(210 * MS);
        u.frame(220 * MS);
        let last = layers(&u);
        assert_eq!(last.len(), 5);
        assert_eq!((look(&last[1].1), color(&last[2].1)), ((green, 1.0), red));
        // Settled: the old paints go.
        assert!(u.frame(3000 * MS));
        u.frame(3010 * MS);
        assert_eq!(u.scene.layers().count(), 3);
        assert!(!u.frame(3020 * MS));
    }

    /// A header over a long scrolling list (a lazy one, or the same rows all built); tapping a row counts it.
    struct Inbox {
        font: FontRef,
        lazy: bool,
        tapped: Vec<usize>,
    }

    impl App for Inbox {
        type Msg = usize;
        fn update(&mut self, m: usize) {
            self.tapped.push(m);
        }
        fn view(&self) -> View<usize> {
            let font = self.font.clone();
            let row = move |i: usize| {
                column(vec![text(format!("Message {i}"), &font, 16.0)]).padding(12.0).fill([0.2; 4], 8.0, 0.0).on_tap(i)
            };
            let list = if self.lazy {
                list(1000, 60.0, row)
            } else {
                column((0..1000).map(|i| row(i).key(i as u64).height(Size::Fixed(52.0))).collect()).scroll()
            };
            column(vec![text("Inbox", &self.font, 24.0).height(Size::Fixed(40.0)), list.spacing(8.0).key(7).grow(1.0)])
                .padding_each(0.0, 100.0, 0.0, 0.0)
        }
    }

    fn inbox(lazy: bool) -> Ui<Inbox> {
        Ui::new(Inbox { font: inter(), lazy, tapped: vec![] }, [360.0, 640.0], 1.0, Mode::Beautiful)
    }

    /// The list's viewport: below the header (100 + 40) to the bottom.
    const VIEWPORT: Rect = Rect::new(0.0, 140.0, 360.0, 500.0);

    /// A finger from y0 to y1 over `ms` (a sample every 8 ms), lifted at the end.
    fn swipe<A: App>(u: &mut Ui<A>, t0: u64, y0: f32, y1: f32, ms: u64) -> u64 {
        let n = ms / 8;
        for i in 0..=n {
            let y = y0 + (y1 - y0) * i as f32 / n as f32;
            u.touch((t0 + i * 8) * MS, &finger(180.0, y));
            u.frame((t0 + i * 8) * MS);
        }
        u.touch((t0 + n * 8) * MS, &[]);
        t0 + n * 8
    }

    #[test]
    fn a_list_follows_the_finger_then_glides_and_shows_rows_only_in_its_viewport() {
        let mut u = inbox(false);
        u.frame(0);
        // 200 px up, slowly: the content follows the finger (less the slop it took to start a drag).
        let n = 50;
        for i in 0..=n {
            u.touch(i * 16 * MS, &finger(180.0, 500.0 - 4.0 * i as f32));
            u.frame(i * 16 * MS);
        }
        let held = u.scrolled(7).unwrap();
        assert!(held > 180.0 && held <= 200.0, "{held}");
        assert!(u.following(), "a finger is down and moving");
        // Every row's layer is clipped to the viewport and placed on whole pixels.
        let rows: Vec<_> = u.scene.layers().filter(|(_, l)| l.clip.is_some()).map(|(_, l)| l.clone()).collect();
        assert!(!rows.is_empty());
        for l in &rows {
            assert_eq!(l.clip, Some(VIEWPORT));
            assert_eq!(l.at[1].fract(), 0.0, "{:?}", l.at);
        }
        // Lifted moving: it glides on and comes to rest further down, then stops drawing.
        let end = swipe(&mut u, 2000, 500.0, 300.0, 80);
        assert!(!u.following(), "lifted: the glide follows no finger");
        let released = u.scrolled(7).unwrap();
        assert!(u.frame((end + 100) * MS));
        let later = u.scrolled(7).unwrap();
        assert!(later > released + 100.0, "{released} -> {later}");
        u.frame((end + 6000) * MS);
        assert!(!u.frame((end + 6100) * MS));
        assert!(u.scrolled(7).unwrap() > later);
    }

    #[test]
    fn a_lazy_list_builds_only_the_rows_near_its_viewport_and_matches_the_full_one() {
        let (mut lazy, mut full) = (inbox(true), inbox(false));
        lazy.frame(0);
        full.frame(0);
        let rows = |u: &Ui<Inbox>| u.scene.layers().filter(|(_, l)| l.clip.is_some()).count();
        // The viewport and half of it ahead each way (before the first layout, the screen's length: 640 px):
        // 16 rows of 60 at the start (2 layers each).
        assert!(rows(&lazy) <= 2 * 16, "{}", rows(&lazy));
        assert_eq!(rows(&full), 2000);
        // Far down the list after a few flings: still a handful of rows, at the same places as the full list.
        let mut t = 0;
        for _ in 0..4 {
            t = swipe(&mut lazy, t, 600.0, 200.0, 64);
            swipe(&mut full, t - 64, 600.0, 200.0, 64);
            t += 300;
            lazy.frame(t * MS);
            full.frame(t * MS);
        }
        let pos = lazy.scrolled(7).unwrap();
        assert!(pos > 2000.0, "{pos}");
        assert!((pos - full.scrolled(7).unwrap()).abs() < 0.01);
        // 500 px and 250 ahead each way: at most 18 rows of 60.
        assert!(rows(&lazy) <= 2 * 18, "{}", rows(&lazy));
        let shown = |u: &Ui<Inbox>| {
            let mut v: Vec<(String, i32)> = u
                .scene
                .layers()
                .filter(|(_, l)| l.clip.is_some_and(|c| c.intersects(&l.bounds())))
                .filter_map(|(_, l)| match l.paint() {
                    Paint::Text { text, .. } => Some((text.clone(), l.at[1] as i32)),
                    _ => None,
                })
                .collect();
            v.sort();
            v
        };
        assert_eq!(shown(&lazy), shown(&full));
        // Rows that came in as it scrolled were there at once (no fade).
        assert!(lazy.scene.layers().all(|(_, l)| l.opacity == 1.0));
        // A rebuild measures only text it has not seen: none here.
        let seen = lazy.texts.misses;
        lazy.with(|_| {});
        lazy.frame(t * MS);
        assert_eq!(lazy.texts.misses, seen);
    }

    #[test]
    fn a_touch_stops_a_gliding_list_without_tapping_the_row_under_it_and_a_tap_at_rest_taps() {
        let mut u = inbox(true);
        u.frame(0);
        let end = swipe(&mut u, 0, 600.0, 200.0, 64);
        u.frame((end + 50) * MS);
        u.touch((end + 50) * MS, &finger(180.0, 400.0));
        let stopped = u.scrolled(7).unwrap();
        u.touch((end + 100) * MS, &[]);
        u.frame((end + 100) * MS);
        assert!(u.app.tapped.is_empty());
        u.frame((end + 200) * MS);
        assert!(!u.frame((end + 400) * MS));
        assert_eq!(u.scrolled(7).unwrap(), stopped);
        // Now at rest: a tap hits the row under the finger (where it is scrolled to), not a hidden one.
        u.touch((end + 500) * MS, &finger(180.0, 400.0));
        u.touch((end + 550) * MS, &[]);
        let row = ((400.0 - 140.0 + stopped) / 60.0) as usize;
        assert_eq!(u.app.tapped, vec![row]);
        // A row scrolled up under the header is not hit there.
        u.touch((end + 700) * MS, &finger(180.0, 120.0));
        u.touch((end + 750) * MS, &[]);
        assert_eq!(u.app.tapped.len(), 1);
    }

    #[test]
    fn a_pressed_view_sinks_in_without_a_repaint_and_springs_back_when_let_go() {
        let mut u = ui();
        u.frame(0);
        let card = |u: &Ui<Cards>, n: usize| u.scene.layers().nth(n).unwrap().1.clone();
        let painted = card(&u, 4).version();
        // A finger on "Messages" (its card is layer 4, its label 5): it sinks in quickly, 2 units a side at most.
        u.touch(10 * MS, &finger(100.0, 80.0));
        assert!(u.frame(10 * MS));
        u.frame(400 * MS);
        let k = pressed_scale(340.0, 40.0, 1.0);
        assert!((k - (1.0 - 4.0 / 340.0)).abs() < 1e-6);
        assert!((card(&u, 4).scale - k).abs() < 1e-3, "{}", card(&u, 4).scale);
        assert!((card(&u, 5).scale - k).abs() < 1e-3, "the label sinks with it");
        assert_eq!(card(&u, 4).version(), painted, "only its scale changed: no repaint");
        assert_eq!(card(&u, 1).scale, 1.0, "the others stay");
        // Let go (a tap): it opens and springs back to full size.
        u.touch(450 * MS, &[]);
        assert_eq!(u.app.open, Some(1));
        u.frame(460 * MS);
        u.frame(4000 * MS);
        assert_eq!(card(&u, 4).scale, 1.0);
        // Held too long to tap: let go, nothing tapped, back to full size.
        u.touch(5000 * MS, &finger(100.0, 20.0));
        u.frame(5000 * MS);
        u.frame(5400 * MS);
        assert!(card(&u, 1).scale < 1.0);
        u.touch(5600 * MS, &[]);
        u.frame(5600 * MS);
        u.frame(9000 * MS);
        assert_eq!((u.app.taps, card(&u, 1).scale), (1, 1.0));
        // A finger that drags lets go of the press.
        u.touch(10_000 * MS, &finger(100.0, 20.0));
        u.frame(10_000 * MS);
        u.touch(10_016 * MS, &finger(130.0, 20.0));
        assert!(u.press.is_none());
    }

    /// A window-sized card that is tapped, with a button on it.
    struct Sheet;

    impl App for Sheet {
        type Msg = u8;
        fn update(&mut self, _: u8) {}
        fn view(&self) -> View<u8> {
            let button = row(vec![]).width(Size::Fixed(120.0)).height(Size::Fixed(48.0)).fill([0.9; 4], 12.0, 0.0);
            column(vec![button.on_tap(1)]).padding(20.0).grow(1.0).fill([0.2; 4], 16.0, 0.0).on_tap(0)
        }
    }

    #[test]
    fn a_surface_does_not_sink_when_pressed_but_a_control_on_it_does() {
        let mut u = Ui::new(Sheet, [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        let pressed = |u: &Ui<Sheet>| u.items.iter().filter(|it| it.scale < 1.0).count();
        u.touch(10 * MS, &finger(300.0, 400.0));
        u.frame(20 * MS);
        assert_eq!(pressed(&u), 0);
        u.touch(30 * MS, &[]);
        u.frame(40 * MS);
        u.touch(1000 * MS, &finger(60.0, 40.0));
        u.frame(1010 * MS);
        assert_eq!(pressed(&u), 1, "the button");
    }

    /// A tappable card with a disabled button on it, whose label wants taps of its own.
    struct Off(Vec<u8>);

    impl App for Off {
        type Msg = u8;
        fn update(&mut self, m: u8) {
            self.0.push(m);
        }
        fn view(&self) -> View<u8> {
            let label = row(vec![]).size(40.0, 20.0).on_tap(3).on_hold(4);
            let button = column(vec![label]).size(120.0, 48.0).fill([0.9; 4], 12.0, 0.0).on_tap(1).disabled(true);
            column(vec![button]).padding(20.0).grow(1.0).fill([0.2; 4], 16.0, 0.0).on_tap(0)
        }
    }

    #[test]
    fn a_disabled_control_swallows_taps_holds_and_the_press_and_nothing_behind_gets_them() {
        let mut u = Ui::new(Off(vec![]), [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        // On the button's edge, then on the label inside it (held long enough to repeat).
        for (x, y) in [(130.0, 60.0), (30.0, 25.0)] {
            u.touch(1000 * MS, &finger(x, y));
            u.frame(1010 * MS);
            assert!(u.press.is_none(), "no press look");
            u.frame(2000 * MS);
            u.touch(2010 * MS, &[]);
            u.frame(2020 * MS);
        }
        assert!(u.app.0.is_empty(), "nothing sent, not even the card's tap behind it: {:?}", u.app.0);
        u.touch(3000 * MS, &finger(300.0, 400.0));
        u.touch(3050 * MS, &[]);
        u.frame(3060 * MS);
        assert_eq!(u.app.0, [0], "the card itself still takes taps");
    }

    /// A key whose app says that message 9 made something big land.
    struct Lands(Option<style::Motion>);

    impl App for Lands {
        type Msg = u8;
        fn update(&mut self, m: u8) {
            self.0 = (m == 9).then_some(style::Motion::SpatialSlow);
        }
        fn view(&self) -> View<u8> {
            column(vec![row(vec![]).size(80.0, 60.0).fill([0.9; 4], 8.0, 0.0).on_tap(1).on_hold(2)])
        }
        fn feel(&mut self) -> Option<style::Motion> {
            self.0.take()
        }
    }

    #[test]
    fn a_control_ticks_a_hold_is_felt_once_a_page_is_not_and_the_app_can_say_what_landed() {
        use style::Motion;
        let mut u = Ui::new(Sheet, [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        assert_eq!(u.take_feel(), None);
        // The page takes the tap and is no control.
        u.touch(10 * MS, &finger(300.0, 400.0));
        u.touch(60 * MS, &[]);
        u.frame(70 * MS);
        assert_eq!(u.take_feel(), None, "a page");
        u.touch(1000 * MS, &finger(60.0, 40.0));
        assert_eq!(u.take_feel(), None, "not at the touch: when the tap is taken");
        u.touch(1060 * MS, &[]);
        assert_eq!(u.take_feel(), Some(Motion::SpatialFast), "the button");
        assert_eq!(u.take_feel(), None, "once");

        let mut u = Ui::new(Lands(None), [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        u.touch(2000 * MS, &finger(40.0, 30.0));
        let mut felt = vec![];
        for t in (2016..2000 + 450 + 3 * 70).step_by(16) {
            u.frame(t * MS);
            felt.extend(u.take_feel());
        }
        u.touch(2700 * MS, &[]);
        felt.extend(u.take_feel());
        assert_eq!(felt, [Motion::Spatial], "the hold when it takes; not its repeats, not the lift");
        // The heaviest of what happened between two frames is felt.
        u.touch(4000 * MS, &finger(40.0, 30.0));
        u.touch(4060 * MS, &[]);
        u.send(9);
        assert_eq!(u.take_feel(), Some(Motion::SpatialSlow));
    }

    /// A key that repeats: tap = one; held = one after the wait, then one per repeat, and no tap at the lift.
    struct Key(Vec<u8>);

    impl App for Key {
        type Msg = u8;
        fn update(&mut self, m: u8) {
            self.0.push(m);
        }
        fn view(&self) -> View<u8> {
            column(vec![row(vec![]).size(80.0, 60.0).fill([0.9; 4], 8.0, 0.0).on_tap(1).on_hold(2)])
        }
    }

    #[test]
    fn a_held_key_repeats_and_does_not_tap_too() {
        let mut u = Ui::new(Key(vec![]), [360.0, 640.0], 1.0, Mode::Beautiful);
        u.frame(0);
        u.touch(1000 * MS, &finger(40.0, 30.0));
        u.touch(1100 * MS, &[]);
        u.frame(1110 * MS);
        assert_eq!(u.app.0, [1], "a tap");
        u.touch(2000 * MS, &finger(40.0, 30.0));
        assert!(u.frame(2100 * MS), "frames keep coming while it may repeat");
        assert!(u.app.0.len() == 1);
        let mut t = 2100;
        while t < 2000 + 450 + 3 * 70 + 10 {
            t += 16;
            u.frame(t * MS);
        }
        assert_eq!(u.app.0, [1, 2, 2, 2, 2], "after the wait, then each repeat");
        u.touch(t * MS, &[]);
        u.frame((t + 16) * MS);
        assert_eq!(u.app.0.len(), 5, "no tap at the lift");
    }

    #[test]
    fn in_a_list_a_press_shows_only_once_the_finger_stays_and_a_scroll_never_shows_it() {
        let mut u = inbox(true);
        u.frame(0);
        let pressed = |u: &Ui<Inbox>| u.items.iter().filter(|it| it.on_tap.is_some() && it.scale < 1.0).count();
        u.touch(1000 * MS, &finger(180.0, 400.0));
        assert!(u.frame(1010 * MS), "frames keep coming while the press waits");
        assert_eq!(pressed(&u), 0);
        u.frame(1100 * MS);
        assert_eq!(pressed(&u), 1, "the row under the finger");
        u.touch(1150 * MS, &[]);
        u.frame(1150 * MS);
        assert_eq!((pressed(&u), u.app.tapped.len()), (0, 1));
        // A scroll starting on a row: the finger moves before the wait is out, so no row ever shows pressed.
        let n = 10;
        for i in 0..=n {
            let t = 3000 + i * 8;
            u.touch(t * MS, &finger(180.0, 500.0 - 30.0 * i as f32));
            u.frame(t * MS);
            assert_eq!(pressed(&u), 0);
        }
        u.touch((3000 + n * 8) * MS, &[]);
    }

    #[test]
    fn pulled_past_its_start_a_list_springs_back() {
        let mut u = inbox(true);
        u.frame(0);
        for i in 0..=30u64 {
            u.touch(i * 16 * MS, &finger(180.0, 200.0 + 10.0 * i as f32));
            u.frame(i * 16 * MS);
        }
        let pulled = u.scrolled(7).unwrap();
        assert!(pulled < -40.0 && pulled > -290.0, "{pulled}");
        u.touch(500 * MS, &[]);
        u.frame(600 * MS);
        assert!(u.scrolled(7).unwrap() > pulled);
        u.frame(3000 * MS);
        assert!(u.scrolled(7).unwrap().abs() < 0.05);
    }
}
