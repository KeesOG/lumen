//! An app's UI as the shell keeps it (D49 (3)): the retained tree of nodes the app builds and edits over its
//! connection, checked against limits, and turned into toolkit views at each Commit. Everything here comes from
//! another process: foreign bytes (CLAUDE.md). A message that breaks a rule is a protocol error and ends the app.

use appproto::Msg;
use std::collections::HashMap;
use std::rc::Rc;
use ui::{Align, Cross, Fonts, Main, Size, View, column, row, stack, text};

/// Limits of one app's tree.
pub const MAX_NODES: usize = 4096;
pub const MAX_DEPTH: usize = 64;
pub const MAX_TEXT: usize = 4096;
/// Keys of an app's views: this bit and the node's id, apart from the shell's own keys.
pub const KEY_BASE: u64 = 1 << 40;

#[derive(Clone, Debug, Default)]
struct Node {
    parent: u32,
    depth: usize,
    children: Vec<u32>,
    axis: u8,
    cross: u8,
    main: u8,
    width: (u8, f32),
    height: (u8, f32),
    padding: [f32; 4],
    spacing: f32,
    scroll: bool,
    fill: Option<Fill>,
    label: Option<Label>,
    tap: Option<u32>,
    look: Option<(f32, f32)>,
    /// How changes of the node and its children move, if the app named a spring token.
    spring: Option<style::Motion>,
    /// Shows the app's own pixels (D65), this many each way; the node's box is that size.
    surface: Option<(u32, u32)>,
    /// The state the app says the node is in (K1 step 2): passed to the children, drawn by the system.
    disabled: bool,
    selected: bool,
}

/// The state a node's parents pass down to it.
#[derive(Clone, Copy, Default)]
struct Passed {
    disabled: bool,
    selected: bool,
}

/// A card: raw values, and the style tokens that take their place where the app named one this system knows
/// (D110). A token is resolved when the tree becomes views, so a change of style restyles the app with no word to
/// it.
#[derive(Clone, Debug)]
struct Fill {
    color: u32,
    radius: f32,
    elevation: f32,
    role: Option<style::Role>,
    radius_role: Option<style::Radius>,
    elevation_role: Option<style::Elevation>,
}

#[derive(Clone, Debug)]
struct Label {
    text: String,
    size: f32,
    color: u32,
    align: u8,
    bold: bool,
    role: Option<style::Role>,
    style: Option<style::TextRole>,
}

/// A token from its wire number: 0 is "the raw value", n is token n - 1; a number past the tokens this system
/// knows (a newer app) is the raw value too.
fn token<T>(n: u8, from: fn(u8) -> Option<T>) -> Option<T> {
    n.checked_sub(1).and_then(from)
}

/// The tree as edited so far, and as last committed (what is shown).
pub struct Tree {
    nodes: HashMap<u32, Node>,
    shown: Rc<HashMap<u32, Node>>,
    pub commits: u32,
    /// Pixels per unit: a surface's box in units.
    pub unit: f32,
}

/// Shown nodes, ready to become views, with the newest frame of each surface.
#[derive(Clone)]
pub struct Shown {
    nodes: Rc<HashMap<u32, Node>>,
    pub frames: HashMap<u32, render::Pixels>,
    unit: f32,
}

/// Units, kept to what a screen can hold (NaN and infinities are 0).
fn units(v: f32, max: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, max) } else { 0.0 }
}

fn rgba(c: u32) -> [f32; 4] {
    [
        (c >> 24) as f32 / 255.0,
        (c >> 16 & 0xff) as f32 / 255.0,
        (c >> 8 & 0xff) as f32 / 255.0,
        (c & 0xff) as f32 / 255.0,
    ]
}

impl Default for Tree {
    fn default() -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(0, Node { cross: 3, ..Default::default() });
        Tree { shown: Rc::new(nodes.clone()), nodes, commits: 0, unit: 1.0 }
    }
}

impl Tree {
    fn node(&mut self, id: u32) -> Result<&mut Node, String> {
        self.nodes.get_mut(&id).ok_or_else(|| format!("no node {id}"))
    }

    /// Applies one message from the app. `Ok(true)`: a Commit (show the tree).
    pub fn apply(&mut self, m: Msg) -> Result<bool, String> {
        match m {
            Msg::Hello(_) => return Err("hello twice".into()),
            Msg::Node(n) => {
                if n.id == 0 || self.nodes.contains_key(&n.id) {
                    return Err(format!("node id {} is 0 or in use", n.id));
                }
                if self.nodes.len() >= MAX_NODES {
                    return Err(format!("more than {MAX_NODES} nodes"));
                }
                let p = self.node(n.parent)?;
                let depth = p.depth.saturating_add(1);
                if depth > MAX_DEPTH {
                    return Err(format!("deeper than {MAX_DEPTH}"));
                }
                let at = (n.index as usize).min(p.children.len());
                p.children.insert(at, n.id);
                self.nodes.insert(n.id, Node { parent: n.parent, depth, ..Default::default() });
            }
            Msg::Remove(r) => {
                if r.id == 0 {
                    return Err("the root cannot go".into());
                }
                let parent = self.node(r.id)?.parent;
                self.node(parent)?.children.retain(|&c| c != r.id);
                let mut gone = vec![r.id];
                while let Some(id) = gone.pop() {
                    if let Some(n) = self.nodes.remove(&id) {
                        gone.extend(n.children);
                    }
                }
            }
            Msg::Layout(l) => {
                let n = self.node(l.id)?;
                if l.axis > 2 || l.cross > 3 || l.main > 3 || l.width_kind > 2 || l.height_kind > 2 {
                    return Err("layout value out of range".into());
                }
                let p = match l.padding.as_slice() {
                    [] => [0.0; 4],
                    [a] => [*a; 4],
                    [a, b, c, d] => [*a, *b, *c, *d],
                    _ => return Err("padding takes 0, 1 or 4 values".into()),
                };
                (n.axis, n.cross, n.main) = (l.axis, l.cross, l.main);
                n.width = (l.width_kind, units(l.width, 10_000.0));
                n.height = (l.height_kind, units(l.height, 10_000.0));
                n.padding = p.map(|v| units(v, 1000.0));
                n.spacing = units(l.spacing, 1000.0);
                n.scroll = l.scroll;
            }
            Msg::Fill(f) => {
                self.node(f.id)?.fill = Some(Fill {
                    color: f.color,
                    radius: units(f.radius, 1000.0),
                    elevation: units(f.elevation, 64.0),
                    role: token(f.role, style::Role::from_u8),
                    radius_role: token(f.radius_role, style::Radius::from_u8),
                    elevation_role: token(f.elevation_role, style::Elevation::from_u8),
                });
            }
            Msg::Label(l) => {
                if l.text.len() > MAX_TEXT {
                    return Err(format!("text longer than {MAX_TEXT} bytes"));
                }
                if l.align > 2 || l.weight > 1 {
                    return Err("label value out of range".into());
                }
                let size = units(l.size, 200.0).max(1.0);
                self.node(l.id)?.label = Some(Label {
                    text: l.text,
                    size,
                    color: l.color,
                    align: l.align,
                    bold: l.weight == 1,
                    role: token(l.role, style::Role::from_u8),
                    style: token(l.style, style::TextRole::from_u8),
                });
            }
            Msg::Tap(t) => self.node(t.id)?.tap = (t.tag != 0).then_some(t.tag),
            Msg::Look(l) => {
                let n = self.node(l.id)?;
                n.look = Some((units(l.opacity, 1.0), units(l.scale, 4.0)));
                n.spring = token(l.spring, style::Motion::from_u8);
            }
            Msg::State(st) => {
                let n = self.node(st.id)?;
                (n.disabled, n.selected) = (st.disabled, st.selected);
            }
            Msg::Surface(f) => self.node(f.id)?.surface = crate::surface::size(f.width, f.height)?,
            Msg::Commit(_) => {
                self.shown = Rc::new(self.nodes.clone());
                self.commits = self.commits.wrapping_add(1);
                return Ok(true);
            }
            m => return Err(format!("message {} is not for the system", m.id())),
        }
        Ok(false)
    }

    /// An empty tree for a screen of `unit` pixels per unit.
    pub fn new(unit: f32) -> Tree {
        Tree { unit, ..Tree::default() }
    }

    pub fn shown(&self) -> Shown {
        Shown { nodes: self.shown.clone(), frames: HashMap::new(), unit: self.unit }
    }

    /// Whether node `id` exists (as edited so far).
    pub fn has(&self, id: u32) -> bool {
        self.nodes.contains_key(&id)
    }
}

impl Shown {
    /// The committed tree as views in the style `st`: tokens the app named become that style's values. A tap on
    /// a node with a tag sends `tap(tag)`.
    pub fn view<M: Clone>(&self, st: &style::Style, fonts: &Fonts, tap: &impl Fn(u32) -> M) -> View<M> {
        self.build(0, Passed::default(), st, fonts, tap)
    }

    fn build<M: Clone>(
        &self,
        id: u32,
        from: Passed,
        st: &style::Style,
        fonts: &Fonts,
        tap: &impl Fn(u32) -> M,
    ) -> View<M> {
        use style::Role;
        let Some(n) = self.nodes.get(&id) else { return stack(vec![]) };
        // Disabled is drawn once, at the node that says it (its opacity covers the children).
        let here = Passed { disabled: from.disabled || n.disabled, selected: from.selected || n.selected };
        // Depth is bounded by MAX_DEPTH, so this recursion is too.
        let kids = n.children.iter().map(|&c| self.build(c, here, st, fonts, tap)).collect();
        let mut v = match n.axis {
            1 => row(kids),
            2 => stack(kids),
            _ => column(kids),
        };
        if let Some(l) = &n.label {
            let a = [Align::Start, Align::Center, Align::End][usize::from(l.align).min(2)];
            let (size, weight) = match l.style {
                Some(t) => (st.text(t).size, st.text(t).weight),
                None => (l.size, if l.bold { 600 } else { 400 }),
            };
            // On a selected card, text in a surface colour (or a raw one) takes the soft accent's ink; a role
            // that means something of its own (danger, the accent) stays.
            let surface_ink =
                matches!(l.role, None | Some(Role::OnSurface | Role::OnSurfaceDim | Role::OnSurfaceFaint));
            let color = match l.role {
                _ if here.selected && surface_ink => st.color(Role::OnAccentSoft),
                Some(r) => st.color(r),
                None => rgba(l.color),
            };
            let mut t = text(l.text.clone(), fonts.weight(weight), size).color(color).align(a);
            t.children = v.children;
            v = t;
        }
        let size = |(k, x): (u8, f32)| match k {
            1 => Size::Fixed(x),
            2 => Size::Grow(x),
            _ => Size::Auto,
        };
        v = v
            .cross([Cross::Start, Cross::Center, Cross::End, Cross::Stretch][usize::from(n.cross).min(3)])
            .main([Main::Start, Main::Center, Main::End, Main::Between][usize::from(n.main).min(3)])
            .width(size(n.width))
            .height(size(n.height))
            .padding_each(n.padding[0], n.padding[1], n.padding[2], n.padding[3])
            .spacing(n.spacing)
            .key(KEY_BASE | u64::from(id));
        if n.scroll {
            v = v.scroll();
        }
        if let Some((w, h)) = n.surface {
            let u = if self.unit > 0.0 { self.unit } else { 1.0 };
            v = v.width(Size::Fixed(w as f32 / u)).height(Size::Fixed(h as f32 / u));
            if let Some(p) = self.frames.get(&id) {
                v = v.pixels(p.clone());
            }
        }
        if let Some(f) = &n.fill {
            let color =
                if n.selected { st.color(Role::AccentSoft) } else { f.role.map_or(rgba(f.color), |r| st.color(r)) };
            v = v.fill(
                color,
                f.radius_role.map_or(f.radius, |r| st.radius(r)),
                f.elevation_role.map_or(f.elevation, |e| st.elevation(e)),
            );
        }
        if let Some(m) = n.spring {
            v = v.spring(st.spring(m).into());
        }
        let (o, s) = n.look.unwrap_or((1.0, 1.0));
        let o = if n.disabled && !from.disabled { o * style::DISABLED } else { o };
        if n.look.is_some() || o != 1.0 {
            v = v.opacity(o).scale(s);
        }
        if let Some(t) = n.tap {
            v = v.on_tap(tap(t));
        }
        // Disabled: the toolkit lets no tap reach the node or anything under it, whatever the app asked, and
        // none falls through to what is behind (the window's "tap to go back").
        v = v.disabled(n.disabled);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use appproto::{Commit, Label, Layout, Node as N, Remove, Tap};

    fn fonts() -> Fonts {
        let f = || {
            ui::FontRef::new(
                text::Font::new(include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf").to_vec()).unwrap(),
            )
        };
        Fonts { regular: f(), semibold: f() }
    }

    /// An app that names tokens is drawn in whatever style the user has, and again in another with no word
    /// from the app; raw values stay as sent; a token number of a newer system falls back to the raw value.
    #[test]
    fn tokens_follow_the_style_and_raw_values_stay() {
        use appproto::{Fill as F, Look};
        use style::{Choices, Elevation, Motion, Radius, Role, TextRole, Theme};
        let mut t = Tree::default();
        for id in 1..=4 {
            t.apply(node(id, 0)).unwrap();
        }
        let role = |r: Role| r as u8 + 1;
        t.apply(Msg::Fill(F {
            id: 1,
            color: 0x11223344,
            radius: 3.0,
            elevation: 1.0,
            role: role(Role::Surface),
            radius_role: Radius::L as u8 + 1,
            elevation_role: Elevation::High as u8 + 1,
        }))
        .unwrap();
        let label = Label { id: 1, text: "hi".into(), size: 40.0, color: 0xff0000ff, ..Default::default() };
        t.apply(Msg::Label(Label { role: role(Role::OnSurface), style: TextRole::Body as u8 + 1, ..label.clone() }))
            .unwrap();
        t.apply(Msg::Look(Look { id: 1, opacity: 1.0, scale: 1.0, spring: Motion::EffectsFast as u8 + 1 })).unwrap();
        // Raw.
        t.apply(Msg::Fill(F { id: 2, color: 0x11223344, radius: 3.0, elevation: 1.0, ..Default::default() })).unwrap();
        t.apply(Msg::Label(Label { id: 2, ..label.clone() })).unwrap();
        // Token numbers this system does not have: the raw values beside them.
        t.apply(Msg::Fill(F {
            id: 3,
            color: 0x11223344,
            radius: 3.0,
            elevation: 1.0,
            role: 250,
            radius_role: 250,
            elevation_role: 250,
        }))
        .unwrap();
        t.apply(Msg::Label(Label { id: 3, role: 250, style: 250, ..label })).unwrap();
        t.apply(Msg::Look(Look { id: 3, opacity: 1.0, scale: 1.0, spring: 250 })).unwrap();
        t.apply(Msg::Commit(Commit { frame: 1 })).unwrap();

        let theme = Theme::default();
        let dark = theme.resolve(&Choices::default(), None);
        let light = theme.resolve(&Choices { dark: false, text_scale: 1.5, ..Choices::default() }, None);
        let shown = t.shown();
        for st in [&dark, &light] {
            let v = shown.view(st, &fonts(), &|t| t);
            let (a, b, c) = (&v.children[0], &v.children[1], &v.children[2]);
            let f = a.fill.unwrap();
            assert_eq!(f.color, st.color(Role::Surface));
            assert_eq!((f.radius, f.elevation), (st.radius(Radius::L), st.elevation(Elevation::High)));
            let l = a.label.as_ref().unwrap();
            assert_eq!((l.color, l.size), (st.color(Role::OnSurface), st.text(TextRole::Body).size));
            assert_eq!(a.spring, Some(st.spring(Motion::EffectsFast).into()));
            for raw in [b, c] {
                let f = raw.fill.unwrap();
                assert_eq!((f.color, f.radius, f.elevation), (rgba(0x11223344), 3.0, 1.0));
                let l = raw.label.as_ref().unwrap();
                assert_eq!((l.color, l.size), ([1.0, 0.0, 0.0, 1.0], 40.0));
                assert_eq!(raw.spring, None);
            }
        }
        assert_ne!(dark.color(Role::Surface), light.color(Role::Surface));
        assert_eq!(light.text(TextRole::Body).size, 22.5);
    }

    /// Disabled: dimmed once (not again for each child), no taps under it; selected: the soft accent card and
    /// its ink on surface text, while text in a role of its own keeps it. A later State undoes both.
    #[test]
    fn states_are_drawn_by_the_system_and_pass_to_the_children() {
        use appproto::{Fill as F, State};
        use style::Role;
        let mut t = Tree::default();
        t.apply(node(1, 0)).unwrap();
        t.apply(node(2, 1)).unwrap();
        t.apply(node(3, 1)).unwrap();
        t.apply(Msg::Fill(F { id: 1, role: Role::Surface as u8 + 1, ..Default::default() })).unwrap();
        let label =
            |id, role: Role| Label { id, text: "x".into(), size: 10.0, role: role as u8 + 1, ..Default::default() };
        t.apply(Msg::Label(label(2, Role::OnSurface))).unwrap();
        t.apply(Msg::Label(label(3, Role::Danger))).unwrap();
        for id in 1..=3 {
            t.apply(Msg::Tap(Tap { id, tag: id })).unwrap();
        }
        let st = style::Style::default();
        let view = |t: &mut Tree| {
            t.apply(Msg::Commit(Commit { frame: 1 })).unwrap();
            t.shown().view(&st, &fonts(), &|t| t)
        };
        t.apply(Msg::State(State { id: 1, disabled: true, selected: false })).unwrap();
        let v = view(&mut t);
        let card = &v.children[0];
        assert_eq!(card.opacity, style::DISABLED);
        assert!(card.children.iter().all(|c| c.opacity == 1.0), "dimmed once, at the node that said it");
        assert!(card.disabled, "the toolkit keeps taps from it and from what is under it");

        t.apply(Msg::State(State { id: 1, disabled: false, selected: true })).unwrap();
        let v = view(&mut t);
        let card = &v.children[0];
        assert_eq!(card.fill.unwrap().color, st.color(Role::AccentSoft));
        assert_eq!(card.children[0].label.as_ref().unwrap().color, st.color(Role::OnAccentSoft));
        assert_eq!(card.children[1].label.as_ref().unwrap().color, st.color(Role::Danger));
        assert!(!card.disabled && card.opacity == 1.0);

        t.apply(Msg::State(State { id: 1, disabled: false, selected: false })).unwrap();
        let v = view(&mut t);
        assert_eq!(v.children[0].fill.unwrap().color, st.color(Role::Surface));
        assert!(t.apply(Msg::State(State { id: 99, disabled: true, selected: false })).is_err(), "no node 99");
    }

    fn node(id: u32, parent: u32) -> Msg {
        Msg::Node(N { id, parent, index: u32::MAX })
    }

    #[test]
    fn a_surface_fixes_its_node_box_and_bad_sizes_are_refused() {
        use appproto::Surface;
        let mut t = Tree::new(2.0);
        t.apply(node(1, 0)).unwrap();
        assert!(t.apply(Msg::Surface(Surface { id: 9, width: 10, height: 10 })).is_err(), "no node 9");
        assert!(t.apply(Msg::Surface(Surface { id: 1, width: 5000, height: 10 })).is_err());
        t.apply(Msg::Surface(Surface { id: 1, width: 200, height: 100 })).unwrap();
        t.apply(Msg::Commit(Commit { frame: 1 })).unwrap();
        let v = t.shown().view(&style::Style::default(), &fonts(), &|t| t);
        let s = &v.children[0];
        assert_eq!((s.width, s.height), (Size::Fixed(100.0), Size::Fixed(50.0)));
        assert!(s.pixels.is_none(), "no frame presented yet");
    }

    #[test]
    fn edits_show_only_at_commit() {
        let mut t = Tree::default();
        t.apply(node(1, 0)).unwrap();
        t.apply(Msg::Label(Label { id: 1, text: "hi".into(), size: 20.0, ..Default::default() })).unwrap();
        t.apply(Msg::Tap(Tap { id: 1, tag: 5 })).unwrap();
        assert_eq!(t.shown().nodes.len(), 1, "nothing shown before the commit");
        assert!(t.apply(Msg::Commit(Commit { frame: 1 })).unwrap());
        let shown = t.shown();
        assert_eq!(shown.nodes.len(), 2);
        let v = shown.view(&style::Style::default(), &fonts(), &|tag| tag);
        assert_eq!(v.children.len(), 1);
        assert_eq!(v.children[0].on_tap, Some(5));
        assert_eq!(v.children[0].key, Some(KEY_BASE | 1));
    }

    #[test]
    fn rule_breaking_messages_are_errors() {
        let mut t = Tree::default();
        assert!(t.apply(node(0, 0)).is_err(), "id 0");
        assert!(t.apply(node(1, 9)).is_err(), "no parent");
        t.apply(node(1, 0)).unwrap();
        assert!(t.apply(node(1, 0)).is_err(), "id in use");
        assert!(t.apply(Msg::Remove(Remove { id: 0 })).is_err(), "the root");
        let long = "x".repeat(MAX_TEXT + 1);
        assert!(t.apply(Msg::Label(Label { id: 1, text: long, ..Default::default() })).is_err());
        assert!(t.apply(Msg::Layout(Layout { id: 1, axis: 9, ..Default::default() })).is_err());
        assert!(t.apply(Msg::Layout(Layout { id: 1, padding: vec![1.0, 2.0], ..Default::default() })).is_err());
        let l = Layout { id: 1, width_kind: 1, width: f32::NAN, spacing: f32::INFINITY, ..Default::default() };
        t.apply(Msg::Layout(l)).unwrap();
        assert_eq!(t.nodes[&1].width, (1, 0.0));
        assert_eq!(t.nodes[&1].spacing, 0.0);
        assert!(t.apply(Msg::Tapped(appproto::Tapped { tag: 1 })).is_err(), "a system message");
    }

    #[test]
    fn depth_and_count_are_bounded_and_remove_takes_the_subtree() {
        let mut t = Tree::default();
        for id in 1..=MAX_DEPTH as u32 {
            t.apply(node(id, id - 1)).unwrap();
        }
        assert!(t.apply(node(1000, MAX_DEPTH as u32)).is_err(), "too deep");
        t.apply(Msg::Remove(Remove { id: 1 })).unwrap();
        assert_eq!(t.nodes.len(), 1, "the whole chain went");
        for id in 1..MAX_NODES as u32 {
            t.apply(node(id, 0)).unwrap();
        }
        assert!(t.apply(node(MAX_NODES as u32, 0)).is_err(), "too many");
    }
}
