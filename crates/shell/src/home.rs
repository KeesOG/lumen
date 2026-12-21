//! The home screen as a UI-toolkit app (D32, look D85): the date at the top, the installed apps as icons with their
//! names in a grid, a glass dock with the first four, all over the live sky. Tapping an icon opens its window;
//! tapping the window closes it. A dragged icon follows the finger and springs home with the finger's speed. The
//! dev demo (`--demo`, the G3 script) adds built-in tiles; Mail's window is a long list of messages that scrolls.
//! A status bar over everything shows Wi-Fi (W1), the battery (D67) and, while a window covers the clock widget, the time; a
//! banner warns once when the battery runs low and again when it is nearly empty.

use style::{Elevation, Radius, Role, Space, TextRole};
use ui::{App, Cross, Drag, FontRef, Main, Phase, Size, Spring, View, column, list, row, spacer, stack, text};

/// The dev demo's built-in tiles (`--demo`): never on a phone's home (D85).
pub const APPS: [(&str, [f32; 3]); 16] = [
    ("Phone", PURPLE),
    ("Messages", BLUE),
    ("Camera", PINK),
    ("Photos", GREEN),
    ("Music", PURPLE),
    ("Maps", BLUE),
    ("Mail", PINK),
    ("Clock", GREEN),
    ("Notes", PURPLE),
    ("Weather", BLUE),
    ("Files", PINK),
    ("Settings", GREEN),
    ("Calendar", PURPLE),
    ("Browser", BLUE),
    ("Store", PINK),
    ("Health", GREEN),
];
const PURPLE: [f32; 3] = [0.58, 0.44, 0.98];
const BLUE: [f32; 3] = [0.22, 0.72, 0.90];
const PINK: [f32; 3] = [0.96, 0.46, 0.56];
const GREEN: [f32; 3] = [0.36, 0.82, 0.56];
/// Icons without their own (D86): a colour picked by the app's id, deep enough for a white initial.
const ICON_COLOURS: [[f32; 3]; 8] = [
    [0.42, 0.36, 0.95],
    [0.15, 0.58, 0.92],
    [0.08, 0.66, 0.64],
    [0.24, 0.68, 0.40],
    [0.95, 0.58, 0.16],
    [0.92, 0.32, 0.40],
    [0.84, 0.34, 0.70],
    [0.58, 0.40, 0.90],
];
/// The most apps the library holds (D123: it scrolls; a bound on what the shell keeps, not on the screen).
pub const LIBRARY_MAX: usize = 512;
/// Apps in the dock (the first ones, once there are more than this).
/// An icon's side and corner (units).
const ICON: f32 = 60.0;
const ICON_CORNER: f32 = 17.0;
/// The Settings icon: a quiet grey, the system's own.
const SETTINGS_COLOUR: [f32; 3] = [0.42, 0.45, 0.52];
/// The system's own icons (D86), in the format apps use.
const SETTINGS_ICON: &[u8] = include_bytes!("../icons/settings");
/// The icon's corner on the icon format's grid (the same rounded square as the tiles without an icon).
const ICON_CORNER_GRID: f32 = ICON_CORNER / ICON * lumicon::GRID;

/// An app's icon file read as foreign bytes (D86): none when it has none or it does not read.
pub fn read_icon(bytes: &[u8]) -> Option<std::rc::Rc<lumicon::Icon>> {
    if bytes.is_empty() {
        return None;
    }
    lumicon::Icon::parse(bytes).map(std::rc::Rc::new).map_err(|e| println!("icon    {e}")).ok()
}

/// The colour of an app's initial tile, from its id (FNV-1a): the same app keeps its colour.
pub fn icon_colour(id: &str) -> [f32; 3] {
    let h = id.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    ICON_COLOURS[h as usize % ICON_COLOURS.len()]
}

/// What a tile opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// The built-in window (a long list of messages).
    Demo,
    /// A program the shell starts itself (`--app`, dev, D49).
    Program(String),
    /// An app installed through appd (A3), by id.
    Installed(String),
    /// The system's Settings (D87): drawn by the shell itself.
    Settings,
}

#[derive(Clone, Debug)]
pub struct Tile {
    pub name: String,
    /// The tile's colour when it has no icon (and under the icon's edge).
    pub colour: [f32; 3],
    pub kind: Kind,
    /// The app's own icon (D86); none: its initial on `colour`.
    pub icon: Option<std::rc::Rc<lumicon::Icon>>,
}

/// A tile's colour: its icon's own (the middle of its square's gradient), else `fallback`. The tile's card and the
/// app's window take it, so an icon's edge and its window match it.
fn colour_of(icon: Option<&std::rc::Rc<lumicon::Icon>>, fallback: [f32; 3]) -> [f32; 3] {
    match icon.and_then(|i| i.back) {
        Some((t, b)) => [0, 1, 2].map(|k| (f32::from(t[k]) + f32::from(b[k])) / 510.0),
        None => fallback,
    }
}

/// An installed app as appd lists it.
#[derive(Clone, Debug, Default)]
pub struct Own {
    pub id: String,
    pub name: String,
    pub icon: Option<std::rc::Rc<lumicon::Icon>>,
}

impl Tile {
    /// Its window shows an app's own UI.
    pub fn is_app(&self) -> bool {
        matches!(self.kind, Kind::Program(_) | Kind::Installed(_))
    }
}

/// The home's apps: installed ones first, then `--app` programs (name, program); with `demo`, the built-in tiles
/// too (an `--app` program takes the place of the built-in tile of its name); at most [`LIBRARY_MAX`]. `icons`: icons for
/// `--app` programs by name (dev).
pub fn tiles(
    installed: &[Own],
    programs: &[(String, String)],
    icons: &[(String, std::rc::Rc<lumicon::Icon>)],
    demo: bool,
) -> Vec<Tile> {
    let settings_icon = read_icon(SETTINGS_ICON);
    let icon_of = |name: &str| icons.iter().find(|i| i.0 == name).map(|i| i.1.clone());
    let own = installed.iter().map(|a| Tile {
        name: a.name.clone(),
        colour: colour_of(a.icon.as_ref(), icon_colour(&a.id)),
        kind: Kind::Installed(a.id.clone()),
        icon: a.icon.clone(),
    });
    let built_in = APPS.iter().filter(|_| demo).map(|&(name, colour)| {
        let program = programs.iter().find(|p| p.0 == name).map(|p| p.1.clone());
        let (kind, icon) = match program {
            Some(p) => (Kind::Program(p), icon_of(name)),
            None if name == "Settings" => (Kind::Settings, settings_icon.clone()),
            None => (Kind::Demo, None),
        };
        Tile { name: name.into(), colour: colour_of(icon.as_ref(), colour), kind, icon }
    });
    let dev = programs.iter().filter(|p| !demo || !APPS.iter().any(|a| a.0 == p.0)).map(|(name, program)| Tile {
        name: name.clone(),
        colour: colour_of(icon_of(name).as_ref(), icon_colour(name)),
        kind: Kind::Program(program.clone()),
        icon: icon_of(name),
    });
    // Settings is always there (D87); the demo has its own tile for it.
    let settings = (!demo).then(|| Tile {
        name: "Settings".into(),
        colour: colour_of(settings_icon.as_ref(), SETTINGS_COLOUR),
        kind: Kind::Settings,
        icon: settings_icon.clone(),
    });
    let built_in = dev.chain(built_in).chain(settings);
    // The `--app` tiles stay in the library however many apps are installed (the dev script taps them).
    let mut all: Vec<Tile> = own.chain(built_in).collect();
    // Over the room, the last built-in tile goes first, then the last installed app.
    while all.len() > LIBRARY_MAX {
        let last = |k: fn(&Kind) -> bool| all.iter().rposition(|t| k(&t.kind));
        let Some(i) = last(|k| *k == Kind::Demo).or(last(|k| matches!(k, Kind::Installed(_)))) else { break };
        all.remove(i);
    }
    all
}

/// The window's list: how many messages, and the key the script finds it by.
pub const MESSAGES: usize = 500;
pub const LIST: u64 = 2000;
const SENDERS: [&str; 8] = ["Ada", "Ben", "Chen", "Dara", "Eli", "Fay", "Gus", "Hana"];
const SUBJECTS: [&str; 6] =
    ["Lunch on Friday?", "The photos from the trip", "Build is green", "Re: plans", "Invoice", "Tickets"];

pub struct Home {
    /// What the user chose for the system style, and that style (D110): what pages, sheets and rows are drawn
    /// with.
    pub choices: style::Choices,
    pub style: style::Style,
    /// The same style, dark: what is drawn over the wallpaper, which is dark in both modes.
    pub night: style::Style,
    /// The owner's city (D138): the clock's time zone and the sky's sun. None until picked: UTC and night.
    pub city: Option<place::City>,
    /// The accent's hue the sky gives now (D128); None at night, and never used over an accent the user pinned.
    pub sky_hue: Option<f32>,
    pub regular: FontRef,
    pub semibold: FontRef,
    pub clock: String,
    pub date: String,
    /// The open app window.
    pub open: Option<usize>,
    /// The open window under a finger on its home bar: how far it has been pushed (units; up is negative).
    pub push: Option<(f32, f32)>,
    /// What the last message made land (D124), until the toolkit asks.
    pub feel: Option<style::Motion>,
    /// Taps handled (for logs).
    pub taps: u32,
    /// The library's apps (D123), in the order they came.
    pub tiles: Vec<Tile>,
    /// The library's search: open (the keyboard up) with what is typed.
    pub search: Option<Search>,
    /// The running app's committed UI, shown in its window.
    pub remote: Option<crate::remote::Shown>,
    /// Tap tags for the running app, sent by the main loop.
    pub outbox: Vec<u32>,
    /// The picker the running app asked for (D64), over its window.
    pub picker: Option<Picker>,
    /// The user's answer to it, for the main loop: a file's index, or none (cancelled).
    pub picked: Option<Option<usize>>,
    /// The battery as the kernel reports it (None: the phone reports none, or not read yet).
    pub battery: Option<battery::Battery>,
    /// The Wi-Fi service's state (W1; None: no service, or not read yet).
    pub wifi: Option<wifiproto::Status>,
    /// The network list is open (a tap on the Wi-Fi icon).
    pub wifi_sheet: Option<WifiSheet>,
    /// The password sheet over it (a new secured network tapped).
    pub join: Option<JoinSheet>,
    /// What the network list asks of the Wi-Fi service, for the main loop (it answers off the UI thread).
    pub wifi_ask: Option<WifiAsk>,
    /// Pixels per unit (the Wi-Fi icon is drawn in pixels).
    pub unit: f32,
    /// The Wi-Fi icon's looks drawn so far, by lit bars and dot.
    pub wifi_icons: std::cell::RefCell<Vec<(u8, render::Pixels)>>,
    /// App icons drawn so far (D86), by the icon they show.
    pub app_icons: std::cell::RefCell<Vec<(std::rc::Rc<lumicon::Icon>, render::Pixels)>>,
    /// Quick settings (D131), while pulled down or open.
    pub quick: Option<crate::quick::Quick>,
    /// The backlight as a share of its top (0 to 1), as the quick panel's slider shows it.
    pub brightness: f32,
    /// A brightness the slider asks for, for the main loop.
    pub brightness_ask: Option<f32>,
    /// The screen's width in units (the slider's length).
    pub width: f32,
    /// The power menu is open (the power key held, D71).
    pub power_menu: bool,
    /// What the user chose in it, for the main loop.
    pub power_choice: Option<PowerChoice>,
    /// The low-battery warning showing: the threshold it is for.
    pub warning: Option<u8>,
    /// The lowest threshold warned about since the phone was last on power.
    pub warned: Option<u8>,
    /// The lock screen (D84): up from each screen-off until the PIN.
    pub lock: Option<crate::system::Lock>,
    /// Settings (D87), when open.
    pub settings: Option<crate::system::Settings>,
    /// A PIN request for init, for the main loop (it asks off the UI thread).
    pub pin_ask: Option<(crate::system::PinFor, pinproto::Request)>,
    /// What init last said about the PIN and developer mode.
    pub pin_state: Option<pinproto::State>,
    /// A try (D102, task I8): when the phone restarts into its own system (`lsys::monotonic_ns`), and the
    /// seconds shown, counted down by the loop once a second (only the notice is drawn again).
    pub try_end: Option<u64>,
    pub try_left: Option<u64>,
    /// The first-start screens after the PIN (D106), while they show.
    pub first: Option<crate::system::FirstStart>,
}

/// The Wi-Fi icon's size (units).
const FAN: [f32; 2] = [19.0, 14.0];

/// The Wi-Fi icon, drawn into pixels: a dot and three arcs (a quarter circle each) fanning up from it, the arcs lit
/// from the inside by signal strength (`bars`, 0 to 3), the dot lit when online. RGBA8 premultiplied, `unit` pixels
/// per unit, edges anti-aliased by distance.
pub fn fan_pixels(bars: u8, dot_lit: bool, unit: f32, lit: [f32; 3], dim: [f32; 3]) -> (u32, u32, Vec<u8>) {
    const STROKE: f32 = 2.2;
    const RADII: [f32; 3] = [4.8, 8.4, 12.0];
    let (w, h) = ((FAN[0] * unit).round().max(1.0) as u32, (FAN[1] * unit).round().max(1.0) as u32);
    let (cx, cy) = (FAN[0] / 2.0, FAN[1] - STROKE * 0.6);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            // The pixel's centre in units, from the fan's centre (up is negative y).
            let (dx, dy) = ((x as f32 + 0.5) / unit - cx, (y as f32 + 0.5) / unit - cy);
            let r = (dx * dx + dy * dy).sqrt();
            // Distance (units) to each shape; the nearest one paints the pixel.
            let mut best = (r - STROKE * 0.6, if dot_lit { lit } else { dim });
            // Angle from straight up; past ±45° the arc ends in a round cap.
            let a = dx.atan2(-dy);
            let edge = std::f32::consts::FRAC_PI_4;
            for (i, ar) in RADII.iter().enumerate() {
                let d = if a.abs() <= edge {
                    (r - ar).abs()
                } else {
                    let ex = ar * edge.sin() * a.signum();
                    let ey = -ar * edge.cos();
                    ((dx - ex).powi(2) + (dy - ey).powi(2)).sqrt()
                } - STROKE / 2.0;
                if d < best.0 {
                    best = (d, if usize::from(bars) > i { lit } else { dim });
                }
            }
            let cover = (0.5 - best.0 * unit).clamp(0.0, 1.0);
            let i = ((y * w + x) * 4) as usize;
            let c = best.1;
            px[i..i + 4].copy_from_slice(&[
                (c[0] * cover * 255.0) as u8,
                (c[1] * cover * 255.0) as u8,
                (c[2] * cover * 255.0) as u8,
                (cover * 255.0) as u8,
            ]);
        }
    }
    (w, h, px)
}

impl Home {
    /// Tile `t`'s own icon in pixels (D86): drawn once at this screen's size, then kept.
    /// The library's apps as shown: by name, those whose name holds what is searched (any case).
    pub fn found(&self) -> Vec<usize> {
        let q = self.search.as_ref().map(|s| s.text.to_lowercase()).unwrap_or_default();
        let mut found: Vec<(String, usize)> = self
            .tiles
            .iter()
            .enumerate()
            .map(|(i, t)| (t.name.to_lowercase(), i))
            .filter(|(name, _)| name.contains(q.trim()))
            .collect();
        found.sort();
        found.into_iter().map(|(_, i)| i).collect()
    }

    fn app_icon(&self, t: &Tile) -> Option<render::Pixels> {
        let icon = t.icon.as_ref()?;
        let mut drawn = self.app_icons.borrow_mut();
        if let Some((_, p)) = drawn.iter().find(|(i, _)| std::rc::Rc::ptr_eq(i, icon)) {
            return Some(p.clone());
        }
        let px = (ICON * self.unit).round().clamp(1.0, 1024.0) as u32;
        let c = t.colour.map(|x| (x * 255.0) as u8);
        let bytes = lumicon::draw(icon, px, ICON_CORNER_GRID, [c[0], c[1], c[2], 255]);
        let memory: std::rc::Rc<dyn render::PixelMemory> = std::rc::Rc::new(bytes);
        let p = render::Pixels { width: px, height: px, frame: 0, memory };
        drawn.push((icon.clone(), p.clone()));
        Some(p)
    }

    /// The Wi-Fi icon for `w`: one layer of pixels, drawn once per look and kept. `glass`: over the wallpaper
    /// (the status bar); otherwise on a surface of the user's style (a row of the network list).
    fn wifi_icon(&self, w: &wifiproto::Status, glass: bool) -> View<Msg> {
        let (bars, dot) = (w.bars(), w.state == wifiproto::State::Online);
        let key = bars | u8::from(dot) << 2 | u8::from(glass) << 3;
        let rgb = |c: [f32; 4]| [c[0], c[1], c[2]];
        // The unlit arcs are opaque pixels too: the faint ink of the ground they are on.
        let (lit, dim) = if glass {
            (rgb(self.night.color(Role::OnGlass)), rgb(self.night.color(Role::Outline)))
        } else {
            (rgb(self.style.color(Role::OnSurface)), rgb(self.style.color(Role::Outline)))
        };
        let mut icons = self.wifi_icons.borrow_mut();
        let p = match icons.iter().find(|(k, _)| *k == key) {
            Some((_, p)) => p.clone(),
            None => {
                let (pw, ph, px) = fan_pixels(bars, dot, self.unit, lit, dim);
                let memory: std::rc::Rc<dyn render::PixelMemory> = std::rc::Rc::new(px);
                let p = render::Pixels { width: pw, height: ph, frame: 0, memory };
                icons.push((key, p.clone()));
                p
            }
        };
        row(vec![]).size(p.width as f32 / self.unit, p.height as f32 / self.unit).pixels(p)
    }
}

/// The status bar's and the low-battery banner's keys.
pub const STATUS: u64 = 4000;
pub const BANNER: u64 = 4100;
/// The try notice on the home screen (D102, task I8).
pub const TRY_NOTE: u64 = 4200;
/// The home's Today card, its search field and keyboard, and its library (D123).
pub const TODAY: u64 = 4300;
pub const SEARCH: u64 = 4310;
pub const SEARCH_KEYS: u64 = 4320;
pub const LIBRARY: u64 = 4330;
/// The bar at the foot of a window (D122): pushed up it takes the window back home, a tap does the same.
pub const HOME_BAR: u64 = 4340;
/// A tile and the window it opens are one thing (D122): this plus the tile's place is the id of both.
pub const THING: u64 = 5000;
/// The home bar's height, in units (the touch target; the bar drawn in it is thin).
pub const HOME_BAR_HEIGHT: f32 = 28.0;
/// Pushed up this far (units), or flicked up, a window goes home when let go.
pub const HOME_PUSH: f32 = 90.0;
/// Flicked up faster than this (units a second), it goes home from anywhere.
pub const HOME_FLICK: f32 = 500.0;
/// Pushed up this far (units) the window is at its smallest under the finger.
pub const HOME_REACH: f32 = 400.0;

/// The battery in words for the Today card: its charge, and whether it is charging.
fn power_words(b: &battery::Battery) -> Option<String> {
    let p = b.percent?;
    Some(if b.plugged { format!("Battery {p}%, charging") } else { format!("Battery {p}%") })
}

/// The try notice's words: what this is and when the phone goes back to its own system; in the last minute,
/// that it is about to.
pub fn try_words(left: u64) -> (&'static str, String) {
    if left <= 60 {
        ("Restarting soon", format!("Back to this phone's own system in {left} s"))
    } else {
        (
            "Trying Lumen · nothing is saved",
            format!("Back to this phone's own system in {}:{:02}", left / 60, left % 60),
        )
    }
}

impl Home {
    /// A new battery reading: warns when it crosses [`battery::Battery::LOW`] or [`battery::Battery::CRITICAL`]
    /// off power (once each until the phone is on power again).
    pub fn set_battery(&mut self, b: Option<battery::Battery>) {
        if let Some(b) = &b {
            if b.on_power() {
                (self.warning, self.warned) = (None, None);
            } else if let Some(p) = b.percent {
                let level = [battery::Battery::CRITICAL, battery::Battery::LOW].into_iter().find(|t| p <= *t);
                if let Some(t) = level
                    && self.warned.is_none_or(|w| t < w)
                {
                    (self.warning, self.warned) = (Some(t), Some(t));
                }
            }
        }
        self.battery = b;
    }

    /// Whether the sky shows: no app window over it and no Settings page (opaque, the style's background) unless
    /// the lock screen has taken its place. Unseen, the sky rests: its steps would cost GPU time for nothing.
    pub fn sky_seen(&self) -> bool {
        self.open.is_none() || self.push.is_some() || self.settings.is_some()
    }

    /// The bar over everything: the time, Wi-Fi and the battery.
    fn status_bar(&self) -> View<Msg> {
        // Over the wallpaper: the dark style's glass roles; over a page of the user's style (Settings, with no
        // lock screen on it): that style's ink. The bar's height is fixed, so its text is too.
        let app_open = self.open.and_then(|i| self.tiles.get(i)).is_some_and(|t| t.is_app());
        // Settings lies on the sky (D132): the wallpaper's ink there too.
        let page = app_open && self.lock.is_none() && self.first.is_none();
        let (n, ink) = if page { (&self.style, Role::OnSurface) } else { (&self.night, Role::OnGlass) };
        let (white, track) = (n.color(ink), n.color_at(ink, 0.34));
        let time = text(self.clock.clone(), &self.semibold, 14.0).color(white).key(STATUS + 1);
        let mut items = vec![time, spacer().grow(1.0)];
        if let Some(w) =
            self.wifi.as_ref().filter(|w| !matches!(w.state, wifiproto::State::Off | wifiproto::State::Disabled))
        {
            // The tap target is wider than the icon (≥ 48 px).
            let target =
                column(vec![self.wifi_icon(w, !page)]).cross(Cross::Center).main(Main::Center).size(44.0, 40.0);
            items.push(target.key(STATUS + 5).on_tap(Msg::WifiOpen));
        }
        if let Some(b) = &self.battery {
            let level = b.percent.map_or("–".to_string(), |p| format!("{p}%"));
            items.push(text(level, &self.semibold, 13.0).color(white).key(STATUS + 2));
            // The icon: a body with the charge inside it, and the terminal nub.
            let ink = if b.on_power() && b.status != battery::Status::Full {
                n.color(Role::Positive)
            } else if b.low() {
                n.color(Role::Danger)
            } else {
                white
            };
            let inner = 21.0 * f32::from(b.percent.unwrap_or(0)) / 100.0;
            let charge = row(vec![]).size(inner.max(2.0), 8.0).fill(ink, 2.0, 0.0).opacity(if b.percent.is_some() {
                1.0
            } else {
                0.0
            });
            let body = row(vec![charge, spacer().grow(1.0)])
                .size(25.0, 12.0)
                .padding(2.0)
                .fill(track, 3.5, 0.0)
                .key(STATUS + 3);
            let nub = row(vec![]).size(2.0, 5.0).fill(track, 1.0, 0.0).key(STATUS + 4);
            items.push(row(vec![body, nub]).cross(Cross::Center).spacing(1.0));
        }
        row(items).cross(Cross::Center).spacing(6.0).height(Size::Fixed(40.0)).padding_each(26.0, 10.0, 22.0, 0.0)
    }

    /// The network list: the networks a scan saw, strongest first; saved ones and the one we are on marked. A tap
    /// on a saved or open network joins it; a new one with a password needs a computer until the keyboard exists.
    fn wifi_list(&self, w: &WifiSheet) -> View<Msg> {
        let st = &self.style;
        let (ink, dim) = (st.color(Role::OnSurface), st.color(Role::OnSurfaceDim));
        let size = |t: TextRole| st.text(t).size;
        let on = self.wifi.as_ref().filter(|s| s.state == wifiproto::State::Online).map(|s| s.network.clone());
        let mut items = vec![text("Wi-Fi", &self.semibold, size(TextRole::Heading)).color(ink)];
        if let Some(n) = &w.note {
            items.push(text(n.clone(), &self.regular, size(TextRole::Label)).color(dim).key(WIFI_NOTE));
        }
        match &w.nets {
            None => items.push(text("Looking for networks…", &self.regular, size(TextRole::Body)).color(dim)),
            Some(Err(e)) => items.push(text(e.clone(), &self.regular, size(TextRole::Body)).color(dim)),
            Some(Ok(nets)) if nets.is_empty() => {
                items.push(text("No networks", &self.regular, size(TextRole::Body)).color(dim))
            }
            Some(Ok(nets)) => {
                for (i, n) in nets.iter().take(WIFI_ROWS).enumerate() {
                    let here = on.as_deref() == Some(n.name.as_slice());
                    let what = match (here, n.saved, n.secure) {
                        (true, ..) => "Connected",
                        (false, true, _) => "Saved",
                        (false, false, true) => "Password",
                        (false, false, false) => "Open",
                    };
                    let status =
                        wifiproto::Status { state: wifiproto::State::Online, dbm: Some(n.dbm), ..Default::default() };
                    let row_view = row(vec![
                        self.wifi_icon(&status, false),
                        column(vec![
                            text(
                                String::from_utf8_lossy(&n.name).into_owned(),
                                &self.semibold,
                                size(TextRole::BodyLarge),
                            )
                            .color(if here { st.color(Role::OnAccentSoft) } else { ink }),
                            text(what.to_string(), &self.regular, size(TextRole::Caption)).color(if here {
                                st.color(Role::OnAccentSoft)
                            } else {
                                dim
                            }),
                        ])
                        .spacing(st.space(Space::Xxs)),
                    ])
                    .cross(Cross::Center)
                    .spacing(14.0)
                    .padding_each(16.0, 10.0, 16.0, 10.0)
                    .height(Size::Fixed(60.0))
                    .fill(st.color(if here { Role::AccentSoft } else { Role::Veil }), st.radius(Radius::M), 0.0)
                    .key(WIFI_ROW + i as u64)
                    .on_tap(Msg::WifiTap(i));
                    items.push(row_view);
                }
            }
        }
        items.push(
            column(vec![text("Done", &self.semibold, size(TextRole::BodyLarge)).color(ink)])
                .cross(Cross::Center)
                .main(Main::Center)
                .height(Size::Fixed(56.0))
                .fill(st.color(Role::Veil), st.radius(Radius::M), 0.0)
                .key(WIFI_DONE)
                .on_tap(Msg::WifiClose),
        );
        let sheet = column(items)
            .spacing(10.0)
            .cross(Cross::Stretch)
            .padding_each(20.0, 22.0, 20.0, 20.0)
            .fill(st.color_at(Role::SurfaceRaised, 0.97), st.radius(Radius::Xl), st.elevation(Elevation::High))
            .key(WIFI_SHEET);
        column(vec![spacer().grow(1.0), sheet])
            .cross(Cross::Stretch)
            .padding_each(12.0, 0.0, 12.0, 24.0)
            .on_tap(Msg::WifiClose)
            .key(WIFI_SHADE)
    }

    /// The password sheet: the network's name, the field (dots unless shown), why the last try failed, the keyboard.
    fn join_sheet(&self, j: &JoinSheet) -> View<Msg> {
        let st = &self.style;
        let (ink, dim) = (st.color(Role::OnSurface), st.color(Role::OnSurfaceDim));
        let size = |t: TextRole| st.text(t).size;
        let name = String::from_utf8_lossy(&j.name).into_owned();
        let shown = if j.show { j.text.clone() } else { "•".repeat(j.text.chars().count()) };
        let field_text = if j.text.is_empty() {
            text("Password".to_string(), &self.regular, size(TextRole::Subheading))
                .color(st.color(Role::OnSurfaceFaint))
        } else {
            text(shown, &self.regular, size(TextRole::Subheading)).color(ink)
        };
        let button = |label: &str, key: u64, m: Msg| {
            column(vec![text(label.to_string(), &self.semibold, size(TextRole::Body)).color(ink)])
                .cross(Cross::Center)
                .main(Main::Center)
                .size(76.0, style::TOUCH_MIN)
                .fill(st.color(Role::Veil), st.radius(Radius::M), 0.0)
                .key(key)
                .on_tap(m)
        };
        let title = row(vec![
            column(vec![
                text(format!("Join {name}"), &self.semibold, size(TextRole::Heading)).color(ink),
                text("8 to 63 characters".to_string(), &self.regular, size(TextRole::Caption)).color(dim),
            ])
            .spacing(st.space(Space::Xxs))
            .grow(1.0),
            button("Cancel", JOIN_CANCEL, Msg::JoinCancel),
        ])
        .cross(Cross::Center);
        let field = row(vec![
            field_text.width(Size::Grow(1.0)),
            button(if j.show { "Hide" } else { "Show" }, JOIN_SHOW, Msg::JoinShow),
        ])
        .cross(Cross::Center)
        .spacing(10.0)
        .padding_each(16.0, 4.0, 4.0, 4.0)
        .height(Size::Fixed(56.0))
        .fill(st.color(Role::SurfaceSunken), st.radius(Radius::M), 0.0)
        .key(JOIN_FIELD);
        let mut top = vec![title, field];
        let note = if j.busy { Some(format!("Joining {name}…")) } else { j.note.clone() };
        if let Some(n) = note {
            top.push(text(n, &self.regular, size(TextRole::Label)).color(dim).key(JOIN_NOTE));
        }
        let enter = if j.busy { "…" } else { "Join" };
        let keys = j.keyboard.view(st, &self.regular, &self.semibold, enter, j.ready(), Msg::Key).key(JOIN_KEYS);
        let sheet =
            column(vec![column(top).spacing(12.0).cross(Cross::Stretch).padding_each(18.0, 20.0, 18.0, 4.0), keys])
                .spacing(8.0)
                .cross(Cross::Stretch)
                // Opaque: what is under it is not composed (dozens of keys on top are, every frame).
                .fill(st.color(Role::SurfaceRaised), st.radius(Radius::Xl), st.elevation(Elevation::High))
                .key(JOIN_SHEET);
        // A tap above the sheet does nothing (no lost password by a stray tap): only Cancel closes it.
        column(vec![spacer().grow(1.0), sheet]).cross(Cross::Stretch).on_tap(Msg::Ignore).key(JOIN_SHADE)
    }

    /// The power menu (D71): over everything, the screen dimmed around it; a tap beside it cancels.
    fn power_sheet(&self) -> View<Msg> {
        let st = &self.style;
        let size = |t: TextRole| st.text(t).size;
        // A choice: its fill, and the roles of its two lines of text.
        let choice = |label: &str, hint: &str, key: u64, (tint, ink, dim): (Role, Role, Role), m: Msg| {
            column(vec![
                text(label.to_string(), &self.semibold, size(TextRole::Subheading))
                    .color(st.color(ink))
                    .firm(crate::quick::FIRM),
                text(hint.to_string(), &self.regular, size(TextRole::Caption)).color(st.color(dim)),
            ])
            .spacing(st.space(Space::Xxs))
            .main(Main::Center)
            .padding_each(20.0, 0.0, 20.0, 0.0)
            .height(Size::Fixed(68.0))
            .fill(st.color(tint), st.radius(Radius::L), 0.0)
            .key(key)
            .on_tap(m)
        };
        let sheet = column(vec![
            choice(
                "Power off",
                "Everything is saved first",
                POWER_OFF,
                (Role::Danger, Role::OnDanger, Role::OnDanger),
                Msg::Power(Some(PowerChoice::Off)),
            ),
            choice(
                "Restart",
                "Off and on again",
                POWER_RESTART,
                (Role::Veil, Role::OnSurface, Role::OnSurfaceDim),
                Msg::Power(Some(PowerChoice::Restart)),
            ),
            column(vec![text("Cancel", &self.semibold, size(TextRole::BodyLarge)).color(st.color(Role::OnSurface))])
                .cross(Cross::Center)
                .main(Main::Center)
                .height(Size::Fixed(56.0))
                .fill(st.color_at(Role::Veil, 0.7), st.radius(Radius::L), 0.0)
                .key(POWER_CANCEL)
                .on_tap(Msg::Power(None)),
        ])
        .spacing(10.0)
        .cross(Cross::Stretch)
        .padding(14.0)
        .fill(st.color_at(Role::SurfaceRaised, 0.96), st.radius(Radius::Xl), st.elevation(Elevation::High))
        .key(POWER_SHEET);
        column(vec![spacer().grow(1.0), sheet, spacer().grow(1.0)])
            .cross(Cross::Stretch)
            .padding_each(28.0, 0.0, 28.0, 0.0)
            .fill(st.color(Role::Scrim), 0.0, 0.0)
            .on_tap(Msg::Power(None))
            .key(POWER_SHADE)
    }

    /// The low-battery banner (tap: away).
    fn banner(&self) -> Option<View<Msg>> {
        let t = self.warning?;
        let p = self.battery.as_ref()?.percent?;
        let (title, tint) = if t <= battery::Battery::CRITICAL {
            ("Battery nearly empty", (Role::Danger, Role::OnDanger))
        } else {
            ("Battery low", (Role::Warning, Role::OnWarning))
        };
        let st = &self.style;
        let (fill, ink) = (st.color(tint.0), st.color(tint.1));
        let card = column(vec![
            text(title, &self.semibold, st.text(TextRole::BodyLarge).size).color(ink),
            text(format!("{p}% left. Plug in soon."), &self.regular, st.text(TextRole::Label).size).color(ink),
        ])
        .spacing(st.space(Space::Xxs))
        .padding_each(18.0, 14.0, 18.0, 14.0)
        .fill(fill, st.radius(Radius::L), st.elevation(Elevation::Mid))
        .key(BANNER)
        .on_tap(Msg::Dismiss);
        Some(column(vec![card, spacer().grow(1.0)]).padding_each(12.0, 44.0, 12.0, 0.0).key(BANNER + 1))
    }
}

/// A file picker: why the app asks, and the user's files (name, size in bytes).
#[derive(Clone, Debug, Default)]
pub struct Picker {
    pub why: String,
    pub files: Vec<(String, u64)>,
}

/// The power menu's choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerChoice {
    Off,
    Restart,
}

/// The power menu's keys: the sheet, its rows, Cancel, and the shade around it.
/// The network list's keys.
pub const WIFI_SHEET: u64 = 3400;
pub const WIFI_DONE: u64 = 3401;
pub const WIFI_SHADE: u64 = 3402;
pub const WIFI_NOTE: u64 = 3403;
pub const WIFI_ROW: u64 = 3410;
/// The password sheet's keys.
pub const JOIN_SHEET: u64 = 3500;
pub const JOIN_CANCEL: u64 = 3501;
pub const JOIN_SHOW: u64 = 3502;
pub const JOIN_FIELD: u64 = 3503;
pub const JOIN_NOTE: u64 = 3504;
pub const JOIN_KEYS: u64 = 3505;
pub const JOIN_SHADE: u64 = 3506;
/// Rows the list shows (the strongest networks).
const WIFI_ROWS: usize = 8;
pub const POWER_SHEET: u64 = 3200;
pub const POWER_OFF: u64 = 3201;
pub const POWER_RESTART: u64 = 3202;
pub const POWER_CANCEL: u64 = 3203;
pub const POWER_SHADE: u64 = 3204;

/// The picker's keys: the sheet, its Cancel row, and file row `i` at `PICK_ROW + i`.
pub const PICK_SHEET: u64 = 3000;
pub const PICK_CANCEL: u64 = 3001;
pub const PICK_ROW: u64 = 3100;

fn size_text(n: u64) -> String {
    match n {
        0..1000 => format!("{n} bytes"),
        1000..1_000_000 => format!("{:.1} KB", n as f64 / 1e3),
        _ => format!("{:.1} MB", n as f64 / 1e6),
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Open(usize),
    Close,
    /// The library's search field tapped, and its Cancel.
    SearchOpen,
    SearchClose,
    /// A tap on a node of the app's UI that carries this tag.
    Remote(u32),
    /// The picker's answer: a file's index, or none.
    Pick(Option<usize>),
    /// The low-battery banner tapped away.
    Dismiss,
    /// The power menu's answer: a choice, or none (cancelled).
    Power(Option<PowerChoice>),
    /// The network list: opened, closed, a network tapped.
    WifiOpen,
    WifiClose,
    WifiTap(usize),
    /// The password sheet: a key, show/hide, cancel.
    Key(crate::keyboard::Key),
    JoinShow,
    JoinCancel,
    /// A tap that does nothing (beside a sheet that only closes by its own button).
    Ignore,
    /// The lock screen: a drag (up opens the pad), a tap, Back from the pad.
    LockDrag(Drag),
    LockTap,
    LockBack,
    /// A PIN pad key (lock screen or Settings).
    Pin(crate::system::PinKey),
    /// Settings: opened, back (or closed), a row of the main page tapped, a computer allowed, all forgotten.
    SettingsOpen,
    SettingsBack,
    SettingsRow(usize),
    /// Settings' Place page (D138): a found city tapped (its place among those found).
    PlacePick(usize),
    /// Phone health (D111): a protection's row tapped (its place in `health::Fact::ALL`).
    HealthRow(usize),
    /// About: the system's own line tapped (several in a row light it up).
    AboutTap,
    Allow(usize),
    Forget,
    /// First start (D106): on from the Wi-Fi page (joined or skipped), and its last button.
    FirstNext,
    FirstDone,
    /// Quick settings (D131): pulled down from the status bar, pushed back up, closed by a tap beside it, a tile
    /// tapped, the brightness slider dragged.
    QuickPull(Drag),
    /// The home bar under a finger.
    HomePush(Drag),
    QuickPush(Drag),
    QuickClose,
    QuickTile(crate::quick::Tile),
    Brightness(Drag),
}

/// The network list (W1 1d).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WifiSheet {
    /// None while the scan runs; Err: why there is no list.
    pub nets: Option<Result<Vec<wifiproto::Net>, String>>,
    /// A line under the title: what a tap did or cannot do.
    pub note: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum WifiAsk {
    Scan,
    /// A saved network, joined now.
    Connect(Vec<u8>),
    /// An open network.
    JoinOpen(Vec<u8>),
    /// A new network with its password (typed on the keyboard, D81).
    Join(Vec<u8>, String),
    /// The owner's switch (D131): on or off.
    Power(bool),
}

/// Never shows a password (in a log or a test's failure).
impl std::fmt::Debug for WifiAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            WifiAsk::Scan => write!(f, "Scan"),
            WifiAsk::Connect(n) => write!(f, "Connect({})", String::from_utf8_lossy(n)),
            WifiAsk::JoinOpen(n) => write!(f, "JoinOpen({})", String::from_utf8_lossy(n)),
            WifiAsk::Join(n, _) => write!(f, "Join({}, …)", String::from_utf8_lossy(n)),
            WifiAsk::Power(on) => write!(f, "Power({on})"),
        }
    }
}

/// The library's search (D123): what is typed, and its keyboard.
#[derive(Clone, Default, PartialEq)]
pub struct Search {
    pub text: String,
    pub keyboard: crate::keyboard::Keyboard,
}

/// The password sheet for a new network (D81): what is typed stays here until Join hands it to wifid.
#[derive(Clone, Default, PartialEq)]
pub struct JoinSheet {
    pub name: Vec<u8>,
    pub text: String,
    /// The password shown as typed, not as dots.
    pub show: bool,
    pub keyboard: crate::keyboard::Keyboard,
    /// Sent to wifid, waiting for its answer.
    pub busy: bool,
    /// Why the last try failed.
    pub note: Option<String>,
}

impl JoinSheet {
    /// A WPA passphrase: 8 to 63 printable ASCII characters (the keyboard has no others).
    pub fn ready(&self) -> bool {
        (8..=63).contains(&self.text.len()) && !self.busy
    }
}

impl Home {
    /// wifid's answer to a join with a password: joined (the sheet closes; the list says so) or why not (the
    /// sheet stays with what was typed, to fix it).
    pub fn joined(&mut self, r: Result<String, String>) {
        match (&mut self.join, r) {
            (_, Ok(address)) => {
                self.join = None;
                if let Some(s) = &mut self.wifi_sheet {
                    s.note = Some(format!("Connected: {}", address.trim()));
                }
            }
            (Some(j), Err(e)) => {
                j.busy = false;
                j.note = Some(format!("Not joined: {e}"));
            }
            (None, Err(_)) => {}
        }
    }
}

impl App for Home {
    type Msg = Msg;

    fn feel(&mut self) -> Option<style::Motion> {
        self.feel.take()
    }

    fn update(&mut self, m: Msg) {
        if self.system_update(&m) || self.quick_update(&m) {
            return;
        }
        match m {
            Msg::Open(i) if self.tiles.get(i).is_some_and(|t| t.kind == Kind::Settings) => {
                self.update(Msg::SettingsOpen);
            }
            Msg::Open(i) => {
                self.taps += 1;
                self.open = Some(i);
                // The window takes the screen: the search and its keyboard step away.
                self.search = None;
            }
            Msg::Close => {
                self.taps += 1;
                (self.open, self.push) = (None, None);
            }
            Msg::HomePush(d) => match d.phase {
                Phase::Start | Phase::Move => self.push = Some((d.dx, d.dy)),
                // Far enough or flicked up: home. Else the window springs back to where it was.
                Phase::End if -d.dy > HOME_PUSH || d.vy < -HOME_FLICK => {
                    self.feel = Some(style::Motion::SpatialSlow);
                    self.update(Msg::Close)
                }
                Phase::End => self.push = None,
            },
            Msg::Pick(choice) => {
                self.taps += 1;
                self.picker = None;
                self.picked = Some(choice);
            }
            Msg::WifiOpen => {
                self.taps += 1;
                self.wifi_sheet = Some(WifiSheet::default());
                self.wifi_ask = Some(WifiAsk::Scan);
            }
            Msg::WifiClose => {
                self.taps += 1;
                self.wifi_sheet = None;
            }
            Msg::WifiTap(i) => {
                self.taps += 1;
                let Some(sheet) = &mut self.wifi_sheet else { return };
                let Some(Ok(nets)) = &sheet.nets else { return };
                let Some(n) = nets.get(i) else { return };
                let name = String::from_utf8_lossy(&n.name).into_owned();
                if n.saved {
                    sheet.note = Some(format!("Joining {name}…"));
                    self.wifi_ask = Some(WifiAsk::Connect(n.name.clone()));
                } else if !n.secure {
                    sheet.note = Some(format!("Joining {name}…"));
                    self.wifi_ask = Some(WifiAsk::JoinOpen(n.name.clone()));
                } else {
                    self.join = Some(JoinSheet { name: n.name.clone(), ..Default::default() });
                }
            }
            Msg::Key(k) if self.place_key(k) => {}
            Msg::Key(k) if self.join.is_none() => {
                let Some(s) = &mut self.search else { return };
                // Enter opens the first app found.
                if s.keyboard.press(k, &mut s.text, 40)
                    && let Some(&i) = self.found().first()
                {
                    self.update(Msg::Open(i));
                }
            }
            Msg::Key(k) => {
                let Some(j) = &mut self.join else { return };
                if j.busy {
                    return;
                }
                if j.keyboard.press(k, &mut j.text, 63) && j.ready() {
                    j.busy = true;
                    j.note = None;
                    self.wifi_ask = Some(WifiAsk::Join(j.name.clone(), j.text.clone()));
                }
            }
            Msg::JoinShow => {
                if let Some(j) = &mut self.join {
                    j.show = !j.show;
                }
            }
            Msg::Ignore => {}
            Msg::JoinCancel => {
                self.taps += 1;
                self.join = None;
            }
            Msg::Power(choice) => {
                self.taps += 1;
                self.power_menu = false;
                self.power_choice = choice;
            }
            Msg::Dismiss => {
                self.taps += 1;
                self.warning = None;
            }
            Msg::Remote(tag) => {
                self.taps += 1;
                self.outbox.push(tag);
            }
            // The system screens' own (handled above).
            Msg::LockDrag(_)
            | Msg::LockTap
            | Msg::LockBack
            | Msg::Pin(_)
            | Msg::SettingsOpen
            | Msg::SettingsBack
            | Msg::SettingsRow(_)
            | Msg::PlacePick(_)
            | Msg::HealthRow(_)
            | Msg::AboutTap
            | Msg::Allow(_)
            | Msg::Forget
            | Msg::FirstNext
            | Msg::FirstDone
            | Msg::QuickPull(_)
            | Msg::QuickPush(_)
            | Msg::QuickClose
            | Msg::QuickTile(_)
            | Msg::Brightness(_) => {}
            Msg::SearchOpen => {
                self.taps += 1;
                if self.search.is_none() {
                    self.search = Some(Search::default());
                }
            }
            Msg::SearchClose => {
                self.taps += 1;
                self.search = None;
            }
        }
    }

    fn shade(&self) -> f32 {
        self.style.shadow()
    }

    fn view(&self) -> View<Msg> {
        // The home (D123): glass cards on the sky, then every app in one library with search first. The home
        // screen lies on the wallpaper: the dark style's glass roles.
        let n = &self.night;
        let glass = |v: View<Msg>, r: Radius| {
            v.glass(n.color(Role::GlassStrong), n.radius(r), style::GLASS[0], style::GLASS[1])
        };
        let icon = |i: usize| -> View<Msg> {
            let Some(t) = self.tiles.get(i) else { return spacer().grow(1.0) };
            let inside = match self.app_icon(t) {
                // The app's own icon, drawn at the screen's pixels; the card under it gives the shadow.
                Some(p) => row(vec![]).size(p.width as f32 / self.unit, p.height as f32 / self.unit).pixels(p),
                None => {
                    let initial: String = t.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                    // The stand-in for an icon is a picture: its size is the icon's.
                    text(initial, &self.semibold, 27.0).color(n.color(Role::OnGlass))
                }
            };
            let c = t.colour;
            let face = column(vec![inside])
                .cross(Cross::Center)
                .main(Main::Center)
                .size(ICON, ICON)
                .fill([c[0], c[1], c[2], 1.0], ICON_CORNER, 5.0)
                .morph(THING + i as u64);
            let name = text(t.name.clone(), &self.regular, n.text(TextRole::Small).size)
                .color(n.color(Role::OnGlass))
                .align(ui::Align::Center)
                .width(Size::Grow(1.0));
            // The whole cell takes the tap (wider than the icon, ≥ 48 px).
            let mut v = column(vec![face, name])
                .cross(Cross::Center)
                .main(Main::Center)
                .spacing(7.0)
                .grow(1.0)
                .key(100 + i as u64)
                .on_tap(Msg::Open(i));
            if self.open == Some(i) {
                // Its window has taken over: the icon steps back.
                v = v.scale(0.9).opacity(0.4);
            }
            v
        };

        // Today: the system's own card, the date and what the phone knows itself. Apps' cards (data in a fixed
        // shape the system draws) come with the app life cycle (D96).
        let (day, date) = self.date.split_once(", ").unwrap_or((&self.date, ""));
        let mut lines = vec![
            text(day.to_string(), &self.semibold, n.text(TextRole::Body).size).color(n.color(Role::OnGlassDim)),
            text(date.to_string(), &self.semibold, n.text(TextRole::Display).size).color(n.color(Role::OnGlass)),
        ];
        if let Some(w) = self.battery.as_ref().and_then(power_words) {
            lines.push(text(w, &self.regular, n.text(TextRole::Label).size).color(n.color(Role::OnGlassDim)));
        }
        let today = glass(column(lines).spacing(3.0).padding_each(22.0, 18.0, 22.0, 20.0), Radius::Xl).key(TODAY);

        // Search first: a tap on the field brings the keyboard, the library narrows as letters come.
        let query = self.search.as_ref().map(|s| s.text.as_str());
        let mut field = vec![
            match query {
                Some(q) if !q.is_empty() => {
                    text(q.to_string(), &self.regular, n.text(TextRole::BodyLarge).size).color(n.color(Role::OnGlass))
                }
                _ => text("Search apps".to_string(), &self.regular, n.text(TextRole::BodyLarge).size)
                    .color(n.color(Role::OnGlassDim)),
            }
            .width(Size::Grow(1.0)),
        ];
        if query.is_some() {
            field.push(
                column(vec![
                    text("Cancel".to_string(), &self.semibold, n.text(TextRole::Body).size)
                        .color(n.color(Role::OnGlass)),
                ])
                .main(Main::Center)
                .padding_each(12.0, 0.0, 4.0, 0.0)
                .height(Size::Fixed(52.0))
                .key(SEARCH + 1)
                .on_tap(Msg::SearchClose),
            );
        }
        let search = glass(
            row(field).cross(Cross::Center).padding_each(22.0, 0.0, 14.0, 0.0).height(Size::Fixed(52.0)),
            Radius::Full,
        )
        .key(SEARCH)
        .on_tap(Msg::SearchOpen);

        // The library: every app, by name.
        let found = self.found();
        let title = match query {
            Some(q) if !q.is_empty() => format!("{} found", found.len()),
            _ => "Apps".to_string(),
        };
        let mut shelf = vec![
            text(title, &self.semibold, n.text(TextRole::Label).size)
                .color(n.color(Role::OnGlassDim))
                .padding_each(8.0, 0.0, 0.0, 0.0),
        ];
        if found.is_empty() {
            let q = query.unwrap_or_default();
            shelf.push(
                text(format!("No app called \u{201c}{q}\u{201d}"), &self.regular, n.text(TextRole::Body).size)
                    .color(n.color(Role::OnGlass))
                    .padding_each(8.0, 0.0, 0.0, 6.0),
            );
        }
        shelf.extend(found.chunks(4).map(|c| {
            row((0..4).map(|k| c.get(k).map_or_else(|| spacer().grow(1.0), |&i| icon(i))).collect()).spacing(4.0)
        }));
        let library = glass(column(shelf).spacing(18.0).padding_each(10.0, 16.0, 10.0, 18.0), Radius::Xl).key(LIBRARY);

        // A try: a calm notice above the cards (it moves them down, never covers them).
        let notice = self.try_left.map(|left| {
            let (title, when) = try_words(left);
            let ending = left <= 60;
            let dot = row(vec![]).size(10.0, 10.0).fill(n.color(Role::Warning), 5.0, 0.0);
            let words = column(vec![
                text(title, &self.semibold, n.text(TextRole::Body).size).color(n.color(Role::OnGlass)),
                text(when, &self.regular, n.text(TextRole::Label).size).color(n.color(if ending {
                    Role::OnGlass
                } else {
                    Role::OnGlassDim
                })),
            ])
            .spacing(2.0)
            .grow(1.0);
            glass(
                row(vec![dot, words]).cross(Cross::Center).spacing(14.0).padding_each(18.0, 12.0, 18.0, 12.0),
                Radius::L,
            )
            .key(TRY_NOTE)
        });
        let mut parts: Vec<View<Msg>> = notice.into_iter().collect();
        if query.is_none() {
            parts.push(today);
        }
        parts.extend([search, library]);
        let mut home =
            vec![column(parts).spacing(14.0).padding_each(14.0, 58.0, 14.0, 14.0).scroll().grow(1.0).key(10)];
        if let Some(s) = &self.search {
            // The keyboard on its own raised sheet, as everywhere in the system; Enter opens the first app found.
            let st = &self.style;
            let keys = s.keyboard.view(st, &self.regular, &self.semibold, "Open", !found.is_empty(), Msg::Key);
            home.push(
                column(vec![keys])
                    .cross(Cross::Stretch)
                    .padding_each(0.0, 10.0, 0.0, 10.0)
                    .fill(st.color(Role::SurfaceRaised), st.radius(Radius::Xl), st.elevation(Elevation::High))
                    .key(SEARCH_KEYS),
            );
        }
        let home = column(home).cross(Cross::Stretch).key(11);
        let mut layers = vec![home];
        if let Some(t) = self.open.and_then(|i| self.tiles.get(i).map(|t| (i, t))) {
            let (i, name, c) = (t.0, t.1.name.clone(), t.1.colour);
            let (regular, semibold) = (self.regular.clone(), self.semibold.clone());
            let message = move |m: usize| {
                let from = SENDERS[m * 5 % SENDERS.len()];
                let about = SUBJECTS[m * 7 % SUBJECTS.len()];
                column(vec![
                    text(format!("{from}  ·  #{}", m + 1), &semibold, 15.0),
                    text(about, &regular, 13.0).color([1.0, 1.0, 1.0, 0.7]),
                ])
                .padding_each(16.0, 12.0, 16.0, 12.0)
                .spacing(4.0)
                .fill([1.0, 1.0, 1.0, 0.08], 16.0, 0.0)
            };
            let body = if t.1.is_app() {
                // An app's window: its own UI (empty until its first commit).
                // Tokens the app named are resolved in the user's style here, at every rebuild: a change of
                // style restyles the app with no message to it (D110 (2)).
                let fonts = ui::Fonts { regular: self.regular.clone(), semibold: self.semibold.clone() };
                let ui = self.remote.as_ref().map(|s| s.view(&self.style, &fonts, &Msg::Remote));
                ui.unwrap_or_else(|| column(vec![])).grow(1.0).key(LIST + 1)
            } else {
                list(MESSAGES, 72.0, message).spacing(8.0).padding_each(0.0, 8.0, 0.0, 0.0).grow(1.0).key(LIST)
            };
            // An app's window is a page of the user's style (what the roles an app names are read on); a
            // stand-in tile's window keeps the tile's own colour.
            let st = &self.style;
            let (ground, ink, dim) = if t.1.is_app() {
                (st.color(Role::Background), st.color(Role::OnSurface), st.color(Role::OnSurfaceDim))
            } else {
                ([c[0] * 0.55, c[1] * 0.55, c[2] * 0.55, 1.0], [1.0; 4], [1.0, 1.0, 1.0, 0.75])
            };
            // The home bar: the whole strip takes the finger; pushed up the window follows it, getting smaller.
            let bar = column(vec![row(vec![]).size(120.0, 5.0).fill(dim, 2.5, 0.0)])
                .cross(Cross::Center)
                .main(Main::Center)
                .height(Size::Fixed(HOME_BAR_HEIGHT))
                .key(HOME_BAR)
                .on_tap(Msg::Close)
                .on_drag(Msg::HomePush);
            // The window is the whole screen (D122): it grew out of its tile and goes back into it. Under the
            // finger it is a card again, as far from full size as it has been pushed.
            let pushed = self.push.map(|(dx, dy)| {
                let far = (-dy / HOME_REACH).clamp(0.0, 1.0);
                (1.0 - 0.6 * far, dx * 0.5, dy.min(0.0) * 0.5)
            });
            let window = column(vec![
                text(name, &self.semibold, st.text(TextRole::Display).size)
                    .color(ink)
                    .padding_each(24.0, 0.0, 24.0, 0.0),
                body.padding_each(24.0, 0.0, 24.0, 0.0),
                bar,
            ])
            .spacing(st.space(Space::S))
            .main(Main::Start)
            .cross(Cross::Stretch)
            .padding_each(0.0, 58.0, 0.0, 0.0)
            .fill(ground, if pushed.is_some() { st.radius(Radius::Xl) } else { 0.0 }, 0.0)
            .morph(THING + i as u64)
            .key(1000 + i as u64)
            // A tap on the page is the page's: it stops here (never the home under it).
            .on_tap(Msg::Ignore);
            layers.push(match pushed {
                Some((k, dx, dy)) => window.scale(k).offset(dx, dy).spring(Spring::NONE),
                None => window,
            });
        }
        if let Some(p) = &self.picker {
            // The system's sheet over the app (D64): only what the user taps here is handed over.
            let st = &self.style;
            let (ink, dim) = (st.color(Role::OnSurface), st.color(Role::OnSurfaceDim));
            let size = |t: TextRole| st.text(t).size;
            let row = |i: usize, (name, bytes): &(String, u64)| {
                column(vec![
                    text(name.clone(), &self.semibold, size(TextRole::BodyLarge)).color(ink),
                    text(size_text(*bytes), &self.regular, size(TextRole::Caption)).color(dim),
                ])
                .padding_each(16.0, 10.0, 16.0, 10.0)
                .spacing(st.space(Space::Xxs))
                .height(Size::Fixed(60.0))
                .fill(st.color(Role::Veil), st.radius(Radius::M), 0.0)
                .key(PICK_ROW + i as u64)
                .on_tap(Msg::Pick(Some(i)))
            };
            let mut items = vec![
                text("Choose a file", &self.semibold, size(TextRole::Heading)).color(ink),
                text(p.why.clone(), &self.regular, size(TextRole::Body)).color(dim),
            ];
            if p.files.is_empty() {
                items.push(text("No files yet", &self.regular, size(TextRole::Body)).color(dim));
            }
            items.extend(p.files.iter().take(8).enumerate().map(|(i, f)| row(i, f)));
            items.push(
                column(vec![text("Cancel", &self.semibold, size(TextRole::BodyLarge)).color(ink)])
                    .cross(Cross::Center)
                    .main(Main::Center)
                    .height(Size::Fixed(56.0))
                    .fill(st.color(Role::Veil), st.radius(Radius::M), 0.0)
                    .key(PICK_CANCEL)
                    .on_tap(Msg::Pick(None)),
            );
            let sheet = column(items)
                .spacing(10.0)
                .cross(Cross::Stretch)
                .padding_each(20.0, 22.0, 20.0, 20.0)
                .fill(st.color_at(Role::SurfaceRaised, 0.97), st.radius(Radius::Xl), st.elevation(Elevation::High))
                .key(PICK_SHEET);
            // A tap beside the sheet's rows cancels (it never reaches the app's window below).
            let shade = column(vec![spacer().grow(1.0), sheet])
                .padding_each(12.0, 0.0, 12.0, 24.0)
                .on_tap(Msg::Pick(None))
                .key(PICK_SHEET + 1);
            layers.push(shade);
        }
        // Settings lies on the sky (D132) and takes the place of what was under it (the home's cards, a window):
        // not seen through its glass, not tapped.
        if let Some(s) = &self.settings {
            // It is one thing with its tile (D122): it grows out of it and goes back into it, carried as one
            // picture (its rows are glass).
            let page = self.settings_screen(s);
            layers = vec![match self.tiles.iter().position(|t| t.kind == Kind::Settings) {
                Some(i) => page.morph(THING + i as u64),
                None => page,
            }];
        }
        if let Some(f) = &self.first {
            layers.push(self.first_screen(f));
        }
        // The lock screen takes the place of all but the status bar and the power menu (D84): what is under it is
        // not in the tree at all (not seen through it, not tapped).
        if let Some(l) = &self.lock {
            // A phone with no PIN opens at the lift, and what it opens to is ready by then (D133): the screens
            // stay where they are, painted, unseen and out of reach, so the frame that takes the lock away paints
            // nothing. With a PIN nothing waits under the lock.
            let has_pin = self.pin_state.as_ref().is_none_or(|s| s.pin);
            layers = if has_pin { vec![] } else { layers.into_iter().map(|v| v.opacity(0.0).disabled(true)).collect() };
            layers.push(self.lock_screen(l));
        }
        // Pulled down, the bar draws down quick settings (D131); not over the lock screen (it says no there).
        layers.push(self.status_bar().on_drag(Msg::QuickPull).key(STATUS));
        if self.lock.is_none() {
            layers.extend(self.banner());
        }
        // The password sheet takes the list's place (the list comes back under it when it closes).
        match (&self.join, &self.wifi_sheet) {
            _ if self.lock.is_some() => {}
            (Some(j), _) => layers.push(self.join_sheet(j)),
            (None, Some(w)) => layers.push(self.wifi_list(w)),
            (None, None) => {}
        }
        // Not pulled, the panel waits above the screen, out of reach (D133): its layers are painted before the
        // finger comes, and the pull's first frame paints nothing. Not under the lock screen or the first start.
        match &self.quick {
            _ if self.lock.is_some() => {}
            Some(q) => layers.push(self.quick_panel(q, false)),
            None if self.first.is_none() => layers.push(self.quick_panel(&crate::quick::Quick::default(), true)),
            None => {}
        }
        if self.power_menu {
            layers.push(self.power_sheet());
        }
        stack(layers).key(0)
    }
}

impl Home {
    /// A message handled as the toolkit would hand it over (from the shell's own modules).
    pub(crate) fn update_msg(&mut self, m: Msg) {
        App::update(self, m);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn home() -> Home {
        let f = || {
            FontRef::new(
                text::Font::new(include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf").to_vec()).unwrap(),
            )
        };
        Home {
            choices: style::Choices::default(),
            style: style::Style::default(),
            night: style::Style::default(),
            city: None,
            sky_hue: None,
            regular: f(),
            semibold: f(),
            clock: String::new(),
            date: String::new(),
            open: None,
            push: None,
            feel: None,
            taps: 0,
            search: None,
            tiles: vec![],
            remote: None,
            outbox: vec![],
            picker: None,
            picked: None,
            quick: None,
            brightness: 1.0,
            brightness_ask: None,
            width: 360.0,
            power_menu: false,
            power_choice: None,
            battery: None,
            wifi: None,
            wifi_sheet: None,
            join: None,
            wifi_ask: None,
            unit: 1.0,
            wifi_icons: Default::default(),
            app_icons: Default::default(),
            warning: None,
            warned: None,
            lock: None,
            settings: None,
            pin_ask: None,
            pin_state: None,
            try_end: None,
            try_left: None,
            first: None,
        }
    }

    fn at(p: u8, plugged: bool) -> Option<battery::Battery> {
        let s = if plugged { "Charging" } else { "Discharging" };
        Some(battery::parse(&format!("POWER_SUPPLY_STATUS={s}\nPOWER_SUPPLY_CAPACITY={p}\n"), plugged))
    }

    #[test]
    fn the_sky_shows_under_settings_and_the_lock_screen() {
        let mut h = home();
        assert!(h.sky_seen());
        h.settings = Some(crate::system::Settings::default());
        assert!(h.sky_seen(), "Settings lies on the sky (D132)");
        h.lock_now();
        assert!(h.sky_seen(), "the lock screen takes Settings' place and shows the sky");
    }

    #[test]
    fn a_try_shows_its_countdown_and_warns_in_the_last_minute() {
        assert_eq!(try_words(252).1, "Back to this phone's own system in 4:12");
        assert_eq!(try_words(61).0, "Trying Lumen · nothing is saved");
        assert_eq!(try_words(60), ("Restarting soon", "Back to this phone's own system in 60 s".into()));
        assert_eq!(try_words(0).1, "Back to this phone's own system in 0 s");
        // The state from init sets the end once; Settings then offers no PIN and no developer mode.
        let mut h = home();
        h.take_state(pinproto::State { pin: true, try_left: Some(90), ..Default::default() });
        assert_eq!(h.try_left, Some(90));
        assert!(h.try_end.is_some());
        h.take_state(pinproto::State { pin: true, ..Default::default() });
        assert_eq!((h.try_left, h.try_end), (None, None));
    }

    #[test]
    fn network_list_taps() {
        let mut h = home();
        h.update(Msg::WifiOpen);
        assert_eq!(h.wifi_ask.take(), Some(WifiAsk::Scan));
        let net =
            |secure, saved, name: &[u8]| wifiproto::Net { dbm: -60, mhz: 2412, secure, saved, name: name.to_vec() };
        h.wifi_sheet.as_mut().unwrap().nets =
            Some(Ok(vec![net(true, true, b"a"), net(true, false, b"b"), net(false, false, b"c")]));
        h.update(Msg::WifiTap(0));
        assert_eq!(h.wifi_ask.take(), Some(WifiAsk::Connect(b"a".to_vec())));
        h.update(Msg::WifiTap(1));
        assert_eq!(h.wifi_ask.take(), None, "a new secured network: the password sheet");
        assert_eq!(h.join.as_ref().unwrap().name, b"b");
        use crate::keyboard::Key;
        for c in "short".chars() {
            h.update(Msg::Key(Key::Char(c)));
        }
        h.update(Msg::Key(Key::Enter));
        assert_eq!(h.wifi_ask.take(), None, "under 8 characters: Join does nothing");
        for c in "pass".chars() {
            h.update(Msg::Key(Key::Char(c)));
        }
        h.update(Msg::Key(Key::Enter));
        assert_eq!(h.wifi_ask.take(), Some(WifiAsk::Join(b"b".to_vec(), "shortpass".into())));
        assert!(format!("{:?}", WifiAsk::Join(b"b".to_vec(), "shortpass".into())).find("shortpass").is_none());
        h.update(Msg::Key(Key::Back));
        assert_eq!(h.join.as_ref().unwrap().text, "shortpass", "keys wait while wifid answers");
        h.joined(Err("wrong password".into()));
        let j = h.join.as_ref().unwrap();
        assert!(!j.busy && j.note.as_deref() == Some("Not joined: wrong password") && j.text == "shortpass");
        h.update(Msg::Key(Key::Enter));
        assert!(matches!(h.wifi_ask.take(), Some(WifiAsk::Join(..))));
        h.joined(Ok("192.168.1.20/24\n".into()));
        assert!(h.join.is_none());
        h.update(Msg::WifiTap(1));
        h.update(Msg::JoinCancel);
        assert!(h.join.is_none());
        h.update(Msg::WifiTap(2));
        assert_eq!(h.wifi_ask.take(), Some(WifiAsk::JoinOpen(b"c".to_vec())));
        h.update(Msg::WifiTap(9));
        assert_eq!(h.wifi_ask.take(), None);
        h.update(Msg::WifiClose);
        assert!(h.wifi_sheet.is_none());
    }

    #[test]
    fn the_lock_takes_the_pin_through_init() {
        use crate::system::{PinFor, PinKey};
        use pinproto::{Reply, Request};
        let mut h = home();
        h.pin_state = Some(pinproto::State { pin: true, ..Default::default() });
        h.lock_now();
        assert!(matches!(h.pin_ask.take(), Some((PinFor::State, Request::Lock))));
        h.update(Msg::Pin(PinKey::Digit(1)));
        assert!(h.lock.as_ref().unwrap().pad.is_none(), "no pad before the swipe");
        h.update(Msg::LockTap);
        for d in [1, 2, 3, 4] {
            h.update(Msg::Pin(PinKey::Digit(d)));
        }
        h.update(Msg::Pin(PinKey::Ok));
        assert!(matches!(&h.pin_ask, Some((PinFor::Unlock, Request::Check(p))) if p == b"1234"));
        h.pin_ask = None;
        h.update(Msg::Pin(PinKey::Digit(5)));
        assert!(h.lock.as_ref().unwrap().pad.as_ref().unwrap().digits.is_empty(), "keys wait for init");
        h.pin_answer(PinFor::Unlock, Reply::Wrong { wrong: 1, erase_at: 20, wait: 0 });
        assert_eq!(h.lock.as_ref().unwrap().pad.as_ref().unwrap().note.as_deref(), Some("Wrong PIN"));
        // The screen goes off with the pad open: the next wake starts at the clock, and a late answer opens nothing.
        h.update(Msg::Pin(PinKey::Digit(1)));
        h.update(Msg::Pin(PinKey::Ok));
        h.lock_now();
        assert!(h.lock.as_ref().unwrap().pad.is_none(), "back to the swipe");
        h.pin_answer(PinFor::Unlock, Reply::Ok(vec![]));
        assert!(h.lock.is_some(), "an answer for the closed pad opens nothing");
        h.update(Msg::LockTap);
        for d in [1, 2, 3, 4] {
            h.update(Msg::Pin(PinKey::Digit(d)));
        }
        h.update(Msg::Pin(PinKey::Ok));
        h.pin_answer(PinFor::Unlock, Reply::Ok(vec![]));
        assert!(h.lock.is_none());
        // With no PIN on the phone, the swipe alone unlocks.
        h.pin_state = Some(pinproto::State::default());
        h.lock_now();
        h.update(Msg::LockTap);
        assert!(h.lock.is_none());
    }

    /// D133 under the lock: a phone with no PIN opens at the lift, so its home waits there ready, unseen and out of
    /// reach; with a PIN nothing waits under the lock (D84).
    #[test]
    fn with_no_pin_the_home_waits_ready_under_the_lock_and_takes_no_touch() {
        let (w, hh) = (360.0, 780.0);
        let mut h = home();
        h.width = w;
        h.tiles = tiles(&[], &[], &[], true);
        h.pin_state = Some(pinproto::State::default());
        h.lock_now();
        let mut ui = ui::Ui::new(h, [w, hh], 1.0, render::Mode::Beautiful);
        for f in 0..30 {
            ui.frame(f * 16_666_667);
        }
        let tile = ui.rect(LIBRARY).expect("the home is in the tree under the lock");
        // A touch on the library's first tile is the lock's: it opens the lock and nothing else.
        let finger = |x: f32, y: f32| vec![input::Point { id: 1, x, y, pressure: 1.0 }];
        ui.touch(1_000_000_000, &finger(tile.x + 60.0, tile.y + 70.0));
        ui.touch(1_050_000_000, &[]);
        ui.frame(1_060_000_000);
        assert!(ui.app().lock.is_none(), "the lock took the tap");
        assert!(ui.app().open.is_none() && ui.app().settings.is_none(), "no tile got it");
        // With a PIN: not in the tree at all.
        ui.with(|h| {
            h.pin_state = Some(pinproto::State { pin: true, ..Default::default() });
            h.lock_now();
        });
        ui.frame(1_100_000_000);
        assert!(ui.rect(LIBRARY).is_none() && ui.rect(TODAY).is_none());
    }

    #[test]
    fn the_first_start_screens_show_once_and_never_over_a_lock() {
        use crate::system::{FirstStart, PinFor};
        use pinproto::{Reply, Request, State};
        let first = State { pin: true, locked: false, first_start: true, ..Default::default() };
        // Not a first start: nothing.
        let mut h = home();
        h.take_state(State { pin: true, locked: false, ..Default::default() });
        assert!(h.first.is_none());
        // A first start on a locked phone (the shell came up again later): the lock screen, nothing else.
        h.lock_now();
        h.take_state(State { locked: true, ..first.clone() });
        assert!(h.first.is_none());
        // The owner just chose the PIN: Wi-Fi first; the list is the one Settings opens.
        let mut h = home();
        h.take_state(first.clone());
        assert_eq!(h.first, Some(FirstStart::Wifi));
        h.update(Msg::WifiOpen);
        assert!(h.wifi_sheet.is_some());
        h.update(Msg::WifiClose);
        // The state asked again in between does not start the pages over.
        h.update(Msg::FirstNext);
        h.take_state(first.clone());
        assert_eq!(h.first, Some(FirstStart::Ready));
        // The last button tells init, which forgets the mark; its answer closes the matter.
        h.pin_ask = None;
        h.update(Msg::FirstDone);
        assert!(h.first.is_none());
        assert!(matches!(h.pin_ask, Some((PinFor::State, Request::Welcomed))));
        h.pin_answer(PinFor::State, Reply::Ok(State { pin: true, locked: false, ..Default::default() }.lines()));
        assert!(h.first.is_none() && !h.pin_state.as_ref().unwrap().first_start);
        // Buttons tapped when no first start shows do nothing.
        h.pin_ask = None;
        h.update(Msg::FirstNext);
        h.update(Msg::FirstDone);
        assert!(h.first.is_none() && h.pin_ask.is_none());
    }

    /// Appearance in Settings switches the whole style at once: pages take the new one, what lies on the
    /// wallpaper stays dark, shadows soften on light pages.
    #[test]
    fn appearance_switches_the_style() {
        use style::Role;
        let mut h = home();
        h.tiles = tiles(&[], &[], &[], false);
        h.update(Msg::Open(h.tiles.len() - 1));
        assert!(h.settings.is_some() && h.style.dark && h.shade() == 1.0);
        let dark = h.style.color(Role::Background);
        h.update(Msg::SettingsRow(4));
        assert!(!h.style.dark && !h.choices.dark && h.night.dark);
        assert_ne!(h.style.color(Role::Background), dark);
        assert_eq!(h.night.color(Role::Background), dark);
        assert!(h.shade() < 1.0);
        h.update(Msg::SettingsRow(4));
        assert_eq!((h.style.dark, h.style.color(Role::Background)), (true, dark));
    }

    /// The accent follows the sky (D128) and a pinned accent stays.
    #[test]
    fn the_skys_accent_styles_the_system_unless_one_is_pinned() {
        use style::Role;
        let mut h = home();
        let own = h.style.color(Role::Accent);
        let dusk = Home::sky_hue_under(crate::sun::light_of(0.0, false));
        assert!(dusk.is_some_and(|d| d % crate::system::SKY_HUE_STEP == 0.0), "{dusk:?}");
        assert_eq!(Home::sky_hue_under(crate::sun::NIGHT), None);
        h.set_sky_hue(dusk);
        let amber = h.style.color(Role::Accent);
        assert!(amber != own && amber[0] > amber[2], "{amber:?}");
        assert_eq!(h.night.color(Role::Accent), amber);
        assert!(h.style.unreadable().is_empty());
        // The user's own choices are kept as they were; the light look takes the same accent.
        assert_eq!(h.choices.accent, None);
        h.update(Msg::SettingsOpen);
        h.update(Msg::SettingsRow(4));
        assert!(!h.style.dark && h.sky_hue == dusk && h.style.unreadable().is_empty());
        // Night again: the theme's own.
        h.update(Msg::SettingsRow(4));
        h.set_sky_hue(None);
        assert_eq!(h.style.color(Role::Accent), own);
        // Pinned: the sky changes nothing.
        h.set_look(&style::Choices { accent: Some(140.0), ..h.choices });
        let green = h.style.color(Role::Accent);
        h.set_sky_hue(dusk);
        assert_eq!(h.style.color(Role::Accent), green);
    }

    /// The owner's city (D138): typed on the Place page, taken by its row or by Enter; the keys go to that page
    /// alone while it is open, and a page with nothing found takes nothing.
    #[test]
    fn settings_place_takes_a_city_by_its_row_or_by_enter() {
        use crate::keyboard::Key;
        let mut h = home();
        h.tiles = tiles(&[], &[], &[], false);
        h.update(Msg::Open(h.tiles.len() - 1));
        let kind = |h: &Home| h.settings.as_ref().map(|s| s.page.clone_kind());
        let typed = |h: &mut Home, t: &str| t.chars().for_each(|c| h.update(Msg::Key(Key::Char(c))));
        h.update(Msg::SettingsRow(6));
        assert_eq!((kind(&h), h.city), (Some("place"), None));
        // Nothing typed, or no such city: Enter and a row that is not there take nothing.
        h.update(Msg::Key(Key::Enter));
        typed(&mut h, "qqq");
        h.update(Msg::Key(Key::Enter));
        h.update(Msg::PlacePick(3));
        assert_eq!((kind(&h), h.city), (Some("place"), None));
        // The keys were the page's own: the library's search got none.
        assert!(h.search.is_none());
        (0..3).for_each(|_| h.update(Msg::Key(Key::Back)));
        typed(&mut h, "tok");
        h.update(Msg::Key(Key::Enter));
        assert_eq!((kind(&h), h.city.map(|c| c.name)), (Some("main"), Some("Tokyo")));
        // Again, by a row: the second city found for "san".
        h.update(Msg::SettingsRow(6));
        typed(&mut h, "san");
        let second = place::search("san", 2)[1];
        h.update(Msg::PlacePick(1));
        assert_eq!((kind(&h), h.city), (Some("main"), Some(second)));
        // Back leaves the city as it was.
        h.update(Msg::SettingsRow(6));
        typed(&mut h, "lim");
        h.update(Msg::SettingsBack);
        assert_eq!((kind(&h), h.city), (Some("main"), Some(second)));
        // With Settings shut a row's message does nothing.
        h.update(Msg::SettingsBack);
        h.update(Msg::PlacePick(0));
        assert_eq!(h.city, Some(second));
    }

    #[test]
    fn settings_change_the_pin_in_three_steps() {
        use crate::system::{PinFor, PinKey};
        use pinproto::{Reply, Request};
        let mut h = home();
        h.tiles = tiles(&[], &[], &[], false);
        assert_eq!(h.tiles.last().map(|t| &t.kind), Some(&Kind::Settings));
        h.update(Msg::Open(h.tiles.len() - 1));
        assert!(h.settings.is_some() && h.open.is_none(), "Settings is the shell's own screen");
        h.pin_ask = None;
        h.pin_state = Some(pinproto::State { pin: true, ..Default::default() });
        h.update(Msg::SettingsRow(1));
        let typed = |h: &mut Home, s: &str| {
            for c in s.bytes() {
                h.update(Msg::Pin(PinKey::Digit(c - b'0')));
            }
            h.update(Msg::Pin(PinKey::Ok));
        };
        typed(&mut h, "1234");
        typed(&mut h, "12");
        assert!(h.pin_ask.is_none(), "too short a new PIN is refused here");
        typed(&mut h, "246810");
        typed(&mut h, "246811");
        assert!(h.pin_ask.is_none(), "two different new PINs start the new one over");
        typed(&mut h, "246810");
        typed(&mut h, "246810");
        assert!(matches!(
            &h.pin_ask,
            Some((PinFor::Change, Request::Change(a, b))) if a == b"1234" && b == b"246810"
        ));
        h.pin_answer(PinFor::Change, Reply::Ok(vec![]));
        let s = h.settings.as_ref().unwrap();
        assert!(matches!(s.page, crate::system::Page::Main) && s.note.as_deref() == Some("PIN changed"));
        h.update(Msg::SettingsBack);
        assert!(h.settings.is_none());
    }

    #[test]
    fn low_battery_warns_once_per_threshold_until_on_power() {
        let mut h = home();
        h.set_battery(at(40, false));
        assert_eq!(h.warning, None);
        h.set_battery(at(15, false));
        assert_eq!(h.warning, Some(15));
        h.update(Msg::Dismiss);
        h.set_battery(at(14, false));
        assert_eq!(h.warning, None, "warned about 15 already");
        h.set_battery(at(5, false));
        assert_eq!(h.warning, Some(5), "nearly empty: again");
        h.set_battery(at(5, true));
        assert_eq!((h.warning, h.warned), (None, None), "on power: gone, and the next drop warns again");
        h.set_battery(at(3, false));
        assert_eq!(h.warning, Some(5));
        h.set_battery(None);
        assert_eq!(h.warning, Some(5), "no reading changes nothing");
    }

    #[test]
    fn the_home_bar_takes_a_window_home_when_pushed_far_or_flicked_and_lets_it_back_else() {
        let drag = |phase, dy: f32, vy: f32| Drag { phase, dx: 0.0, dy, vx: 0.0, vy };
        let mut h = home();
        h.tiles = tiles(&[], &[], &[], true);
        let mail = h.tiles.iter().position(|t| t.name == "Mail").unwrap();
        h.update(Msg::Open(mail));
        assert!(!h.sky_seen(), "the window covers the sky");
        // Pushed a little and let go: it stays open; while pushed, the sky shows around it.
        h.update(Msg::HomePush(drag(Phase::Start, 0.0, 0.0)));
        h.update(Msg::HomePush(drag(Phase::Move, -40.0, 0.0)));
        assert!(h.push.is_some() && h.sky_seen());
        h.update(Msg::HomePush(drag(Phase::End, -40.0, 0.0)));
        assert_eq!((h.open, h.push), (Some(mail), None));
        // Pushed far: home.
        h.update(Msg::HomePush(drag(Phase::Move, -(HOME_PUSH + 1.0), 0.0)));
        h.update(Msg::HomePush(drag(Phase::End, -(HOME_PUSH + 1.0), 0.0)));
        assert_eq!((h.open, h.push), (None, None));
        // A flick from near the bottom: home too. A tap on the bar as well.
        h.update(Msg::Open(mail));
        h.update(Msg::HomePush(drag(Phase::Move, -10.0, -900.0)));
        h.update(Msg::HomePush(drag(Phase::End, -10.0, -900.0)));
        assert_eq!(h.open, None);
        // A window taken home by the hand lands and is felt (D124); one that springs back or is tapped shut is not.
        assert_eq!(App::feel(&mut h), Some(style::Motion::SpatialSlow));
        h.update(Msg::Open(mail));
        h.update(Msg::HomePush(drag(Phase::End, -40.0, 0.0)));
        h.update(Msg::Close);
        assert_eq!(h.open, None);
        assert_eq!(App::feel(&mut h), None);
    }

    #[test]
    fn the_library_searches_by_name_and_enter_opens_the_first_found() {
        let mut h = home();
        h.tiles = tiles(&[], &[], &[], true);
        let names = |h: &Home| h.found().iter().map(|&i| h.tiles[i].name.clone()).collect::<Vec<_>>();
        let all = names(&h);
        assert_eq!(all.len(), h.tiles.len());
        assert!(all.windows(2).all(|w| w[0].to_lowercase() <= w[1].to_lowercase()), "by name: {all:?}");
        h.update(Msg::SearchOpen);
        for c in "ma".chars() {
            h.update(Msg::Key(crate::keyboard::Key::Char(c)));
        }
        assert_eq!(names(&h), ["Mail", "Maps"]);
        // Any case, and nothing found says so (Enter then opens nothing).
        h.update(Msg::Key(crate::keyboard::Key::Char('z')));
        assert!(h.found().is_empty());
        h.update(Msg::Key(crate::keyboard::Key::Enter));
        assert_eq!(h.open, None);
        h.update(Msg::Key(crate::keyboard::Key::Back));
        h.update(Msg::Key(crate::keyboard::Key::Enter));
        let mail = h.tiles.iter().position(|t| t.name == "Mail");
        assert_eq!(h.open, mail, "Enter opens the first found");
        assert!(h.search.is_none(), "the window takes the screen");
        // Cancel closes the search and shows every app again.
        h.update(Msg::Close);
        h.update(Msg::SearchOpen);
        h.update(Msg::Key(crate::keyboard::Key::Char('x')));
        h.update(Msg::SearchClose);
        assert!(h.search.is_none());
        assert_eq!(names(&h), all);
    }

    #[test]
    fn only_installed_apps_unless_the_demo() {
        let t = tiles(&[], &[], &[], false);
        assert!(t.len() == 1 && t[0].kind == Kind::Settings, "no placeholder apps on a phone (D85): only Settings");
        let t = tiles(&[], &[], &[], true);
        assert_eq!(t.len(), APPS.len());
        assert!(t.iter().all(|t| t.kind == Kind::Demo || (t.name == "Settings" && t.kind == Kind::Settings)));
        let installed: Vec<Own> = (0..LIBRARY_MAX + 10)
            .map(|i| Own { id: format!("org.x.a{i}"), name: format!("A{i}"), icon: None })
            .collect();
        let t = tiles(&installed[..2], &[("Mail".into(), "/bin/hello".into())], &[], false);
        assert_eq!(t.len(), 4);
        assert_eq!(t[3].kind, Kind::Settings);
        assert_eq!(t[0].kind, Kind::Installed("org.x.a0".into()));
        assert_eq!(t[1].name, "A1");
        assert_eq!(t[2].kind, Kind::Program("/bin/hello".into()));
        // With the demo, an `--app` program takes the built-in tile of its name, once.
        let t = tiles(&installed[..2], &[("Mail".into(), "/bin/hello".into())], &[], true);
        assert_eq!(t.iter().filter(|t| t.name == "Mail").count(), 1);
        assert!(t.iter().any(|t| t.name == "Mail" && t.kind == Kind::Program("/bin/hello".into())));
        // A full library keeps the `--app` tile and Settings; installed apps past its bound are left out.
        let t = tiles(&installed, &[("Mail".into(), "/bin/hello".into())], &[], true);
        assert_eq!(t.len(), LIBRARY_MAX);
        assert!(t.iter().any(|t| t.name == "Mail"));
        assert_eq!(t.iter().filter(|t| matches!(t.kind, Kind::Installed(_))).count(), LIBRARY_MAX - 2);
        // Settings has the system's own icon.
        assert!(t.iter().any(|t| t.kind == Kind::Settings && t.icon.is_some()));
        // An app keeps its colour.
        assert_eq!(icon_colour("org.lumen.hello"), icon_colour("org.lumen.hello"));
    }
}
