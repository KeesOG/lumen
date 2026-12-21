//! Lumen's renderer (D30). The screen is a retained scene of layers. A layer's **paint** (what it looks like) is
//! drawn once into a cached texture and drawn again only when the paint or its size changes; each frame composes
//! the cached textures with the layers' **placement** (offset, scale, opacity), which animations change. On a weak
//! GPU a frame then costs texture copies of what is on screen, not the shading of it (BENCH.md "G2 groundwork").
//!
//! [`Mode`] (D23): Beautiful draws shadows and glows; Minimal leaves them out (effects are never needed for layout
//! or meaning). [`damage`] gives the rectangles a frame changed, for partial redraws.
//!
//! The scene and damage are plain data (tested on any host); [`Renderer`] is the backend trait, GLES 3.0 the one
//! backend ([`gl::Gles`]).

// The shell draws with this: a panic here ends the shell (it starts again at the lock screen). Tests exempt (O9).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

pub mod gl;

/// A rectangle in pixels, y down.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
    pub fn area(&self) -> f32 {
        if self.is_empty() { 0.0 } else { self.w * self.h }
    }
    /// The smallest rectangle holding both (an empty one adds nothing).
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let (x0, y0) = (self.x.min(o.x), self.y.min(o.y));
        let (x1, y1) = ((self.x + self.w).max(o.x + o.w), (self.y + self.h).max(o.y + o.h));
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        !self.is_empty()
            && !o.is_empty()
            && self.x < o.x + o.w
            && o.x < self.x + self.w
            && self.y < o.y + o.h
            && o.y < self.y + self.h
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        let (x0, y0) = (self.x.max(o.x), self.y.max(o.y));
        let (x1, y1) = ((self.x + self.w).min(o.x + o.w), (self.y + self.h).min(o.y + o.h));
        Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }
    /// Grown by `m` on every side.
    pub fn outset(&self, m: f32) -> Rect {
        Rect::new(self.x - m, self.y - m, self.w + 2.0 * m, self.h + 2.0 * m)
    }
    /// The whole pixels inside (rounded inward; empty if none).
    pub fn inner(&self) -> Rect {
        let (x0, y0) = (self.x.ceil(), self.y.ceil());
        let (x1, y1) = ((self.x + self.w).floor(), (self.y + self.h).floor());
        Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    /// Whether `other` lies wholly inside.
    pub fn contains(&self, other: &Rect) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.x + other.w <= self.x + self.w
            && other.y + other.h <= self.y + self.h
    }

    /// Out to whole pixels; an empty one stays empty (a layer wholly outside its clip draws nothing).
    pub fn snapped(&self) -> Rect {
        if self.is_empty() {
            return Rect::default();
        }
        let (x0, y0) = (self.x.floor(), self.y.floor());
        Rect::new(x0, y0, (self.x + self.w).ceil() - x0, (self.y + self.h).ceil() - y0)
    }
}

/// The light of a scene nobody tilts: from the top, a little to the left.
pub const LIGHT: [f32; 2] = [-0.45, -0.893];

/// D23 system mode, as far as drawing goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Beautiful,
    Minimal,
}

/// A soft light spot of a [`Paint::Backdrop`]: centre (fractions of the size), colour, strength, falloff.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glow {
    pub at: [f32; 2],
    pub color: [f32; 3],
    pub strength: f32,
    pub falloff: f32,
}

/// A live sky (D74): a gradient, four light shapes and an aurora band, dithered so slow gradients show no bands.
/// The caller moves it (positions, phases) from frame to frame; glows and band are left out in Minimal mode.
#[derive(Debug, Clone, PartialEq)]
pub struct Sky {
    pub top: [f32; 3],
    pub bottom: [f32; 3],
    pub glows: [Glow; 4],
    pub band: Band,
}

/// A soft band of light across a [`Sky`], rising to the right along two slow waves: its height at the middle
/// (fraction of the height), the waves' phases (radians), strength and its colours at the left and right edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub y: f32,
    pub phase: [f32; 2],
    pub strength: f32,
    pub colors: [[f32; 3]; 2],
}

/// A font shared by text layers; two are the same font when they are the same loaded file at the same place in
/// its design space (a variable font's weight and size, D127).
#[derive(Clone)]
pub struct FontRef(pub std::sync::Arc<text::Font>);

/// What tells two fonts apart, for caches: stable while the font's file lives.
pub type FontKey = (usize, text::Coords);

impl FontRef {
    pub fn new(font: text::Font) -> FontRef {
        FontRef(std::sync::Arc::new(font))
    }
    /// A key for caches: stable while the font lives.
    pub fn key(&self) -> FontKey {
        (self.0.file(), self.0.coords())
    }
    /// This font at other axis values (`(*b"wght", 520.0)`); a fixed font: itself.
    pub fn with(&self, settings: &[([u8; 4], f32)]) -> FontRef {
        if self.0.axes().is_empty() { self.clone() } else { FontRef::new(self.0.with(settings)) }
    }
}

impl PartialEq for FontRef {
    fn eq(&self, o: &FontRef) -> bool {
        self.key() == o.key()
    }
}

impl std::fmt::Debug for FontRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Where lines sit across a text layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// Memory that holds pixels another part of the system fills (an app's shared buffer, D65).
///
/// # Safety
/// `bytes` returns memory that stays mapped and readable, at least `len` bytes, for as long as the value lives
/// (a sealed memfd mapping: it cannot shrink under the reader). Its content may change at any time; the renderer
/// only copies it to a texture or samples it, so a torn frame is all a writer can cause. `texture`, when given, is
/// a texture of the renderer's GL context that shows this memory (an imported dma-buf, D66) and stays valid for as
/// long as the value lives.
pub unsafe trait PixelMemory: std::fmt::Debug {
    fn bytes(&self) -> (*const u8, usize);
    /// The memory as a texture the GPU reads without a copy, and that texture's width in texels (at least the
    /// frame's; how its memory is laid out is the texture's own business); None: copy `bytes`.
    fn texture(&self) -> Option<(u32, u32)> {
        None
    }
}

// SAFETY: a Vec's buffer lives as long as the Vec and holds `len` bytes.
unsafe impl PixelMemory for Vec<u8> {
    fn bytes(&self) -> (*const u8, usize) {
        (self.as_ptr(), self.len())
    }
}

/// A frame of pixels: RGBA8 premultiplied, rows top first, `width * 4` bytes each (or as the memory's texture has
/// them). Equal when it is the same
/// memory, size and frame number: a new frame number repaints the layer.
#[derive(Debug, Clone)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub frame: u64,
    pub memory: std::rc::Rc<dyn PixelMemory>,
}

impl PartialEq for Pixels {
    fn eq(&self, o: &Pixels) -> bool {
        (self.width, self.height, self.frame) == (o.width, o.height, o.frame)
            && std::ptr::addr_eq(std::rc::Rc::as_ptr(&self.memory), std::rc::Rc::as_ptr(&o.memory))
    }
}

impl Pixels {
    /// The bytes one frame takes, if the memory holds them.
    pub fn frame_bytes(&self) -> Option<usize> {
        let n = (self.width as usize).checked_mul(self.height as usize)?.checked_mul(4)?;
        (n <= self.memory.bytes().1).then_some(n)
    }
}

/// What a layer looks like (colours straight, not premultiplied).
#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    /// A vertical gradient with glows (a wallpaper-like backdrop). Glows are left out in Minimal mode.
    Backdrop { top: [f32; 3], bottom: [f32; 3], glows: Vec<Glow> },
    /// A live sky behind everything (D74).
    Sky(Box<Sky>),
    /// A rounded card: fill, corner radius, elevation (its soft shadow below it, Beautiful mode only).
    Card { color: [f32; 4], radius: f32, elevation: f32 },
    /// A flat colour over the layer's box: no sheen and no lit rim, which belong to a thing (a card). What dims
    /// the screen behind a sheet or the lock is a wash: as a card it had a bright frame at the screen's edges.
    Wash { color: [f32; 4] },
    /// The soft shadow of a rounded box of the layer's size, as its own layer (Beautiful mode only): placed under
    /// a card, its offset and opacity animate elevation without repainting anything.
    Shadow { radius: f32, blur: f32 },
    /// Text (D31) laid out in the layer's box: wrapped at its width, lines aligned across it; what falls outside
    /// the box is cut off. `size` in pixels per em.
    Text { text: String, font: FontRef, size: f32, color: [f32; 4], align: Align },
    /// A group (D35): the layers whose `group` is this one, composed together into its cache and shown as one layer
    /// (one opacity and scale for all of them: a window fading in with its content). Its box holds them.
    Group,
    /// Pixels drawn elsewhere (D65), shown as they are from the layer's top-left corner (one pixel each): copied into
    /// the layer's cache, or (memory the GPU reads, D66) composed straight from it.
    Pixels(Pixels),
    /// Living glass (D121): a rounded pane that shows what lies behind it blurred by `blur` pixels, bent outward
    /// by up to `bend` pixels near its edge (a lens), tinted by `tint` (its alpha: how much), with a rim lit by
    /// the scene's [`Scene::light`]. In Minimal mode, and inside a group, it is a plain card of its tint.
    Glass { radius: f32, tint: [f32; 4], blur: f32, bend: f32 },
}

/// How far around a glass pane what lies behind it shows in it (its blur and its bend), in pixels: a change
/// there changes the pane.
pub fn glass_reach(p: &Paint) -> f32 {
    match p {
        Paint::Glass { blur, bend, .. } => (blur.max(0.0) * 2.0 + bend.max(0.0)).min(256.0).ceil(),
        _ => 0.0,
    }
}

impl Paint {
    /// How far the paint reaches outside the layer's rectangle (the shadow), in `mode`.
    pub fn margin(&self, mode: Mode) -> f32 {
        match (self, mode) {
            (Paint::Card { elevation, .. }, Mode::Beautiful) if *elevation > 0.0 => (elevation * 2.5 + 2.0).ceil(),
            (Paint::Shadow { blur, .. }, Mode::Beautiful) => (blur * 2.5 + 2.0).ceil(),
            _ => 0.0,
        }
    }

    /// Whether the paint draws anything in `mode` (shadows are effects: none in Minimal, D23).
    pub fn shown(&self, mode: Mode) -> bool {
        !matches!((self, mode), (Paint::Shadow { .. }, Mode::Minimal))
    }
}

/// A layer's handle in its [`Scene`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(pub u32);

/// One layer: its paint (cached) and its placement (per frame).
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// Size of the layer's box in pixels; its paint is drawn at this size.
    pub size: [f32; 2],
    /// Where the box's top-left corner is, in pixels.
    pub at: [f32; 2],
    /// Scale around the box's centre.
    pub scale: f32,
    pub opacity: f32,
    /// Only this part of the screen shows the layer (a scrolling list's viewport); None: all of it.
    pub clip: Option<Rect>,
    /// The group layer this one is drawn into (D35), if any: while that group is live, this layer shows only
    /// through it.
    pub group: Option<LayerId>,
    /// For a group: whether it is shown in place of its members. A group that is not live draws nothing; its
    /// cache is painted all the same (ahead of the frame it goes live).
    pub live: bool,
    paint: Paint,
    /// Bumped on every paint change: the cache key with `size` and the mode.
    version: u64,
}

impl Layer {
    pub fn paint(&self) -> &Paint {
        &self.paint
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    /// The box on screen (placement applied, paint margin excluded).
    pub fn bounds(&self) -> Rect {
        let (w, h) = (self.size[0] * self.scale, self.size[1] * self.scale);
        let (cx, cy) = (self.at[0] + self.size[0] * 0.5, self.at[1] + self.size[1] * 0.5);
        Rect::new(cx - w * 0.5, cy - h * 0.5, w, h)
    }
    /// Where the layer is fully opaque on screen, in whole pixels: what it hides of the layers under it.
    pub fn cover(&self) -> Option<Rect> {
        if self.opacity < 1.0 {
            return None;
        }
        let r = match &self.paint {
            Paint::Backdrop { .. } | Paint::Sky(_) => self.bounds(),
            // Inside the rounded corners (r (1 - 1/sqrt 2) < 0.3 r); a pixel wholly inside the box is opaque, and
            // one more ring is soft when the texels do not sit on screen pixels (fractional place or a scale).
            Paint::Card { color, radius, .. } if color[3] >= 1.0 => {
                let aligned = self.scale == 1.0 && self.at.iter().all(|v| v.fract() == 0.0);
                self.bounds().outset(-(0.3 * radius * self.scale + if aligned { 0.0 } else { 1.0 }))
            }
            _ => return None,
        };
        let r = self.clip.map_or(r, |c| r.intersect(&c)).inner();
        (!r.is_empty()).then_some(r)
    }
    /// Where a glass pane is opaque when drawn over its backdrop (Beautiful): inside its rounded corners and one
    /// soft ring, like an opaque card (its pixels are the backdrop under a tint, alpha its coverage times opacity).
    pub fn glass_cover(&self) -> Option<Rect> {
        let Paint::Glass { radius, .. } = &self.paint else { return None };
        if self.opacity < 1.0 {
            return None;
        }
        let r = self.bounds().outset(-(0.3 * radius * self.scale + 1.0));
        let r = self.clip.map_or(r, |c| r.intersect(&c)).inner();
        (!r.is_empty()).then_some(r)
    }
    /// The other opaque part of a glass pane: its full width between the rounded corners, one soft pixel in from
    /// the sides ([`Layer::glass_cover`] is the box inside the corners). A layer as wide as the pane behind it is
    /// hidden by this band, not by that box.
    pub fn glass_band(&self) -> Option<Rect> {
        let Paint::Glass { radius, .. } = &self.paint else { return None };
        if self.opacity < 1.0 {
            return None;
        }
        let b = self.bounds();
        let r = radius * self.scale + 1.0;
        let band = Rect { x: b.x + 1.0, y: b.y + r, w: b.w - 2.0, h: b.h - 2.0 * r };
        let band = self.clip.map_or(band, |c| band.intersect(&c)).inner();
        (band.w > 0.0 && band.h > 0.0).then_some(band)
    }
    /// What the layer covers on screen in `mode`, its shadow included.
    pub fn extent(&self, mode: Mode) -> Rect {
        self.bounds().outset(self.paint.margin(mode) * self.scale)
    }
    /// The part of the screen the layer draws on: its extent inside its clip.
    pub fn shown(&self, mode: Mode) -> Rect {
        let e = self.extent(mode);
        self.clip.map_or(e, |c| e.intersect(&c))
    }
}

/// A hasher for layer ids (small sequential integers): one multiply, no SipHash rounds per lookup.
#[derive(Default, Clone, Copy)]
pub struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0.rotate_left(8) ^ u64::from(*b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.0 = u64::from(v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// A map keyed by layer id.
pub type IdMap<V> = std::collections::HashMap<LayerId, V, std::hash::BuildHasherDefault<IdHasher>>;

/// The scene: layers back to front. Lookups by id go through an index (D43: no scan per lookup); group members
/// are listed once per change of the scene.
#[derive(Debug, Default)]
pub struct Scene {
    pub mode: Mode,
    /// Where the one light of the scene comes from (D121), as a direction on the screen (x right, y down; length
    /// 1 or 0 for none): glass rims facing it are lit. The caller moves it with the phone's tilt.
    pub light: [f32; 2],
    layers: Vec<(LayerId, Layer)>,
    next: u32,
    /// Id → position in `layers`.
    index: IdMap<u32>,
    /// Group id → its members' positions, back to front; made on first use after a change (every `&mut` path
    /// resets it, since `place` hands out the `group` field).
    groups: std::cell::OnceCell<IdMap<Vec<u32>>>,
}

impl Scene {
    pub fn new(mode: Mode) -> Scene {
        Scene { mode, light: LIGHT, ..Scene::default() }
    }

    fn changed(&mut self) {
        self.groups.take();
    }

    fn reindex(&mut self) {
        self.index = self.layers.iter().enumerate().map(|(p, (id, _))| (*id, p as u32)).collect();
        self.changed();
    }

    /// Adds a layer in front of the others.
    pub fn add(&mut self, at: [f32; 2], size: [f32; 2], paint: Paint) -> LayerId {
        let id = LayerId(self.next);
        self.next += 1;
        let l = Layer { size, at, scale: 1.0, opacity: 1.0, clip: None, group: None, live: true, paint, version: 0 };
        self.index.insert(id, self.layers.len() as u32);
        self.layers.push((id, l));
        self.changed();
        id
    }

    pub fn remove(&mut self, id: LayerId) {
        if let Some(p) = self.index.remove(&id) {
            self.layers.remove(p as usize);
            for (i, (lid, _)) in self.layers.iter().enumerate().skip(p as usize) {
                self.index.insert(*lid, i as u32);
            }
            self.changed();
        }
    }

    pub fn get(&self, id: LayerId) -> Option<&Layer> {
        let p = *self.index.get(&id)?;
        self.layers.get(p as usize).map(|(_, l)| l)
    }

    /// The layer's placement, to change freely every frame (no repaint).
    pub fn place(&mut self, id: LayerId) -> Option<&mut Layer> {
        let p = *self.index.get(&id)?;
        self.changed();
        self.layers.get_mut(p as usize).map(|(_, l)| l)
    }

    /// Replaces a layer's paint (repainted into its cache on the next frame, only if it differs).
    pub fn set_paint(&mut self, id: LayerId, paint: Paint) {
        if let Some(l) = self.place(id).filter(|l| l.paint != paint) {
            l.paint = paint;
            l.version += 1;
        }
    }

    /// Changes a layer's size (repainted on the next frame).
    pub fn resize(&mut self, id: LayerId, size: [f32; 2]) {
        if let Some(l) = self.place(id).filter(|l| l.size != size) {
            l.size = size;
            l.version += 1;
        }
    }

    /// Puts the layers in `ids` in that order, back to front; layers not listed keep their place behind them.
    pub fn order(&mut self, ids: &[LayerId]) {
        let rank: std::collections::HashMap<LayerId, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        // Stable: unlisted layers (rank none = before all) keep their relative order.
        self.layers.sort_by_key(|(id, _)| rank.get(id).map_or(0, |r| r + 1));
        self.reindex();
    }

    pub fn layers(&self) -> impl Iterator<Item = (LayerId, &Layer)> {
        self.layers.iter().map(|(i, l)| (*i, l))
    }

    /// Whether `l` is drawn into a live group instead of on its own.
    pub fn grouped(&self, l: &Layer) -> bool {
        l.group.and_then(|g| self.get(g)).is_some_and(|g| g.live && matches!(g.paint, Paint::Group))
    }

    /// A group's members, back to front.
    pub fn members(&self, group: LayerId) -> impl Iterator<Item = (LayerId, &Layer)> {
        let groups = self.groups.get_or_init(|| {
            let mut g: IdMap<Vec<u32>> = IdMap::default();
            for (p, (_, l)) in self.layers.iter().enumerate() {
                if let Some(of) = l.group {
                    g.entry(of).or_default().push(p as u32);
                }
            }
            g
        });
        let at = groups.get(&group).map_or(&[][..], Vec::as_slice);
        at.iter().filter_map(|&p| self.layers.get(p as usize)).map(|(i, l)| (*i, l))
    }

    /// The members group `g` (layer `id`) draws: those that show inside its box. Its cache holds nothing else, so
    /// nothing else makes it stale (a list's rows built or dropped below the screen don't).
    pub fn drawn_members(&self, id: LayerId, g: &Layer) -> impl Iterator<Item = (LayerId, &Layer)> {
        let (boxed, mode) = (Rect::new(g.at[0], g.at[1], g.size[0], g.size[1]), self.mode);
        self.members(id)
            .filter(move |(_, m)| m.opacity > 0.0 && m.paint.shown(mode) && m.shown(mode).intersects(&boxed))
    }

    /// What a layer's cache must hold: its paint's version, or for a group everything about the members it draws
    /// (their paint, place, opacity, clip).
    pub fn version_of(&self, id: LayerId, l: &Layer) -> u64 {
        if let Paint::Glass { .. } = l.paint {
            // A pane is lit by the scene's light: a tilt changes it (not its cache, which is its tint alone).
            let [x, y] = self.light.map(f32::to_bits);
            return l.version ^ (u64::from(x) << 32 | u64::from(y)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        if !matches!(l.paint, Paint::Group) {
            return l.version;
        }
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        // Places count from the group's own corner (in 64ths of a pixel): its picture is the same wherever the
        // group and its members are moved together (a page carried as one picture, D122).
        let q = |v: f32| (v * 64.0).round() as i64;
        (l.version, l.size.map(f32::to_bits)).hash(&mut h);
        for (m, ml) in self.drawn_members(id, l) {
            let clip = ml.clip.map(|c| [q(c.x - l.at[0]), q(c.y - l.at[1]), q(c.w), q(c.h)]);
            let at = [q(ml.at[0] - l.at[0]), q(ml.at[1] - l.at[1])];
            (m, ml.version, at, ml.size.map(f32::to_bits)).hash(&mut h);
            (ml.scale.to_bits(), ml.opacity.to_bits(), clip).hash(&mut h);
        }
        h.finish()
    }

    /// Whether `l` is a live group shown exactly as its members would be on their own (whole, at opacity and scale
    /// 1): its pixels are theirs.
    fn whole(&self, l: &Layer) -> bool {
        matches!(l.paint, Paint::Group) && l.live && l.opacity >= 1.0 && l.scale == 1.0
    }

    /// Where `l` (layer `id`) is fully opaque on screen ([`Layer::cover`]); a whole group covers what its largest
    /// opaque member does.
    pub fn cover_of(&self, id: LayerId, l: &Layer) -> Option<Rect> {
        if !self.whole(l) {
            return l.cover();
        }
        self.members_cover(id, l)
    }

    /// What group `l` (layer `id`) covers when it shows exactly its members' pixels (whole, or standing in for them
    /// on the frame it leaves): what its largest opaque member covers.
    pub fn members_cover(&self, id: LayerId, l: &Layer) -> Option<Rect> {
        let b = l.bounds();
        self.members(id)
            .filter_map(|(_, m)| m.cover().map(|c| c.intersect(&b).inner()))
            .filter(|c| !c.is_empty())
            .max_by(|a, b| a.area().total_cmp(&b.area()))
    }

    /// What this frame shows, for [`damage`] against the next one. A live group stands for its members, and a whole
    /// one is recorded as them: a group that splits into its members (or is made from them) at rest changes nothing.
    pub fn record(&self) -> Vec<Drawn> {
        let drawn = |id: LayerId, l: &Layer| Drawn {
            id,
            extent: l.shown(self.mode),
            placed: l.extent(self.mode),
            version: self.version_of(id, l),
            opacity: l.opacity,
            reach: if self.mode == Mode::Beautiful { glass_reach(&l.paint) } else { 0.0 },
        };
        let mut out = vec![];
        for (id, l) in self.layers().filter(|(_, l)| l.opacity > 0.0 && l.paint.shown(self.mode)) {
            if !l.live || self.grouped(l) {
                continue;
            }
            if self.whole(l) {
                // (Its box holds all of them that is on screen.) A glass pane is the exception to "the same
                // pixels": in the group it is its stand-in (no backdrop, no lens), on its own it is glass. It is
                // recorded as another picture, so the frame in which the group splits draws the glass (it was
                // drawn only when something else changed the screen: the edge came a second or more late).
                let glass = |m: &Layer| self.mode == Mode::Beautiful && matches!(m.paint, Paint::Glass { .. });
                let shown = self.members(id).filter(|(_, m)| m.opacity > 0.0 && m.paint.shown(self.mode));
                out.extend(shown.map(|(m, ml)| {
                    let d = drawn(m, ml);
                    if glass(ml) { Drawn { version: d.version ^ STAND_IN, ..d } } else { d }
                }));
            } else {
                out.push(drawn(id, l));
            }
        }
        out
    }
}

/// Marks a glass pane recorded as its stand-in inside a group ([`Scene::record`]).
const STAND_IN: u64 = 0x5bd1_e995_9e37_79b9;

/// One layer as a frame drew it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drawn {
    pub id: LayerId,
    /// What it drew on: its extent inside its clip.
    pub extent: Rect,
    /// Where its paint sat (unclipped): content scrolling under a clip changes this alone.
    pub placed: Rect,
    pub version: u64,
    pub opacity: f32,
    /// For glass: how far around it a change shows in it ([`glass_reach`]); 0 for everything else.
    pub reach: f32,
}

/// The rectangles (whole pixels, inside `screen`) that differ between two frames: the old and new extent of
/// every layer that moved, changed paint or opacity, appeared, disappeared or changed place in the order.
/// Overlapping rectangles are merged; when the result covers most of the screen it is one rectangle around all of
/// them (one big pass is cheaper than many; never more than the screen: a list's viewport stays just that).
pub fn damage(before: &[Drawn], after: &[Drawn], screen: Rect) -> Vec<Rect> {
    // Order among the layers in both frames: a layer whose rank there changed was reordered. Linear (D43): each
    // frame is indexed by id once.
    let in_after: IdMap<()> = after.iter().map(|a| (a.id, ())).collect();
    let mut was: IdMap<(usize, usize)> = IdMap::default(); // id → (position in `before`, rank among the kept)
    for (j, b) in before.iter().enumerate() {
        if in_after.contains_key(&b.id) {
            let rank = was.len();
            was.insert(b.id, (j, rank));
        }
    }
    let mut out: Vec<Rect> = vec![];
    let mut kept = 0;
    for a in after {
        match was.get(&a.id).and_then(|&(j, r)| before.get(j).map(|b| (b, r))) {
            Some((b, r)) => {
                if *b != *a || r != kept {
                    out.push(b.extent);
                    out.push(a.extent);
                }
                kept += 1;
            }
            None => out.push(a.extent),
        }
    }
    for b in before.iter().filter(|b| !in_after.contains_key(&b.id)) {
        out.push(b.extent);
    }
    // Glass shows what lies behind it and around it: a change there redraws the whole pane. Back to front, so a
    // pane redrawn this way counts as a change for the panes above it.
    // (A change in front of a pane redraws it too: more damage than needed, never less.)
    for a in after.iter().filter(|a| a.reach > 0.0) {
        let zone = a.extent.outset(a.reach);
        if out.iter().any(|r| r.intersects(&zone)) && !out.iter().any(|r| r.contains(&a.extent)) {
            out.push(a.extent);
        }
    }
    let rects: Vec<Rect> = out.iter().map(|r| r.intersect(&screen).snapped()).filter(|r| !r.is_empty()).collect();
    bound(merge(rects), screen)
}

/// Rectangles covering most of the screen become the one rectangle around them.
fn bound(rects: Vec<Rect>, screen: Rect) -> Vec<Rect> {
    let area: f32 = rects.iter().map(Rect::area).sum();
    if rects.len() > 1 && area > screen.area() * 0.6 {
        vec![rects.iter().fold(Rect::default(), |a, r| a.union(r))]
    } else {
        rects
    }
}

/// The damage of the last frames, to redraw a buffer of a given age (how many frames old its content is: 1 = the
/// previous frame) only where it differs from now.
#[derive(Debug, Default)]
pub struct History {
    before: Vec<Drawn>,
    /// Newest last; each frame's damage against the frame before it.
    frames: std::collections::VecDeque<Vec<Rect>>,
    /// Whether the last frame noted changed nothing on screen.
    unchanged: bool,
}

/// Buffer ages beyond this redraw everything (screens rotate at most 3–4 buffers).
const MAX_AGE: usize = 4;

impl History {
    /// Whether the frame last given to [`History::clip`] looks exactly like the one before: it need not be drawn or
    /// shown (a present per vsync of the same picture costs the composer and the battery for nothing).
    pub fn unchanged(&self) -> bool {
        self.unchanged
    }

    /// Notes this frame of `scene` and returns what to redraw in a buffer `age` frames old: `None` = everything
    /// (unknown age, too old, or all of the screen); `Some(rects)` (maybe empty: nothing changed).
    pub fn clip(&mut self, scene: &Scene, screen: Rect, age: u32) -> Option<Vec<Rect>> {
        let now = scene.record();
        let d = damage(&self.before, &now, screen);
        self.before = now;
        // A frame that changes nothing is not noted: one not shown (see `unchanged`) leaves every buffer as it was,
        // and one shown anyway only makes the damage of older buffers reach one frame further back (more, never
        // less, is redrawn).
        self.unchanged = d.is_empty();
        if !self.unchanged {
            self.frames.push_back(d);
        }
        while self.frames.len() > MAX_AGE {
            self.frames.pop_front();
        }
        let age = age as usize;
        if age == 0 || age > self.frames.len() {
            return None;
        }
        let whole = screen.snapped();
        let mut rects: Vec<Rect> = vec![];
        for f in self.frames.iter().rev().take(age) {
            if f.contains(&whole) {
                return None;
            }
            rects.extend(f);
        }
        let merged = bound(merge(rects), screen);
        if merged.iter().any(|r| r.contains(&whole)) { None } else { Some(merged) }
    }
}

/// Merges rectangles until no two overlap.
fn merge(mut rects: Vec<Rect>) -> Vec<Rect> {
    // The first overlapping pair (in order) becomes one, and the search starts again.
    loop {
        let pair = rects.iter().enumerate().find_map(|(i, a)| {
            rects.iter().enumerate().skip(i + 1).find(|(_, b)| a.intersects(b)).map(|(j, _)| (i, j))
        });
        let Some((i, j)) = pair else { return rects };
        // j > i, both found in `rects`: removing j leaves i where it was.
        let Some(b) = (j < rects.len()).then(|| rects.swap_remove(j)) else { return rects };
        if let Some(a) = rects.get_mut(i) {
            *a = a.union(&b);
        }
    }
}

/// What a frame cost the renderer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Layers whose paint was drawn into their cache this frame.
    pub painted: u32,
    /// Layers composed from their cache (one draw each).
    pub composed: u32,
    /// Rectangles those draws cover (a layer's part inside each clip it touches).
    pub pieces: u32,
    /// Layers left out because an opaque layer above hides all of them.
    pub hidden: u32,
    /// Groups not ready yet: their layers are still being painted ahead (D36).
    pub waiting: u32,
    /// Glass backdrops made again this frame (what lies under a pane changed, or the pane moved).
    pub backdrops: u32,
    /// Glass panes drawn this frame (Beautiful mode).
    pub glass: u32,
    /// Processor time of the frame's phases (µs; the driver's own time for the GL calls included): sorting out
    /// what to draw, painting into caches (and laying out what to compose), making backdrops, composing.
    pub cpu_us: [u32; 4],
}

/// Which glass the GPU has room for (D121: the full effect where it has, a simpler glass where it has not,
/// picked by measured GPU time, never by a chip's name). Fed every frame that drew glass with that frame's GPU
/// time; says when the choice changes.
#[derive(Debug, Default)]
pub struct GlassTier {
    /// The last `WINDOW` glass frames: whether each went over the budget.
    over: std::collections::VecDeque<bool>,
    lite: bool,
    /// Glass frames in a row on the simpler glass with room for the full one.
    calm: u32,
}

impl GlassTier {
    /// Frames looked at, and how many of them over the budget move to the simpler glass.
    const WINDOW: usize = 60;
    const OVER: usize = 6;
    /// Over the budget: 90 % of the period (the GPU's frame must end within the period it was sent in).
    const BUDGET: f32 = 0.9;
    /// Room for the full glass: the simpler glass under 55 % of the period (the full one costs up to 1.6x),
    /// for this many glass frames in a row (10 s of moving glass at 60 fps).
    const ROOM: f32 = 0.55;
    const CALM: u32 = 600;

    /// Whether the simpler glass is chosen.
    pub fn lite(&self) -> bool {
        self.lite
    }

    /// A frame that drew glass took `gpu_ns` of GPU time, the display's period being `period_ns`. Some(lite)
    /// when the choice changes.
    pub fn frame(&mut self, gpu_ns: u64, period_ns: u64) -> Option<bool> {
        if period_ns == 0 {
            return None;
        }
        let share = gpu_ns as f32 / period_ns as f32;
        if self.lite {
            self.calm = if share < Self::ROOM { self.calm + 1 } else { 0 };
            if self.calm >= Self::CALM {
                (self.lite, self.calm) = (false, 0);
                self.over.clear();
                return Some(false);
            }
            return None;
        }
        if self.over.len() >= Self::WINDOW {
            self.over.pop_front();
        }
        self.over.push_back(share > Self::BUDGET);
        if self.over.iter().filter(|o| **o).count() >= Self::OVER {
            (self.lite, self.calm) = (true, 0);
            self.over.clear();
            return Some(true);
        }
        None
    }
}

/// A renderer backend (D30: GLES 3.0 now; another only where it measures faster).
pub trait Renderer {
    /// Draws `scene` into the framebuffer `target` (`size` pixels; `bgr`: the target wants blue first), limited to
    /// `clip` when given (pixels kept outside it must already be right).
    fn frame(
        &mut self,
        scene: &Scene,
        target: u32,
        size: [u32; 2],
        bgr: bool,
        clip: Option<&[Rect]>,
    ) -> Result<FrameStats, String>;

    /// What the last frame could not make ready: a hidden group or a hidden layer is painted ahead over frames,
    /// within a budget per frame (D36). What shows it (a group's fade, a colour change) starts only once it is
    /// ready (the toolkit reads this after each frame).
    fn waiting(&self) -> &[LayerId];

    /// Tells the renderer how long the frame it is about to draw has already taken on the processor (the
    /// toolkit building a new page): time the frame cannot spend painting ahead (D36). Holds for the next
    /// [`Renderer::frame`] only.
    fn used(&mut self, _ms: f32) {}

    /// Bytes of GPU memory in the layers' caches (their own textures and the shared pages), where the renderer
    /// can tell: what keeping layers ready costs.
    fn cache_bytes(&self) -> usize {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(e: f32) -> Paint {
        Paint::Card { color: [1.0, 0.5, 0.2, 1.0], radius: 10.0, elevation: e }
    }

    #[test]
    fn the_index_follows_removal_order_and_group_changes() {
        let mut s = Scene::new(Mode::Beautiful);
        let ids: Vec<LayerId> = (0..5).map(|i| s.add([i as f32, 0.0], [1.0, 1.0], card(0.0))).collect();
        s.remove(ids[1]);
        assert!(s.get(ids[1]).is_none() && s.place(ids[1]).is_none());
        for &i in [0, 2, 3, 4].iter() {
            assert_eq!(s.get(ids[i]).map(|l| l.at[0]), Some(i as f32), "layer {i} after a removal");
        }
        s.order(&[ids[4], ids[0]]);
        let order: Vec<LayerId> = s.layers().map(|(id, _)| id).collect();
        assert_eq!(order, vec![ids[2], ids[3], ids[4], ids[0]]);
        assert_eq!(s.get(ids[0]).map(|l| l.at[0]), Some(0.0), "found after reordering");
        // Members: listed back to front, and a group change made through `place` shows at once.
        let g = s.add([0.0, 0.0], [10.0, 10.0], Paint::Group);
        assert_eq!(s.members(g).count(), 0);
        for &i in &[3, 2] {
            s.place(ids[i]).unwrap().group = Some(g);
        }
        assert_eq!(s.members(g).map(|(id, _)| id).collect::<Vec<_>>(), vec![ids[2], ids[3]]);
        s.place(ids[2]).unwrap().group = None;
        s.remove(ids[3]);
        assert_eq!(s.members(g).count(), 0);
    }

    #[test]
    fn damage_sees_a_reorder_among_many_layers_and_nothing_when_still() {
        let screen = Rect::new(0.0, 0.0, 100.0, 100.0);
        let mut s = Scene::new(Mode::Minimal);
        let ids: Vec<LayerId> = (0..50).map(|i| s.add([(i % 10) as f32 * 10.0, 0.0], [5.0, 5.0], card(0.0))).collect();
        let a = s.record();
        assert!(damage(&a, &s.record(), screen).is_empty());
        s.order(&[ids[7], ids[3]]);
        let d = damage(&a, &s.record(), screen);
        assert!(!d.is_empty() && d.iter().all(|r| r.y == 0.0 && r.h == 5.0), "{d:?}");
    }

    const SCREEN: Rect = Rect::new(0.0, 0.0, 720.0, 1560.0);

    #[test]
    fn placement_and_margins() {
        let mut s = Scene::new(Mode::Beautiful);
        let id = s.add([100.0, 200.0], [80.0, 40.0], card(4.0));
        let l = s.get(id).unwrap();
        assert_eq!(l.bounds(), Rect::new(100.0, 200.0, 80.0, 40.0));
        assert_eq!(l.extent(Mode::Beautiful), Rect::new(88.0, 188.0, 104.0, 64.0));
        assert_eq!(l.extent(Mode::Minimal), l.bounds());
        s.place(id).unwrap().scale = 2.0;
        assert_eq!(s.get(id).unwrap().bounds(), Rect::new(60.0, 180.0, 160.0, 80.0));
    }

    #[test]
    fn paint_changes_bump_the_version_only_when_different() {
        let mut s = Scene::new(Mode::Beautiful);
        let id = s.add([0.0; 2], [10.0; 2], card(0.0));
        s.set_paint(id, card(0.0));
        assert_eq!(s.get(id).unwrap().version(), 0);
        s.set_paint(id, card(2.0));
        s.resize(id, [20.0; 2]);
        s.place(id).unwrap().at = [5.0, 5.0];
        assert_eq!(s.get(id).unwrap().version(), 2);
    }

    #[test]
    fn damage_covers_what_changed() {
        let mut s = Scene::new(Mode::Minimal);
        let a = s.add([0.0, 0.0], [100.0, 100.0], card(0.0));
        let b = s.add([300.0, 300.0], [50.0, 50.0], card(0.0));
        let f0 = s.record();
        assert!(damage(&f0, &f0, SCREEN).is_empty());
        // b moves: its old and new place (overlapping: merged into one).
        s.place(b).unwrap().at = [310.0, 300.0];
        let f1 = s.record();
        assert_eq!(damage(&f0, &f1, SCREEN), [Rect::new(300.0, 300.0, 60.0, 50.0)]);
        // a repaints, b disappears: two separate rectangles.
        s.set_paint(a, card(1.0));
        s.remove(b);
        let f2 = s.record();
        let d = damage(&f1, &f2, SCREEN);
        assert_eq!(d.len(), 2);
        assert!(d.contains(&Rect::new(0.0, 0.0, 100.0, 100.0)) && d.contains(&Rect::new(310.0, 300.0, 50.0, 50.0)));
        // Off-screen parts are cut, fractions go out to whole pixels.
        s.place(a).unwrap().at = [-20.5, 0.0];
        let d = damage(&f2, &s.record(), SCREEN);
        assert_eq!(d, [Rect::new(0.0, 0.0, 100.0, 100.0)]);
    }

    #[test]
    fn a_list_scrolling_under_its_clip_damages_its_viewport_only() {
        let mut s = Scene::new(Mode::Minimal);
        let view = Rect::new(40.0, 250.0, 640.0, 1100.0);
        // Rows at fractional places (a density of 1.706 px per unit), many of them below the viewport.
        let rows: Vec<LayerId> =
            (0..40).map(|i| s.add([40.94, 250.3 + 122.8 * i as f32], [638.1, 109.2], card(0.0))).collect();
        for &r in &rows {
            s.place(r).unwrap().clip = Some(view);
        }
        let f0 = s.record();
        for &r in &rows {
            s.place(r).unwrap().at[1] -= 37.0;
        }
        let d = damage(&f0, &s.record(), SCREEN);
        // One rectangle: the viewport (whole pixels), however many rows moved outside it.
        assert_eq!(d, [view]);
        assert!(Rect::new(10.3, 2000.7, 50.0, 0.0).snapped().is_empty());
    }

    #[test]
    fn most_of_the_screen_damaged_is_one_pass_around_it_not_the_whole_screen() {
        let mut s = Scene::new(Mode::Minimal);
        let a = s.add([0.0, 100.0], [700.0, 700.0], card(0.0));
        let b = s.add([0.0, 820.0], [700.0, 700.0], card(0.0));
        let f0 = s.record();
        s.set_paint(a, card(1.0));
        s.set_paint(b, card(1.0));
        assert_eq!(damage(&f0, &s.record(), SCREEN), [Rect::new(0.0, 100.0, 700.0, 1420.0)]);
    }

    #[test]
    fn frames_not_shown_because_nothing_changed_leave_the_buffers_damage_right() {
        let mut s = Scene::new(Mode::Minimal);
        let a = s.add([0.0, 0.0], [10.0, 10.0], card(0.0));
        let mut h = History::default();
        h.clip(&s, SCREEN, 0);
        s.place(a).unwrap().at = [100.0, 0.0];
        let moved = h.clip(&s, SCREEN, 1).unwrap();
        assert!(!h.unchanged() && !moved.is_empty());
        // Three frames with nothing new: not shown, so the buffers are as they were.
        for _ in 0..3 {
            h.clip(&s, SCREEN, 1);
            assert!(h.unchanged());
        }
        // Then a change: the buffer two frames old (before the move) still gets the move redrawn.
        s.place(a).unwrap().at = [300.0, 0.0];
        let d = h.clip(&s, SCREEN, 2).unwrap();
        assert!(d.iter().any(|r| r.contains(&Rect::new(0.0, 0.0, 10.0, 10.0))), "the first move's old place: {d:?}");
        assert!(d.iter().any(|r| r.contains(&Rect::new(300.0, 0.0, 10.0, 10.0))), "the new place: {d:?}");
    }

    #[test]
    fn history_redraws_what_an_old_buffer_missed() {
        let mut s = Scene::new(Mode::Minimal);
        let a = s.add([0.0, 0.0], [10.0, 10.0], card(0.0));
        let mut h = History::default();
        assert_eq!(h.clip(&s, SCREEN, 0), None, "first frame: everything");
        h.clip(&s, SCREEN, 1);
        assert!(h.unchanged(), "nothing changed: not drawn, not shown");
        s.place(a).unwrap().at = [100.0, 0.0];
        assert_eq!(h.clip(&s, SCREEN, 1).unwrap().len(), 2);
        s.place(a).unwrap().at = [200.0, 0.0];
        // Age 1: only this move (100 -> 200, touching: one rect). Age 2: both moves.
        let mut h2 = History::default();
        let mut s2 = Scene::new(Mode::Minimal);
        let b = s2.add([0.0, 0.0], [10.0, 10.0], card(0.0));
        h2.clip(&s2, SCREEN, 0);
        s2.place(b).unwrap().at = [100.0, 0.0];
        h2.clip(&s2, SCREEN, 0);
        s2.place(b).unwrap().at = [200.0, 0.0];
        let two = h2.clip(&s2, SCREEN, 2).unwrap();
        assert!(two.contains(&Rect::new(0.0, 0.0, 10.0, 10.0)), "{two:?}");
        assert_eq!(h.clip(&s, SCREEN, 9), None, "older than the history: everything");
    }

    #[test]
    fn shadows_are_layers_of_beautiful_mode() {
        let mut s = Scene::new(Mode::Beautiful);
        let sh = s.add([0.0, 0.0], [100.0, 100.0], Paint::Shadow { radius: 10.0, blur: 4.0 });
        assert_eq!(s.get(sh).unwrap().extent(Mode::Beautiful), Rect::new(-12.0, -12.0, 124.0, 124.0));
        assert_eq!(s.record().len(), 1);
        s.mode = Mode::Minimal;
        assert!(s.record().is_empty());
    }

    #[test]
    fn a_group_stands_for_its_members_and_a_whole_one_is_recorded_and_covers_as_them() {
        let mut s = Scene::new(Mode::Beautiful);
        let back = s.add([0.0, 0.0], [200.0, 200.0], card(0.0));
        let g = s.add([10.0, 10.0], [100.0, 100.0], Paint::Group);
        let a = s.add([10.0, 10.0], [100.0, 100.0], card(8.0));
        let b = s.add([20.0, 20.0], [40.0, 40.0], card(4.0));
        for m in [a, b] {
            s.place(m).unwrap().group = Some(g);
        }
        let ids = |s: &Scene| s.record().iter().map(|d| d.id).collect::<Vec<_>>();
        // Fading: the group alone, hiding nothing.
        s.place(g).unwrap().opacity = 0.5;
        assert_eq!(ids(&s), [back, g]);
        assert_eq!(s.cover_of(g, s.get(g).unwrap()), None);
        // Whole: recorded as its members (the same pixels), covering what its largest opaque member covers.
        s.place(g).unwrap().opacity = 1.0;
        assert_eq!(ids(&s), [back, a, b]);
        assert_eq!(s.cover_of(g, s.get(g).unwrap()), s.get(a).unwrap().cover());
        let whole = s.record();
        // Split (not live): the members on their own, recorded alike: nothing to redraw.
        s.place(g).unwrap().live = false;
        assert_eq!(ids(&s), [back, a, b]);
        assert!(damage(&whole, &s.record(), Rect::new(0.0, 0.0, 200.0, 200.0)).is_empty());
        // A glass member is not the same pixels in the group (its stand-in) and out of it (glass): the split
        // redraws it, and only it.
        let pane = s.add(
            [120.0, 120.0],
            [60.0, 40.0],
            Paint::Glass { tint: [1.0, 1.0, 1.0, 0.2], radius: 8.0, blur: 4.0, bend: 2.0 },
        );
        s.place(pane).unwrap().group = Some(g);
        s.place(g).unwrap().live = true;
        s.place(g).unwrap().size = [180.0, 180.0];
        let whole = s.record();
        s.place(g).unwrap().live = false;
        let d = damage(&whole, &s.record(), Rect::new(0.0, 0.0, 200.0, 200.0));
        assert!(!d.is_empty(), "the pane becomes glass");
        assert!(d.iter().all(|r| !r.intersects(&Rect::new(10.0, 10.0, 50.0, 50.0))), "the cards are untouched: {d:?}");
        s.remove(pane);
        // A member changing changes what the group holds.
        s.place(g).unwrap().live = true;
        let held = s.version_of(g, s.get(g).unwrap());
        s.place(b).unwrap().at = [30.0, 20.0];
        assert_ne!(s.version_of(g, s.get(g).unwrap()), held);
    }

    #[test]
    fn a_group_holds_only_the_members_it_draws_so_others_coming_and_going_leave_it_current() {
        let mut s = Scene::new(Mode::Beautiful);
        let g = s.add([0.0, 0.0], [100.0, 100.0], Paint::Group);
        let row = |s: &mut Scene, y: f32| {
            let r = s.add([10.0, y], [80.0, 30.0], card(4.0));
            s.place(r).unwrap().group = Some(g);
            r
        };
        let (shown, below) = (row(&mut s, 10.0), row(&mut s, 400.0));
        let version = |s: &Scene| s.version_of(g, s.get(g).unwrap());
        let drawn = |s: &Scene| s.drawn_members(g, s.get(g).unwrap()).map(|(m, _)| m).collect::<Vec<_>>();
        assert_eq!(drawn(&s), [shown]);
        let held = version(&s);
        // A row outside its box (a lazy list's, below the screen) dropped, another built: nothing it shows changed.
        s.remove(below);
        row(&mut s, 600.0);
        assert_eq!(version(&s), held);
        // One cut away by its clip doesn't count either; one moving into the box does.
        let clipped = row(&mut s, 50.0);
        s.place(clipped).unwrap().clip = Some(Rect::new(0.0, 300.0, 100.0, 40.0));
        assert_eq!(version(&s), held);
        s.place(clipped).unwrap().clip = None;
        assert_eq!(drawn(&s), [shown, clipped]);
        assert_ne!(version(&s), held);
    }

    #[test]
    fn rects_contain_rects() {
        let a = Rect::new(0.0, 0.0, 100.0, 100.0);
        assert!(a.contains(&Rect::new(10.0, 10.0, 90.0, 90.0)));
        assert!(!a.contains(&Rect::new(10.0, 10.0, 91.0, 90.0)));
        assert_eq!(Rect::new(0.5, 0.5, 10.0, 10.0).inner(), Rect::new(1.0, 1.0, 9.0, 9.0));
    }

    #[test]
    fn covers_are_opaque_insides() {
        let mut s = Scene::new(Mode::Beautiful);
        let c = s.add([10.0, 10.0], [100.0, 100.0], card(8.0));
        let cover = s.get(c).unwrap().cover().unwrap();
        assert!(cover.x >= 10.0 + 0.293 * 10.0 && cover.w < 100.0, "inside the corners: {cover:?}");
        s.place(c).unwrap().opacity = 0.9;
        assert_eq!(s.get(c).unwrap().cover(), None, "fading layers hide nothing");
        let sh = s.add([0.0, 0.0], [10.0, 10.0], Paint::Shadow { radius: 2.0, blur: 2.0 });
        assert_eq!(s.get(sh).unwrap().cover(), None);
    }

    #[test]
    fn big_or_reordered_changes() {
        let mut s = Scene::new(Mode::Minimal);
        let bg = s.add([0.0, 0.0], [720.0, 1560.0], card(0.0));
        let f0 = s.record();
        s.set_paint(bg, card(1.0));
        assert_eq!(damage(&f0, &s.record(), SCREEN), [SCREEN]);
        // A layer under another goes away: only its own place changes.
        let mut s = Scene::new(Mode::Minimal);
        let x = s.add([0.0, 0.0], [10.0, 10.0], card(0.0));
        let y = s.add([100.0, 100.0], [10.0, 10.0], card(0.0));
        let f0 = s.record();
        s.remove(x);
        assert_eq!(damage(&f0, &s.record(), SCREEN), [Rect::new(0.0, 0.0, 10.0, 10.0)]);
        // Two layers swap order: both are redrawn.
        let z = s.add([200.0, 200.0], [10.0, 10.0], card(0.0));
        let f1 = s.record();
        s.layers.swap(0, 1);
        assert_eq!(damage(&f1, &s.record(), SCREEN).len(), 2);
        let _ = (y, z);
    }
}

#[cfg(test)]
mod glass_tier_tests {
    use super::GlassTier;

    const P: u64 = 16_666_667;

    #[test]
    fn steady_overruns_pick_the_simpler_glass_and_long_room_gives_the_full_one_back() {
        let mut t = GlassTier::default();
        // A frame over now and then (a wake, a new page) keeps the full glass.
        for i in 0..600 {
            let ns = if i % 20 == 0 { P } else { P / 2 };
            assert_eq!(t.frame(ns, P), None, "frame {i}");
        }
        // Over the budget on every fifth frame: the simpler glass, said once.
        let changes: Vec<_> = (0..60).filter_map(|i| t.frame(if i % 5 == 0 { P } else { P * 6 / 10 }, P)).collect();
        assert_eq!(changes, [true]);
        assert!(t.lite());
        // Room for 9.9 s is not enough; a frame without room starts the count again.
        for _ in 0..599 {
            assert_eq!(t.frame(P / 3, P), None);
        }
        assert_eq!(t.frame(P * 6 / 10, P), None);
        for _ in 0..599 {
            assert_eq!(t.frame(P / 3, P), None);
        }
        assert_eq!(t.frame(P / 3, P), Some(false));
        assert!(!t.lite());
        assert_eq!(t.frame(P, 0), None, "no period known: no choice");
    }
}
