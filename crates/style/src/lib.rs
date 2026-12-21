//! Lumen's system style (D110). One style for the whole system, as data: **tokens** with a type (a colour role,
//! a text style, a space, a radius, an elevation, a spring) that the shell, the PIN screen and every app name
//! instead of picking values of their own, and **choices** the user makes (dark or light, accent, contrast, text
//! size, roundness, motion). [`Theme::resolve`] turns both into a [`Style`]: plain values, ready to draw with.
//!
//! The model is the Design Tokens Community Group's (typed tokens, aliases, modifiers); the file is our own line
//! format with our own strict reader ([`Sheet::read`]): a theme file is foreign bytes.
//!
//! Colours come from two tints (neutral and accent: a hue and a chroma) through OKLCH, with every text pair
//! brought to its WCAG contrast by construction; a file may override single roles, and an override that breaks
//! a pair is refused when read and dropped when the user's choices (high contrast) make it break.
//!
//! No crates (D14), no `unsafe`, no code here that panics on what a file holds.

pub mod color;
mod file;

pub use color::{Color, contrast};
pub use file::{Error, MAX_FILE, Sheet, What};

/// Declares a token enum with its file names: `ALL`, `COUNT`, `name`, `from_name`, `from_u8` (the app
/// protocol's number of a token is its place here: append, never reorder).
macro_rules! tokens {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident = $s:literal,)+ }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u8)]
        pub enum $name { $($(#[$vm])* $v,)+ }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v,)+];
            pub const COUNT: usize = Self::ALL.len();
            /// The token's name in a theme file.
            pub const fn name(self) -> &'static str {
                match self { $($name::$v => $s,)+ }
            }
            pub fn from_name(s: &str) -> Option<$name> {
                Self::ALL.iter().copied().find(|t| t.name() == s)
            }
            pub fn from_u8(n: u8) -> Option<$name> {
                Self::ALL.get(n as usize).copied()
            }
        }
    };
}

tokens! {
    /// What a colour is for. An app names the role; the system gives the colour of the user's theme.
    Role {
        /// The page behind everything.
        Background = "background",
        /// A card or a row on the page.
        Surface = "surface",
        /// What floats over the page: a sheet, a dialog, a menu.
        SurfaceRaised = "surface_raised",
        /// What is set into the page: a text field, a track, a well.
        SurfaceSunken = "surface_sunken",
        /// Text and icons on any surface.
        OnSurface = "on_surface",
        /// Second-rank text: a row's detail line, a caption.
        OnSurfaceDim = "on_surface_dim",
        /// Hints and what is switched off (3:1 only: not for text that must be read).
        OnSurfaceFaint = "on_surface_faint",
        /// Hairlines and borders.
        Outline = "outline",
        /// The user's accent: the main button, a switch that is on, a link, a selection. Readable as text on
        /// every surface too.
        Accent = "accent",
        /// Text and icons on the accent.
        OnAccent = "on_accent",
        /// A quiet accent: a chosen row, a tinted button.
        AccentSoft = "accent_soft",
        OnAccentSoft = "on_accent_soft",
        /// It went well, it is on, it is safe. As a fill or as text on a surface.
        Positive = "positive",
        OnPositive = "on_positive",
        /// Look at this.
        Warning = "warning",
        OnWarning = "on_warning",
        /// It failed, it deletes, it cannot be undone.
        Danger = "danger",
        OnDanger = "on_danger",
        /// The veil over the page under a sheet.
        Scrim = "scrim",
        /// A translucent pane over the wallpaper (the home screen, the lock screen).
        Glass = "glass",
        /// A pane over the wallpaper that must stand out: a key, a chosen tile.
        GlassStrong = "glass_strong",
        /// Text and icons over the wallpaper or on glass.
        OnGlass = "on_glass",
        OnGlassDim = "on_glass_dim",
        /// The veil a pressed surface gets.
        Press = "press",
        /// A faint pane on any surface: a row in a sheet, a quiet button.
        Veil = "veil",
    }
}

tokens! {
    /// The type scale.
    TextRole {
        /// A number or a word that is the screen: a timer, a result.
        Display = "display",
        /// A page's title.
        Title = "title",
        /// A section, a dialog's title.
        Heading = "heading",
        /// A card's title, a lead line.
        Subheading = "subheading",
        /// Reading text set large: a message, a note.
        BodyLarge = "body_large",
        /// The text of rows and paragraphs.
        Body = "body",
        /// Buttons, tabs, field names.
        Label = "label",
        /// A row's detail line, a time stamp.
        Caption = "caption",
        /// The smallest text there is: a badge, a legal line.
        Small = "small",
    }
}

tokens! {
    /// Distances: padding and gaps.
    Space {
        Xxs = "xxs",
        Xs = "xs",
        S = "s",
        M = "m",
        L = "l",
        Xl = "xl",
        Xxl = "xxl",
    }
}

tokens! {
    /// Corner radii.
    Radius {
        /// A badge, a key.
        Xs = "xs",
        /// A field, a small button.
        S = "s",
        /// A button, a row.
        M = "m",
        /// A card.
        L = "l",
        /// A sheet, a dialog.
        Xl = "xl",
        /// A pill or a circle: half the shorter side, whatever the size. Not changed by a file or by roundness.
        Full = "full",
    }
}

tokens! {
    /// How far a surface floats over what is under it (its shadow).
    Elevation {
        None = "none",
        /// A card.
        Low = "low",
        /// A menu, a dragged thing.
        Mid = "mid",
        /// A sheet, a dialog.
        High = "high",
    }
}

tokens! {
    /// Spring tokens. **Spatial** springs move and resize things and may overshoot; **effects** springs change
    /// opacity and colour and never do.
    Motion {
        /// Small things: a switch's knob, a pressed button.
        SpatialFast = "spatial_fast",
        /// The default: a card, a row, a page part.
        Spatial = "spatial",
        /// The whole screen: a page, a sheet.
        SpatialSlow = "spatial_slow",
        EffectsFast = "effects_fast",
        Effects = "effects",
        EffectsSlow = "effects_slow",
    }
}

impl Motion {
    pub const fn is_spatial(self) -> bool {
        matches!(self, Motion::SpatialFast | Motion::Spatial | Motion::SpatialSlow)
    }
}

/// [`Radius::Full`] as a number: the renderer rounds a corner by at most half the shorter side.
pub const FULL: f32 = 4096.0;

/// The night colour of the screens before the home screen (init's welcome and PIN screens, the shell's first
/// start): one look across that seam (D106), and what stands in for the wallpaper where it is not drawn. What
/// is on it is drawn with the dark style's glass roles.
pub const NIGHT: Color = [0.085, 0.06, 0.19, 1.0];

/// The smallest side of anything a finger is meant to hit, in units (WCAG 2.2 asks 24 for AA, 44 for AAA).
pub const TOUCH_MIN: f32 = 48.0;
/// Living glass (D121): how far what lies behind a pane is blurred, and how far its edge bends it, in units.
/// Clear rather than frosted: what lies behind stays readable, and the bend at the edge shows on it.
pub const GLASS: [f32; 2] = [12.0, 14.0];

/// How much of its opacity a disabled control keeps (the same in every app and the system, K1 step 2): plainly
/// out of reach, still readable.
pub const DISABLED: f32 = 0.38;

/// A text style: the size in units, the weight (100 to 900; 400 is regular) and the line height as a multiple
/// of the size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub size: f32,
    pub weight: u16,
    pub line: f32,
}

/// What a motion feels like (D124): one short pulse of the phone's motor, made from the motion's own spring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pulse {
    /// How long (ms).
    pub ms: u16,
    /// How strong, 0 to 1 (a motor that is only on or off ignores it).
    pub strength: f32,
}

/// The pulse of the slowest spring a theme may be expected to have (s of response): full strength.
const PULSE_FULL: f32 = 0.55;

/// A spring: the period of the undamped spring in seconds, and its damping ratio (1: no overshoot). The
/// toolkit's own spring has the same two numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub response: f32,
    pub damping: f32,
}

/// A hue (degrees) and how much of it (OKLCH chroma) a family of colours is made from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tint {
    pub hue: f32,
    pub chroma: f32,
}

/// What the user chose. The last four are **access choices**: no theme and no app overrides them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choices {
    pub dark: bool,
    /// The accent's hue in degrees; None: the theme's.
    pub accent: Option<f32>,
    /// Text pairs at 7:1 and stronger lines.
    pub high_contrast: bool,
    /// Multiplies every text size; kept inside [`TEXT_SCALE`].
    pub text_scale: f32,
    /// Multiplies every radius but `Full`; kept inside [`ROUNDNESS`].
    pub roundness: f32,
    /// Things change place quickly and without overshoot ([`REDUCED`]); fades stay.
    pub reduced_motion: bool,
}

/// Every spatial spring under reduced motion: short and plain (the Minimal mode's, D23).
pub const REDUCED: Spring = Spring { response: 0.16, damping: 1.0 };

/// The text sizes a user can choose, as multiples.
pub const TEXT_SCALE: (f32, f32) = (0.85, 2.0);
/// The roundness a user can choose, as a multiple (0: square corners).
pub const ROUNDNESS: (f32, f32) = (0.0, 1.5);

impl Default for Choices {
    /// Dark, the theme's accent, nothing changed: the look Lumen starts with.
    fn default() -> Choices {
        Choices {
            dark: true,
            accent: None,
            high_contrast: false,
            text_scale: 1.0,
            roundness: 1.0,
            reduced_motion: false,
        }
    }
}

/// What a file sets a colour role to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Set {
    Value(Color),
    /// Another role's colour (in the same mode).
    Alias(Role),
}

/// A theme: the tints the colours are made from, single roles set by hand per mode, and the other tokens.
/// [`Theme::default`] is Lumen's own; a file changes parts of it ([`Theme::read`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub neutral: Tint,
    pub accent: Tint,
    /// Roles set by hand: [light, dark].
    colors: [[Option<Set>; Role::COUNT]; 2],
    text: [TextStyle; TextRole::COUNT],
    space: [f32; Space::COUNT],
    radius: [f32; Radius::COUNT],
    elevation: [f32; Elevation::COUNT],
    spring: [Spring; Motion::COUNT],
}

impl Default for Theme {
    fn default() -> Theme {
        let t = |size, weight, line| TextStyle { size, weight, line };
        let s = |response, damping| Spring { response, damping };
        Theme {
            neutral: Tint { hue: 285.0, chroma: 0.03 },
            accent: Tint { hue: 262.0, chroma: 0.17 },
            colors: [[None; Role::COUNT]; 2],
            // In TextRole's order. Two weights are drawn today (the system font ships Regular and SemiBold).
            text: [
                t(34.0, 400, 1.15),
                t(28.0, 600, 1.2),
                t(22.0, 600, 1.25),
                t(18.0, 600, 1.3),
                t(16.0, 400, 1.4),
                t(15.0, 400, 1.4),
                t(14.0, 400, 1.3),
                t(13.0, 400, 1.3),
                t(12.0, 400, 1.3),
            ],
            space: [2.0, 4.0, 8.0, 12.0, 16.0, 24.0, 32.0],
            radius: [6.0, 10.0, 14.0, 18.0, 28.0, FULL],
            elevation: [0.0, 4.0, 12.0, 18.0],
            spring: [s(0.26, 0.9), s(0.38, 0.86), s(0.55, 0.84), s(0.16, 1.0), s(0.25, 1.0), s(0.4, 1.0)],
        }
    }
}

/// The surfaces text is read on.
const SURFACES: [Role; 4] = [Role::Background, Role::Surface, Role::SurfaceRaised, Role::SurfaceSunken];
/// What must be readable as text on every surface.
const INKS: [Role; 6] =
    [Role::OnSurface, Role::OnSurfaceDim, Role::Accent, Role::Positive, Role::Warning, Role::Danger];
/// A fill and the text on it.
const FILLS: [(Role, Role); 5] = [
    (Role::OnAccent, Role::Accent),
    (Role::OnAccentSoft, Role::AccentSoft),
    (Role::OnPositive, Role::Positive),
    (Role::OnWarning, Role::Warning),
    (Role::OnDanger, Role::Danger),
];

/// Every pair of roles that must keep a contrast: (text, what it is on, faint: the lower ratio).
fn pairs() -> impl Iterator<Item = (Role, Role, bool)> {
    let inks = INKS.into_iter().flat_map(|i| SURFACES.into_iter().map(move |s| (i, s, false)));
    let faint = SURFACES.into_iter().map(|s| (Role::OnSurfaceFaint, s, true));
    inks.chain(faint).chain(FILLS.into_iter().map(|(f, b)| (f, b, false)))
}

/// The contrast text pairs keep (WCAG 2.2: 4.5:1 is AA, 7:1 is AAA), and hints (`faint`).
pub const fn ratio(high_contrast: bool, faint: bool) -> f32 {
    match (high_contrast, faint) {
        (false, false) => 4.5,
        (true, false) => 7.0,
        (false, true) => 3.0,
        (true, true) => 4.5,
    }
}

/// A pair of roles whose contrast is too low: in which mode, and what it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Unreadable {
    pub dark: bool,
    pub text: Role,
    pub on: Role,
    pub contrast: f32,
    pub needs: f32,
}

/// The lightest (`lighter`) or darkest colour of this chroma and hue, starting at lightness `from`, that has
/// `ratio` against all of `against`. Ends at white or black, which has it against anything a surface may be.
fn ink(from: f32, chroma: f32, hue: f32, against: &[Color], ratio: f32, lighter: bool) -> Color {
    let mut l = from;
    loop {
        let c = color::oklch(l, chroma, hue);
        if against.iter().all(|b| contrast(c, *b) >= ratio) || l <= 0.0 || l >= 1.0 {
            return c;
        }
        l = (l + if lighter { 0.01 } else { -0.01 }).clamp(0.0, 1.0);
    }
}

/// Text on a fill: near white or near black with a breath of the hue, whichever reads better; plain white or
/// black when neither reaches `ratio` (one of those two has 4.58:1 or more on any colour).
fn on(fill: Color, hue: f32, ratio: f32) -> Color {
    let best = |a: Color, b: Color| if contrast(a, fill) >= contrast(b, fill) { a } else { b };
    let tinted = best(color::oklch(0.985, 0.01, hue), color::oklch(0.17, 0.025, hue));
    if contrast(tinted, fill) >= ratio { tinted } else { best([1.0; 4], [0.0, 0.0, 0.0, 1.0]) }
}

impl Theme {
    /// The colours made from the tints alone, every pair in [`pairs`] readable by construction.
    fn generate(&self, dark: bool, high: bool) -> [Color; Role::COUNT] {
        let (n, a) = (self.neutral, self.accent);
        let want = ratio(high, false);
        let mut c = [[0.0; 4]; Role::COUNT];
        let mut set = |r: Role, v: Color| {
            if let Some(slot) = c.get_mut(r as usize) {
                *slot = v;
            }
        };
        // Surfaces: four steps of the neutral tint.
        let steps: [f32; 4] = if dark { [0.18, 0.225, 0.265, 0.145] } else { [0.955, 0.995, 1.0, 0.92] };
        let surfaces = steps.map(|l| color::oklch(l, n.chroma, n.hue));
        for (r, v) in SURFACES.into_iter().zip(surfaces) {
            set(r, v);
        }
        let read = |from_dark: f32, from_light: f32, chroma: f32, hue: f32, ratio: f32| {
            ink(if dark { from_dark } else { from_light }, chroma, hue, &surfaces, ratio, dark)
        };
        // High contrast is more than the ratio met: the text goes to the ends, the second rank closer to it.
        let on_surface =
            if high { read(1.0, 0.0, 0.0, n.hue, want) } else { read(0.96, 0.2, n.chroma * 0.6, n.hue, want) };
        set(Role::OnSurface, on_surface);
        let dim = if high {
            read(0.9, 0.3, n.chroma * 0.6, n.hue, want)
        } else {
            read(0.8, 0.44, n.chroma * 0.8, n.hue, want)
        };
        set(Role::OnSurfaceDim, dim);
        set(Role::OnSurfaceFaint, read(0.6, 0.6, n.chroma, n.hue, ratio(high, true)));
        // A line is decoration at the usual contrast, and has 3:1 (WCAG 1.4.11) at high contrast.
        set(
            Role::Outline,
            if high { read(0.5, 0.6, n.chroma, n.hue, 3.0) } else { read(0.36, 0.86, n.chroma, n.hue, 1.0) },
        );
        // The accent and the three signals: readable on the surfaces, with their own text on them.
        let families = [
            (Role::Accent, Role::OnAccent, a.hue, a.chroma),
            (Role::Positive, Role::OnPositive, 152.0, 0.16),
            (Role::Warning, Role::OnWarning, 78.0, 0.15),
            (Role::Danger, Role::OnDanger, 24.0, 0.17),
        ];
        for (fill, text, hue, chroma) in families {
            let f = read(0.74, 0.54, chroma, hue, want);
            set(fill, f);
            set(text, on(f, hue, want));
        }
        let soft =
            if dark { color::oklch(0.34, a.chroma * 0.45, a.hue) } else { color::oklch(0.91, a.chroma * 0.35, a.hue) };
        set(Role::AccentSoft, soft);
        set(Role::OnAccentSoft, ink(if dark { 0.9 } else { 0.32 }, a.chroma * 0.5, a.hue, &[soft], want, dark));
        set(Role::Scrim, [0.0, 0.0, 0.0, if dark { 0.55 } else { 0.4 }]);
        // Over the wallpaper, which is the system's own and dark in both modes.
        let glass = if high { [0.16, 0.24, 1.0, 0.85] } else { [0.1, 0.16, 0.95, 0.65] };
        let over = [Role::Glass, Role::GlassStrong, Role::OnGlass, Role::OnGlassDim];
        for (r, alpha) in over.into_iter().zip(glass) {
            set(r, [1.0, 1.0, 1.0, alpha]);
        }
        set(Role::Press, color::alpha(on_surface, if high { 0.16 } else { 0.1 }));
        set(Role::Veil, color::alpha(on_surface, if high { 0.14 } else { 0.08 }));
        c
    }

    /// What a mode's hand-set roles are.
    fn overrides(&self, dark: bool) -> &[Option<Set>; Role::COUNT] {
        let [light, night] = &self.colors;
        if dark { night } else { light }
    }

    /// The colour a role is set to by hand, aliases followed (a ring of aliases sets nothing).
    fn set_to(&self, dark: bool, role: Role, made: &[Color; Role::COUNT]) -> Option<Color> {
        let sets = self.overrides(dark);
        let mut at = role;
        for _ in 0..Role::COUNT {
            match sets.get(at as usize).copied().flatten() {
                Some(Set::Value(v)) => return Some(v),
                // An alias to a role nobody set means the made colour of that role.
                Some(Set::Alias(to)) => at = to,
                None if at == role => return None,
                None => return made.get(at as usize).copied(),
            }
        }
        None
    }

    /// One mode's colours: the made ones with the hand-set ones over them. With `strict` false, a hand-set
    /// colour that makes a pair unreadable is dropped (the made one is used); with `strict` true the first such
    /// pair is the error.
    fn colors(&self, dark: bool, high: bool, strict: bool) -> Result<[Color; Role::COUNT], Unreadable> {
        let made = self.generate(dark, high);
        let mut c = made;
        for (&r, slot) in Role::ALL.iter().zip(c.iter_mut()) {
            if let Some(v) = self.set_to(dark, r, &made) {
                *slot = v;
            }
        }
        let get = |c: &[Color; Role::COUNT], r: Role| c.get(r as usize).copied().unwrap_or([0.0; 4]);
        // Each round drops at least one hand-set colour, and the made ones pass: at most COUNT rounds.
        for _ in 0..=Role::COUNT {
            let mut dropped = false;
            for (text, under, faint) in pairs() {
                let (t, u, needs) = (get(&c, text), get(&c, under), ratio(high, faint));
                // A text pair is two opaque colours: through a translucent one the contrast is anybody's guess.
                let k = if t[3] < 1.0 || u[3] < 1.0 { 1.0 } else { contrast(t, u) };
                if k >= needs {
                    continue;
                }
                if strict {
                    return Err(Unreadable { dark, text, on: under, contrast: k, needs });
                }
                for r in [text, under] {
                    if let (Some(slot), Some(m)) = (c.get_mut(r as usize), made.get(r as usize)) {
                        *slot = *m;
                    }
                }
                dropped = true;
            }
            if !dropped {
                break;
            }
        }
        Ok(c)
    }

    /// Whether every text pair is readable in both modes at the usual contrast, with the theme's own accent.
    pub fn check(&self) -> Result<(), Unreadable> {
        self.colors(false, false, true)?;
        self.colors(true, false, true).map(|_| ())
    }

    /// Lumen's theme with a file's settings over it. Refused: a file [`Sheet::read`] refuses, and one whose
    /// colours leave a text pair unreadable.
    pub fn read(bytes: &[u8]) -> Result<Theme, Error> {
        let sheet = Sheet::read(bytes)?;
        let mut t = Theme::default();
        sheet.apply(&mut t);
        t.check().map_err(|u| Error { line: 0, what: What::Unreadable(u) })?;
        Ok(t)
    }

    /// The style for what the user chose. `app`: an app's own settings (D110 (5)), which win over the theme and
    /// over the user's accent, and lose to the access choices: at high contrast a colour of the app's that does
    /// not reach it is replaced by the system's.
    pub fn resolve(&self, choices: &Choices, app: Option<&Sheet>) -> Style {
        let mut t = self.clone();
        if let Some(h) = choices.accent.filter(|h| h.is_finite()) {
            t.accent.hue = h.rem_euclid(360.0);
        }
        if let Some(sheet) = app {
            sheet.apply(&mut t);
        }
        let within = |v: f32, (lo, hi): (f32, f32)| if v.is_finite() { v.clamp(lo, hi) } else { 1.0 };
        let (scale, round) = (within(choices.text_scale, TEXT_SCALE), within(choices.roundness, ROUNDNESS));
        let colors = match t.colors(choices.dark, choices.high_contrast, false) {
            Ok(c) => c,
            // Not strict: there is no error to give. The made colours, should that ever change.
            Err(_) => t.generate(choices.dark, choices.high_contrast),
        };
        let mut radius = t.radius.map(|r| r * round);
        if let Some(full) = radius.get_mut(Radius::Full as usize) {
            *full = FULL;
        }
        let mut spring = t.spring;
        for (m, s) in Motion::ALL.iter().zip(spring.iter_mut()) {
            if choices.reduced_motion {
                *s = if m.is_spatial() { REDUCED } else { Spring { damping: s.damping.max(1.0), ..*s } };
            } else if !m.is_spatial() {
                // An effect never overshoots (an opacity past 1 is nothing; a colour past its end is another colour).
                s.damping = s.damping.max(1.0);
            }
        }
        Style {
            dark: choices.dark,
            high_contrast: choices.high_contrast,
            colors,
            text: t.text.map(|s| TextStyle { size: s.size * scale, ..s }),
            space: t.space,
            radius,
            elevation: t.elevation,
            spring,
        }
    }
}

/// A resolved style: every token as the value to draw with.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub dark: bool,
    pub high_contrast: bool,
    colors: [Color; Role::COUNT],
    text: [TextStyle; TextRole::COUNT],
    space: [f32; Space::COUNT],
    radius: [f32; Radius::COUNT],
    elevation: [f32; Elevation::COUNT],
    spring: [Spring; Motion::COUNT],
}

impl Default for Style {
    /// Lumen's theme, nothing chosen.
    fn default() -> Style {
        Theme::default().resolve(&Choices::default(), None)
    }
}

impl Style {
    pub fn color(&self, r: Role) -> Color {
        self.colors.get(r as usize).copied().unwrap_or([0.0; 4])
    }
    /// A role's colour at another opacity (times its own).
    pub fn color_at(&self, r: Role, opacity: f32) -> Color {
        let c = self.color(r);
        color::alpha(c, c[3] * opacity)
    }
    pub fn text(&self, t: TextRole) -> TextStyle {
        self.text.get(t as usize).copied().unwrap_or(TextStyle { size: 15.0, weight: 400, line: 1.4 })
    }
    pub fn space(&self, s: Space) -> f32 {
        self.space.get(s as usize).copied().unwrap_or(0.0)
    }
    pub fn radius(&self, r: Radius) -> f32 {
        self.radius.get(r as usize).copied().unwrap_or(0.0)
    }
    pub fn elevation(&self, e: Elevation) -> f32 {
        self.elevation.get(e as usize).copied().unwrap_or(0.0)
    }
    /// How strong shadows are, 0 to 1: full on dark pages, where a shadow is barely seen; less on light ones,
    /// where the same shadow would be a dark smear.
    pub fn shadow(&self) -> f32 {
        if self.dark { 1.0 } else { 0.4 }
    }
    pub fn spring(&self, m: Motion) -> Spring {
        self.spring.get(m as usize).copied().unwrap_or(Spring { response: 0.0, damping: 1.0 })
    }
    /// The pulse that goes with a motion (D124): a quick spring ticks, a slow one lands; longer and stronger with
    /// the spring's response, so the hand feels what the eye sees. Effects (opacity, colour) are not felt.
    pub fn pulse(&self, m: Motion) -> Option<Pulse> {
        let r = self.spring(m).response;
        m.is_spatial().then(|| Pulse {
            ms: (r * 50.0).round().clamp(6.0, 40.0) as u16,
            strength: (r / PULSE_FULL).clamp(0.3, 1.0),
        })
    }
    /// The pairs of this style that are not readable (none, unless a caller's raw colours were put in).
    pub fn unreadable(&self) -> Vec<Unreadable> {
        pairs()
            .filter_map(|(text, on, faint)| {
                let (k, needs) = (contrast(self.color(text), self.color(on)), ratio(self.high_contrast, faint));
                (k < needs).then_some(Unreadable { dark: self.dark, text, on, contrast: k, needs })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
