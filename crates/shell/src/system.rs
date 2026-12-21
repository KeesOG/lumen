//! The system's own screens in the shell: the lock screen (D84) and Settings (D87), and the PIN pad both use.
//!
//! The shell only draws the pad: the digits go once to init over [`pinproto`], which checks them with the boot
//! guard and its wrong-PIN count (D61) and answers. The lock screen covers everything on every wake; with no PIN on
//! the phone (nothing to check against) a swipe up opens it. Settings lists Wi-Fi, Change PIN, Developer mode
//! (turned on with the PIN until the next restart; computers asking to connect are allowed here) and About.

use crate::home::{Home, Msg};
use style::{Radius, Role, Space, TextRole};
use ui::{Cross, Main, Phase, Size, View, column, row, spacer, text};

/// A key of the PIN pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinKey {
    Digit(u8),
    Delete,
    Ok,
}

/// What a PIN request was for: the answer goes back there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinFor {
    State,
    Unlock,
    Change,
    Developer,
    Allow,
    Forget,
    /// The health report (D111).
    Health,
}

/// The PIN pad's state: what is typed (wiped when dropped), its title and the line under the dots.
#[derive(Debug, Default)]
pub struct PinPad {
    pub title: String,
    pub digits: Vec<u8>,
    pub note: Option<String>,
    /// Sent to init, waiting for its answer.
    pub busy: bool,
}

impl PinPad {
    pub fn new(title: &str) -> PinPad {
        PinPad { title: title.into(), digits: Vec::with_capacity(pinproto::MAX_PIN), note: None, busy: false }
    }

    /// A key: Some(the digits) when OK takes them (the pad is empty again).
    pub fn press(&mut self, k: PinKey) -> Option<Vec<u8>> {
        if self.busy {
            return None;
        }
        match k {
            PinKey::Digit(d) if self.digits.len() < pinproto::MAX_PIN => self.digits.push(b'0' + d.min(9)),
            PinKey::Digit(_) => {}
            PinKey::Delete => {
                if let Some(last) = self.digits.last_mut() {
                    *last = 0;
                }
                self.digits.pop();
            }
            PinKey::Ok if self.digits.is_empty() => {}
            PinKey::Ok => return Some(std::mem::replace(&mut self.digits, Vec::with_capacity(pinproto::MAX_PIN))),
        }
        None
    }

    /// Clears what is typed (wiped).
    pub fn clear(&mut self) {
        lsys::wipe(&mut self.digits);
        self.digits.clear();
    }
}

impl Drop for PinPad {
    fn drop(&mut self) {
        lsys::wipe(&mut self.digits);
    }
}

/// The lock screen: the clock until a swipe up, then the pad.
#[derive(Debug, Default)]
pub struct Lock {
    pub pad: Option<PinPad>,
    /// How far the clock follows a finger dragging up (units, ≤ 0).
    pub lift: f32,
}

/// A swipe up of this many units opens the pad.
const LIFT: f32 = 60.0;

/// Settings' pages.
#[derive(Debug, Default)]
pub enum Page {
    #[default]
    Main,
    /// Change PIN: the current PIN, then the new one twice.
    ChangePin {
        old: Option<Vec<u8>>,
        first: Option<Vec<u8>>,
    },
    /// Developer mode off: the PIN turns it on.
    DevPin,
    /// Developer mode on: the computers asking and allowed.
    Developer,
    About,
    /// The owner's city (D138): what is typed and its keyboard; the cities found are below the field.
    Place {
        text: String,
        keyboard: crate::keyboard::Keyboard,
    },
    /// Phone health (D111): the verdict, the protections and the system's numbers; one protection in depth.
    Health,
    HealthItem(health::Fact),
}

impl Page {
    /// Which page it is, for tests.
    #[cfg(test)]
    pub(crate) fn clone_kind(&self) -> &'static str {
        match self {
            Page::Main => "main",
            Page::Health => "health",
            Page::HealthItem(_) => "health-item",
            Page::Place { .. } => "place",
            _ => "other",
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Page::ChangePin { old, first } = self {
            for v in [old, first].into_iter().flatten() {
                lsys::wipe(v);
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct Settings {
    pub page: Page,
    pub pad: Option<PinPad>,
    /// A line on the main page: what the last step did.
    pub note: Option<String>,
    /// About's lines, read when it opens.
    pub about: Vec<(String, String)>,
    /// Forget was tapped once: the next tap forgets every allowed computer.
    pub forget_armed: bool,
    /// init's health report (D111), asked each time the page opens; None until it answers.
    pub health: Option<health::Report>,
    /// Taps in a row on About's own line: from [`SPARK_AT`] it lights up ([`lumens`]).
    pub spark: u8,
}

/// The first-start screens the shell shows after the owner chose the PIN on init's screen (D106).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstStart {
    /// Join Wi-Fi, or skip it.
    Wifi,
    Ready,
}

pub const FIRST: u64 = 5600;

/// The sky's accent moves in steps of this many degrees of hue: too small to see as a step, and the system is
/// not styled anew every minute of a long dusk.
pub const SKY_HUE_STEP: f32 = 3.0;

/// Keys of the system screens.
pub const LOCK: u64 = 5000;
pub const LOCK_PAD: u64 = 5100;
pub const SETTINGS: u64 = 5200;
pub const SETTINGS_PAD: u64 = 5300;
pub const SETTINGS_ROW: u64 = 5400;
/// The Place page: its field, its keyboard's sheet, its list, then a row per city found.
pub const PLACE: u64 = 5450;
/// The most cities shown for what is typed.
pub const PLACE_MOST: usize = 12;

/// What a request answered as a line for the pad, and the wait it asks for.
fn wrong_line(r: &pinproto::Reply) -> String {
    match r {
        pinproto::Reply::Wrong { wrong, erase_at, wait } => {
            let left = erase_at.saturating_sub(*wrong);
            let mut s = if *wrong >= 5 && left > 0 {
                format!("Wrong PIN · {left} tries left before all data is erased")
            } else {
                "Wrong PIN".to_string()
            };
            if *wait > 0 {
                s += &format!(" · wait {}", seconds(*wait));
            }
            s
        }
        pinproto::Reply::Wait(s) => format!("Too many wrong PINs: wait {}", seconds(*s)),
        pinproto::Reply::Erased => "All data is erased: the phone starts over".into(),
        pinproto::Reply::Error(e) => format!("Not checked: {e}"),
        pinproto::Reply::Ok(_) => String::new(),
    }
}

fn seconds(s: u64) -> String {
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s.div_ceil(60)),
        _ => format!("{} h", s.div_ceil(3600)),
    }
}

/// About's lines, from what the kernel reports.
fn about() -> Vec<(String, String)> {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let mut v = vec![("System".to_string(), "LumenOS".to_string())];
    if let Some(m) = read("/proc/device-tree/model") {
        let m = m.trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
        if !m.is_empty() {
            v.push(("Model".into(), m));
        }
    }
    if let Some(k) = read("/proc/sys/kernel/osrelease") {
        v.push(("Kernel".into(), k.trim().to_string()));
    }
    let kib = read("/proc/meminfo").and_then(|m| {
        let l = m.lines().find(|l| l.starts_with("MemTotal:"))?;
        l.split_whitespace().nth(1)?.parse::<u64>().ok()
    });
    if let Some(k) = kib {
        v.push(("Memory".into(), format!("{:.1} GB", k as f64 / 1024.0 / 1024.0)));
    }
    v
}

impl Home {
    /// The screen went off: the lock screen covers everything until the PIN (D84). Each wake starts at the clock:
    /// a pad left open is closed (what was typed wiped), and a check still in flight no longer opens it.
    pub fn lock_now(&mut self) {
        self.quick = None;
        self.lock = Some(Lock::default());
        self.search = None;
        // init holds the lock (it answers with the state, now locked): the shell only shows it.
        self.pin_ask = Some((PinFor::State, pinproto::Request::Lock));
    }

    fn ask_pin(&mut self, f: PinFor, r: pinproto::Request) {
        self.pin_ask = Some((f, r));
    }

    /// Opens the pad on the lock screen, or (no PIN on the phone) unlocks.
    fn lock_open(&mut self) {
        let has_pin = self.pin_state.as_ref().is_none_or(|s| s.pin);
        if !has_pin {
            self.lock = None;
            return;
        }
        if let Some(l) = &mut self.lock {
            l.lift = 0.0;
            l.pad.get_or_insert_with(|| PinPad::new("Enter your PIN"));
        }
    }

    /// Messages of the system screens; false: not one of theirs.
    pub fn system_update(&mut self, m: &Msg) -> bool {
        match m {
            Msg::LockDrag(d) => {
                let Some(l) = &mut self.lock else { return true };
                if d.phase == Phase::End {
                    let open = l.lift < -LIFT;
                    l.lift = 0.0;
                    if open {
                        self.lock_open();
                    }
                } else if l.pad.is_none() {
                    l.lift = d.dy.min(0.0);
                }
            }
            Msg::LockTap => {
                if self.lock.as_ref().is_some_and(|l| l.pad.is_none()) {
                    self.lock_open();
                }
            }
            Msg::LockBack => {
                if let Some(l) = &mut self.lock
                    && l.pad.as_ref().is_some_and(|p| !p.busy)
                {
                    l.pad = None;
                }
            }
            Msg::Pin(k) => self.pin_key(*k),
            Msg::FirstNext => {
                self.taps += 1;
                if self.first.is_some() {
                    self.first = Some(FirstStart::Ready);
                }
            }
            Msg::FirstDone => {
                self.taps += 1;
                if self.first.take().is_some() {
                    // Init forgets the mark and answers with the state, now without it.
                    self.ask_pin(PinFor::State, pinproto::Request::Welcomed);
                }
            }
            Msg::SettingsOpen => {
                self.taps += 1;
                self.settings = Some(Settings::default());
                self.ask_pin(PinFor::State, pinproto::Request::State);
            }
            Msg::SettingsBack => {
                self.taps += 1;
                let Some(s) = &mut self.settings else { return true };
                if s.pad.as_ref().is_some_and(|p| p.busy) {
                    return true;
                }
                s.forget_armed = false;
                match s.page {
                    Page::Main => self.settings = None,
                    Page::HealthItem(_) => s.page = Page::Health,
                    _ => {
                        s.page = Page::Main;
                        s.pad = None;
                    }
                }
            }
            Msg::SettingsRow(0) => {
                self.taps += 1;
                self.wifi_sheet = Some(crate::home::WifiSheet::default());
                self.wifi_ask = Some(crate::home::WifiAsk::Scan);
            }
            Msg::SettingsRow(4) => {
                // Dark or light, at once and everywhere: every view is rebuilt from the new style, apps' trees
                // too. Not kept yet: the phone starts dark (K1 step 7 keeps the choices).
                self.taps += 1;
                let choices = style::Choices { dark: !self.choices.dark, ..self.choices };
                self.set_look(&choices);
            }
            Msg::SettingsRow(i) => {
                self.taps += 1;
                let (pin, dev) = self.pin_state.as_ref().map_or((false, false), |s| (s.pin, s.developer));
                let Some(s) = &mut self.settings else { return true };
                s.note = None;
                match i {
                    1 if pin => {
                        s.page = Page::ChangePin { old: None, first: None };
                        s.pad = Some(PinPad::new("Enter your current PIN"));
                    }
                    1 => s.note = Some("This phone keeps no PIN".into()),
                    2 if dev => s.page = Page::Developer,
                    2 if pin => {
                        s.page = Page::DevPin;
                        s.pad = Some(PinPad::new("Enter your PIN"));
                    }
                    2 => s.note = Some("Developer mode needs a PIN on the phone".into()),
                    3 => {
                        s.about = about();
                        s.page = Page::About;
                        s.spark = 0;
                    }
                    6 => s.page = Page::Place { text: String::new(), keyboard: Default::default() },
                    5 => {
                        // Asked anew each time: the report is what holds now, not what held at the last look.
                        s.page = Page::Health;
                        self.ask_pin(PinFor::Health, pinproto::Request::Health);
                    }
                    _ => {}
                }
            }
            Msg::PlacePick(i) => {
                self.taps += 1;
                self.pick_place(*i);
            }
            Msg::AboutTap => {
                self.taps += 1;
                if let Some(s) = &mut self.settings {
                    // Past the brightest it is as it was.
                    s.spark = if lumens(s.spark.saturating_add(1)).is_none() && s.spark >= SPARK_AT {
                        0
                    } else {
                        s.spark.saturating_add(1)
                    };
                }
            }
            Msg::HealthRow(i) => {
                self.taps += 1;
                if let (Some(s), Some(f)) = (&mut self.settings, health::Fact::ALL.get(*i)) {
                    s.page = Page::HealthItem(*f);
                }
            }
            Msg::Allow(i) => {
                self.taps += 1;
                let hex = self.pin_state.as_ref().and_then(|s| s.asking.get(*i).cloned());
                if let Some(h) = hex {
                    self.ask_pin(PinFor::Allow, pinproto::Request::Allow(h));
                }
            }
            Msg::Forget => {
                self.taps += 1;
                let Some(s) = &mut self.settings else { return true };
                s.forget_armed = !s.forget_armed;
                if !s.forget_armed {
                    self.ask_pin(PinFor::Forget, pinproto::Request::Forget);
                }
            }
            _ => return false,
        }
        true
    }

    /// A pad key: on the lock screen's pad when it is up, else Settings'.
    fn pin_key(&mut self, k: PinKey) {
        if let Some(l) = &mut self.lock {
            let Some(pad) = &mut l.pad else { return };
            if let Some(pin) = pad.press(k) {
                pad.busy = true;
                pad.note = Some("Checking…".into());
                self.ask_pin(PinFor::Unlock, pinproto::Request::Check(pin));
            }
            return;
        }
        let Some(s) = &mut self.settings else { return };
        let Some(pad) = &mut s.pad else { return };
        let Some(mut pin) = pad.press(k) else { return };
        let ask = match &mut s.page {
            Page::DevPin => Some((PinFor::Developer, pinproto::Request::Developer(pin))),
            Page::ChangePin { old, first } => match (old.is_some(), first.take()) {
                (false, _) => {
                    *old = Some(pin);
                    pad.title = "Choose a new PIN".into();
                    pad.note = Some(format!("{} digits or more; longer is stronger", pinproto::MIN_PIN));
                    None
                }
                (true, None) if pin.len() < pinproto::MIN_PIN => {
                    lsys::wipe(&mut pin);
                    pad.note = Some(format!("At least {} digits", pinproto::MIN_PIN));
                    None
                }
                (true, None) => {
                    *first = Some(pin);
                    pad.title = "Enter it again".into();
                    pad.note = None;
                    None
                }
                (true, Some(mut f)) if f != pin => {
                    lsys::wipe(&mut f);
                    lsys::wipe(&mut pin);
                    pad.title = "Choose a new PIN".into();
                    pad.note = Some("The two PINs differ: choose it again".into());
                    None
                }
                (true, Some(mut f)) => {
                    lsys::wipe(&mut f);
                    let cur = old.take().unwrap_or_default();
                    Some((PinFor::Change, pinproto::Request::Change(cur, pin)))
                }
            },
            _ => {
                lsys::wipe(&mut pin);
                None
            }
        };
        if let Some((f, r)) = ask {
            pad.busy = true;
            pad.note = Some("Checking…".into());
            self.ask_pin(f, r);
        }
    }

    /// init's answer to a PIN request.
    pub fn pin_answer(&mut self, f: PinFor, r: pinproto::Reply) {
        let ok = matches!(r, pinproto::Reply::Ok(_));
        match f {
            PinFor::State => {
                if let pinproto::Reply::Ok(lines) = &r {
                    self.take_state(pinproto::State::parse(lines));
                }
            }
            PinFor::Health => {
                // No answer, or an init that does not know the question: an empty report, which says so.
                let report = match &r {
                    pinproto::Reply::Ok(lines) => health::Report::parse(lines),
                    _ => health::Report::default(),
                };
                if let Some(s) = &mut self.settings {
                    s.health = Some(report);
                }
            }
            PinFor::Unlock => {
                // Only the pad that asked takes the answer (the screen went off since: the lock starts over).
                let Some(pad) = self.lock.as_mut().and_then(|l| l.pad.as_mut()).filter(|p| p.busy) else { return };
                if ok {
                    self.lock = None;
                    return;
                }
                pad.busy = false;
                pad.clear();
                pad.note = Some(wrong_line(&r));
            }
            PinFor::Change | PinFor::Developer => {
                let Some(s) = &mut self.settings else { return };
                if ok {
                    s.pad = None;
                    if f == PinFor::Change {
                        s.page = Page::Main;
                        s.note = Some("PIN changed".into());
                    } else {
                        s.page = Page::Developer;
                    }
                    self.ask_pin(PinFor::State, pinproto::Request::State);
                    return;
                }
                let Some(pad) = &mut s.pad else { return };
                pad.busy = false;
                pad.clear();
                pad.note = Some(wrong_line(&r));
                if let Page::ChangePin { old, first } = &mut s.page {
                    // A wrong current PIN: start over from it.
                    for v in [old.take(), first.take()].into_iter().flatten() {
                        let mut v = v;
                        lsys::wipe(&mut v);
                    }
                    pad.title = "Enter your current PIN".into();
                }
            }
            PinFor::Allow | PinFor::Forget => {
                if let (false, Some(s)) = (ok, &mut self.settings) {
                    s.note = Some(r.text().trim().trim_start_matches("error ").to_string());
                }
                self.ask_pin(PinFor::State, pinproto::Request::State);
            }
        }
    }

    /// The PIN pad: title, a dot per digit, the note, then the keys (each cell ≥ 48 px).
    /// `glass`: over the wallpaper (the lock screen); otherwise on a page of the user's style (Settings).
    fn pin_pad(&self, pad: &PinPad, base: u64, glass: bool) -> View<Msg> {
        let k = pad.digits.len();
        let (st, ink, pane) = if glass {
            (&self.night, Role::OnGlass, Role::Glass)
        } else {
            (&self.style, Role::OnSurface, Role::Surface)
        };
        let dots: Vec<View<Msg>> = (0..k.max(1))
            .map(|_| {
                row(vec![]).size(12.0, 12.0).fill(
                    st.color_at(ink, if k == 0 { 0.0 } else { 1.0 }),
                    st.radius(Radius::Full),
                    0.0,
                )
            })
            .collect();
        let note = pad.note.clone().unwrap_or_default();
        let key = |i: u64, k: PinKey| -> View<Msg> {
            let (label, size, disc) = match k {
                // A digit is the key's face, not text of the type scale: it does not grow with the text size.
                PinKey::Digit(d) => (d.to_string(), 30.0, true),
                PinKey::Delete => ("Delete".to_string(), st.text(TextRole::Body).size, false),
                PinKey::Ok => ("OK".to_string(), st.text(TextRole::Subheading).size, false),
            };
            let alpha = if pad.busy { 0.35 } else { 1.0 };
            let face = column(vec![text(label, &self.semibold, size).color(st.color_at(ink, alpha))])
                .cross(Cross::Center)
                .main(Main::Center)
                .size(68.0, 68.0)
                .fill(st.color_at(pane, if disc { alpha } else { 0.0 }), st.radius(Radius::Full), 0.0);
            column(vec![face])
                .cross(Cross::Center)
                .main(Main::Center)
                .size(96.0, 78.0)
                .key(base + 10 + i)
                .on_tap(Msg::Pin(k))
        };
        let d = PinKey::Digit;
        let keys = [d(1), d(2), d(3), d(4), d(5), d(6), d(7), d(8), d(9), PinKey::Delete, d(0), PinKey::Ok];
        let rows = (0..4)
            .map(|r| row((0..3).map(|c| key(r * 3 + c, keys[(r * 3 + c) as usize])).collect()).main(Main::Center))
            .collect();
        column(vec![
            text(pad.title.clone(), &self.semibold, st.text(TextRole::Heading).size).color(st.color(ink)).key(base + 1),
            row(dots).spacing(10.0).main(Main::Center).height(Size::Fixed(20.0)).key(base + 2),
            text(note, &self.regular, st.text(TextRole::Label).size)
                .color(st.color(Role::Warning))
                .align(ui::Align::Center)
                .width(Size::Grow(1.0))
                .key(base + 3),
            column(rows).key(base + 4),
        ])
        .spacing(18.0)
        .cross(Cross::Center)
        .key(base)
    }

    /// Takes the system style as the user chose it (D110): pages and sheets in it, what lies on the wallpaper
    /// in its dark form. Icons drawn in the old colours are dropped.
    pub fn set_look(&mut self, choices: &style::Choices) {
        let theme = style::Theme::default();
        self.choices = *choices;
        // The accent: the one the user pinned, else the sky's (D128), else the theme's.
        let with = style::Choices { accent: choices.accent.or(self.sky_hue), ..*choices };
        self.style = theme.resolve(&with, None);
        self.night = theme.resolve(&style::Choices { dark: true, ..with }, None);
        self.wifi_icons.borrow_mut().clear();
    }

    /// The accent the sky gives under `light` (D128), in whole steps of [`SKY_HUE_STEP`] degrees: what
    /// [`Home::set_sky_hue`] takes.
    pub fn sky_hue_under(light: crate::sun::Light) -> Option<f32> {
        let h = crate::sky::accent(light, style::Theme::default().accent.hue)?;
        Some(((h / SKY_HUE_STEP).round() * SKY_HUE_STEP).rem_euclid(360.0))
    }

    /// Takes the sky's accent: everything is styled anew, as after a choice in Appearance.
    pub fn set_sky_hue(&mut self, hue: Option<f32>) {
        self.sky_hue = hue;
        let choices = self.choices;
        self.set_look(&choices);
    }

    /// The lock screen: over everything, every tap its own.
    pub fn lock_screen(&self, l: &Lock) -> View<Msg> {
        let (day, rest) = self.date.split_once(", ").unwrap_or((&self.date, ""));
        let n = &self.night;
        let body = match &l.pad {
            None => column(vec![
                spacer().height(Size::Fixed(70.0)),
                // The clock is the screen's picture: its size is its own.
                text(self.clock.clone(), &self.semibold, 84.0).color(n.color(Role::OnGlass)).key(LOCK + 1),
                text(format!("{day} {rest}"), &self.semibold, n.text(TextRole::Subheading).size)
                    .color(n.color_at(Role::OnGlass, 0.85))
                    .key(LOCK + 2),
                spacer().grow(1.0),
                text("Swipe up to unlock", &self.regular, n.text(TextRole::Body).size)
                    .color(n.color(Role::OnGlassDim))
                    .key(LOCK + 3),
            ])
            .cross(Cross::Center)
            .spacing(4.0)
            .offset(0.0, l.lift)
            .opacity((1.0 + l.lift / (LIFT * 3.0)).clamp(0.2, 1.0)),
            Some(pad) => column(vec![
                spacer().grow(1.0),
                self.pin_pad(pad, LOCK_PAD, true),
                column(vec![text("Back", &self.regular, n.text(TextRole::Body).size).color(n.color(Role::OnGlassDim))])
                    .cross(Cross::Center)
                    .main(Main::Center)
                    .size(120.0, style::TOUCH_MIN)
                    .key(LOCK + 4)
                    .on_tap(Msg::LockBack),
            ])
            .cross(Cross::Center)
            .spacing(8.0),
        };
        let shade = if l.pad.is_some() { 1.0 } else { 0.45 };
        column(vec![body.grow(1.0)])
            .cross(Cross::Stretch)
            .padding_each(14.0, 44.0, 14.0, 26.0)
            // The wallpaper, dimmed (more behind the pad).
            .fill(n.color_at(Role::Scrim, shade), 0.0, 0.0)
            .on_tap(Msg::LockTap)
            .on_drag(Msg::LockDrag)
            .key(LOCK)
    }

    /// What init says about the PIN, the lock and a first start. The first-start screens open once, when init
    /// says the owner just chose this phone's first PIN, and never over a locked phone.
    pub fn take_state(&mut self, state: pinproto::State) {
        if state.first_start && !state.locked && self.first.is_none() && self.lock.is_none() {
            self.first = Some(FirstStart::Wifi);
        }
        if !state.first_start {
            self.first = None;
        }
        // A try's end, on this process's clock: counted down here from then on (init is asked only once).
        self.try_end = state.try_left.map(|s| lsys::monotonic_ns().saturating_add(s.saturating_mul(1_000_000_000)));
        self.try_left = state.try_left;
        self.pin_state = Some(state);
    }

    /// First start, after the PIN (D106): Wi-Fi (the network list is the one Settings opens), then "ready".
    pub fn first_screen(&self, f: &FirstStart) -> View<Msg> {
        let button = |label: &str, strong: bool, key: u64, m: Msg| {
            let n = &self.night;
            column(vec![text(label, &self.semibold, n.text(TextRole::Subheading).size).color(n.color(Role::OnGlass))])
                .cross(Cross::Center)
                .main(Main::Center)
                .height(Size::Fixed(56.0))
                .fill(
                    if strong { n.color(Role::GlassStrong) } else { n.color_at(Role::Glass, 0.6) },
                    n.radius(Radius::Full),
                    0.0,
                )
                .key(key)
                .on_tap(m)
        };
        let online = self.wifi.as_ref().filter(|w| w.state == wifiproto::State::Online);
        let (title, lines, buttons): (&str, Vec<String>, Vec<View<Msg>>) = match f {
            FirstStart::Wifi => {
                let (lines, next) = match online {
                    Some(w) if !w.network.is_empty() => {
                        (vec![format!("Connected to {}.", String::from_utf8_lossy(&w.network))], "Next")
                    }
                    Some(_) => (vec!["Connected.".to_string()], "Next"),
                    None => (
                        vec![
                            "Join a network now, or later in Settings.".to_string(),
                            "Lumen works without one.".to_string(),
                        ],
                        "Skip for now",
                    ),
                };
                let mut b = Vec::new();
                if online.is_none() {
                    b.push(button("Choose a network", true, FIRST + 1, Msg::WifiOpen));
                }
                b.push(button(next, online.is_some(), FIRST + 2, Msg::FirstNext));
                ("Wi-Fi", lines, b)
            }
            FirstStart::Ready => (
                "You are ready",
                vec![
                    "Your PIN locks this phone and its data.".to_string(),
                    "Nothing about you was sent anywhere.".to_string(),
                    "Everything else is in Settings.".to_string(),
                ],
                vec![button("Start", true, FIRST + 3, Msg::FirstDone)],
            ),
        };
        // Centred, on the night colour of init's welcome and PIN screens: one look across the seam (D106 (3)).
        let centred = |v: View<Msg>| column(vec![v]).cross(Cross::Center);
        let n = &self.night;
        let title = text(title, &self.semibold, n.text(TextRole::Title).size).color(n.color(Role::OnGlass));
        let mut items = vec![spacer().grow(1.0), centred(title)];
        let body = n.text(TextRole::Body).size;
        items.extend(lines.into_iter().map(|l| centred(text(l, &self.regular, body).color(n.color(Role::OnGlassDim)))));
        items.push(spacer().grow(1.4));
        items.extend(buttons);
        column(items)
            .spacing(n.space(Space::M))
            .cross(Cross::Stretch)
            .padding_each(32.0, 52.0, 32.0, 64.0)
            .fill(style::NIGHT, 0.0, 0.0)
            .on_tap(Msg::Ignore)
            .key(FIRST)
    }

    /// A pane of Settings on the sky (D132): clear glass in the dark look (its text the dark style's light ink),
    /// near-white frost in the light look (its text the light style's dark ink). `raised`: a button.
    fn pane(&self, v: View<Msg>, r: Radius, raised: bool) -> View<Msg> {
        let tint = if self.choices.dark {
            self.night.color(if raised { Role::GlassStrong } else { Role::Glass })
        } else {
            self.style.color_at(if raised { Role::SurfaceRaised } else { Role::Surface }, 0.82)
        };
        v.glass(tint, self.style.radius(r), style::GLASS[0], style::GLASS[1])
    }

    /// Ink for what lies on the sky itself in Settings, in both looks: (text, dim text).
    fn sky_ink(&self) -> (style::Color, style::Color) {
        (self.night.color(Role::OnGlass), self.night.color(Role::OnGlassDim))
    }

    /// Settings: full screen over the sky (D132), a page at a time.
    pub fn settings_screen(&self, s: &Settings) -> View<Msg> {
        let state = self.pin_state.clone().unwrap_or_default();
        let (title, back) = match s.page {
            Page::Main => ("Settings", "Done"),
            Page::ChangePin { .. } => ("Change PIN", "Cancel"),
            Page::DevPin | Page::Developer => ("Developer mode", "Back"),
            Page::About => ("About", "Back"),
            Page::Place { .. } => ("Place", "Back"),
            Page::Health => ("Phone health", "Back"),
            Page::HealthItem(_) => ("Protection", "Back"),
        };
        let st = &self.style;
        let (ink, dim) = (st.color(Role::OnSurface), st.color(Role::OnSurfaceDim));
        let (sky, sky_dim) = self.sky_ink();
        let size = |t: TextRole| st.text(t).size;
        // A row holds its two lines at any text size (64 units at the usual one).
        let two = |t: TextRole| st.text(t).size * st.text(t).line;
        let row_height = (two(TextRole::Subheading) + two(TextRole::Caption) + 24.0).round();
        let head = row(vec![
            text(title, &self.semibold, size(TextRole::Title)).color(sky).width(Size::Grow(1.0)),
            self.pane(
                column(vec![text(back, &self.semibold, size(TextRole::Body)).color(ink)])
                    .cross(Cross::Center)
                    .main(Main::Center)
                    .size(84.0, style::TOUCH_MIN),
                Radius::M,
                true,
            )
            .key(SETTINGS + 1)
            .on_tap(Msg::SettingsBack),
        ])
        .cross(Cross::Center);
        let line = |i: u64, title: String, sub: String, m: Option<Msg>| {
            let v = column(vec![
                text(title, &self.semibold, size(TextRole::Subheading)).color(ink).firm(crate::quick::FIRM),
                text(sub, &self.regular, size(TextRole::Caption)).color(dim),
            ])
            .spacing(st.space(Space::Xxs))
            .main(Main::Center)
            .padding_each(18.0, 0.0, 18.0, 0.0)
            .height(Size::Fixed(row_height));
            let v = self.pane(v, Radius::L, false).key(SETTINGS_ROW + i);
            match m {
                Some(m) => v.on_tap(m),
                None => v,
            }
        };
        let mut items = vec![head];
        match &s.page {
            Page::Main => {
                let wifi = match &self.wifi {
                    None => "No Wi-Fi service".to_string(),
                    Some(w) if w.state == wifiproto::State::Online && !w.network.is_empty() => {
                        format!("Connected to {}", String::from_utf8_lossy(&w.network))
                    }
                    Some(w) if w.state == wifiproto::State::Online => "Connected".into(),
                    Some(w) if w.state == wifiproto::State::Disabled => "Off".into(),
                    Some(w) if w.state == wifiproto::State::Off => "Not working".into(),
                    Some(_) => "Not connected".into(),
                };
                let pin = if state.pin { "The PIN that unlocks this phone" } else { "This phone keeps no PIN" };
                let dev = match (state.developer, state.asking.len()) {
                    (false, _) => "Off".to_string(),
                    (true, 0) => "On until restart".to_string(),
                    (true, n) => format!("On until restart · {n} asking"),
                };
                items.push(line(0, "Wi-Fi".into(), wifi, Some(Msg::SettingsRow(0))));
                let look = if self.choices.dark { "Dark · until restart" } else { "Light · until restart" };
                items.push(line(4, "Appearance".into(), look.into(), Some(Msg::SettingsRow(4))));
                if state.try_left.is_some() {
                    // A try keeps nothing (init never opens the data partition): no PIN to set, no developer mode.
                    let why = "A try keeps nothing on this phone: a PIN and developer mode come with installing Lumen.";
                    items.push(text(why, &self.regular, size(TextRole::Label)).color(sky_dim).key(SETTINGS + 3));
                } else {
                    items.push(line(1, "Change PIN".into(), pin.into(), Some(Msg::SettingsRow(1))));
                    items.push(line(2, "Developer mode".into(), dev, Some(Msg::SettingsRow(2))));
                }
                let place = match &self.city {
                    Some(c) => format!("{}, {}", c.name, c.country),
                    None => "Not set · the clock shows UTC".into(),
                };
                items.push(line(6, "Place".into(), place, Some(Msg::SettingsRow(6))));
                items.push(line(5, "Phone health".into(), "Protection and system".into(), Some(Msg::SettingsRow(5))));
                items.push(line(3, "About".into(), "This phone and its system".into(), Some(Msg::SettingsRow(3))));
                if let Some(n) = &s.note {
                    items.push(text(n.clone(), &self.regular, size(TextRole::Label)).color(sky_dim).key(SETTINGS + 2));
                }
            }
            Page::ChangePin { .. } | Page::DevPin => {
                if matches!(s.page, Page::DevPin) {
                    items.push(
                        text(
                            "A computer you allow can run programs on this phone until it restarts.",
                            &self.regular,
                            size(TextRole::Label),
                        )
                        .color(sky_dim)
                        .width(Size::Grow(1.0))
                        .key(SETTINGS + 3),
                    );
                }
                items.push(spacer().grow(1.0));
                if let Some(pad) = &s.pad {
                    // On the sky: the lock screen's pad (D132).
                    items.push(self.pin_pad(pad, SETTINGS_PAD, true));
                }
            }
            Page::Developer => {
                items.push(
                    text("On until the phone restarts. The phone stays awake.", &self.regular, size(TextRole::Label))
                        .color(sky_dim)
                        .key(SETTINGS + 3),
                );
                let short = |h: &str| h.get(..16).map_or(h.to_string(), |p| format!("{p}…"));
                if state.asking.is_empty() {
                    items.push(
                        text("No computer is asking. Run `lum key` on it.", &self.regular, size(TextRole::Label))
                            .color(sky_dim)
                            .key(SETTINGS + 4),
                    );
                }
                for (i, h) in state.asking.iter().take(4).enumerate() {
                    let allow = column(vec![
                        text("Allow", &self.semibold, size(TextRole::Body)).color(st.color(Role::OnPositive)),
                    ])
                    .cross(Cross::Center)
                    .main(Main::Center)
                    .size(84.0, style::TOUCH_MIN)
                    .fill(st.color(Role::Positive), st.radius(Radius::M), 0.0)
                    .key(SETTINGS_ROW + 20 + i as u64)
                    .on_tap(Msg::Allow(i));
                    let asking = row(vec![
                        column(vec![
                            text("Computer asking", &self.semibold, size(TextRole::BodyLarge)).color(ink),
                            text(short(h), &self.regular, size(TextRole::Caption)).color(dim),
                        ])
                        .spacing(st.space(Space::Xxs))
                        .width(Size::Grow(1.0)),
                        allow,
                    ])
                    .cross(Cross::Center)
                    .padding_each(18.0, 8.0, 10.0, 8.0)
                    .height(Size::Fixed(row_height));
                    items.push(self.pane(asking, Radius::L, false).key(SETTINGS_ROW + 10 + i as u64));
                }
                let n = state.allowed.len();
                let allowed = match n {
                    0 => "No computer allowed".to_string(),
                    1 => "1 computer allowed".to_string(),
                    n => format!("{n} computers allowed"),
                };
                let tap = (n > 0).then_some(Msg::Forget);
                let sub = match (n, s.forget_armed) {
                    (0, _) => "",
                    (_, false) => "Tap to forget them all",
                    (_, true) => "Tap again to forget them all: they can no longer connect",
                };
                items.push(line(30, allowed, sub.into(), tap));
                if let Some(n) = &s.note {
                    items.push(text(n.clone(), &self.regular, size(TextRole::Label)).color(sky_dim).key(SETTINGS + 2));
                }
            }
            Page::About => {
                for (i, (k, v)) in s.about.iter().enumerate() {
                    let l = line(40 + i as u64, v.clone(), k.clone(), None);
                    items.push(match (i, lumens(s.spark)) {
                        (0, Some(lm)) => self.lit(40, v, lm, row_height),
                        (0, None) => l.on_tap(Msg::AboutTap),
                        _ => l,
                    });
                }
            }
            Page::Place { text: typed, .. } => {
                let field_text = if typed.is_empty() {
                    text("City or country".to_string(), &self.regular, size(TextRole::Subheading)).color(dim)
                } else {
                    text(typed.clone(), &self.regular, size(TextRole::Subheading)).color(ink)
                };
                let field = row(vec![field_text.width(Size::Grow(1.0))])
                    .cross(Cross::Center)
                    .padding_each(18.0, 4.0, 18.0, 4.0)
                    .height(Size::Fixed(56.0));
                items.push(self.pane(field, Radius::L, false).key(PLACE));
                let found = place::search(typed, PLACE_MOST);
                let say = |words: String| {
                    text(words, &self.regular, size(TextRole::Label))
                        .color(sky_dim)
                        .width(Size::Grow(1.0))
                        .key(PLACE + 3)
                };
                if typed.trim().is_empty() {
                    let now = match &self.city {
                        Some(c) => format!("Now: {}, {}. ", c.name, c.country),
                        None => String::new(),
                    };
                    items.push(say(format!(
                        "{now}Your city sets the clock and the light of the sky. It stays on this phone: nothing is \
                         looked up or sent."
                    )));
                    items.push(spacer().grow(1.0));
                } else if found.is_empty() {
                    items.push(say("No such city in the list. A bigger one nearby gives the same time.".into()));
                    items.push(spacer().grow(1.0));
                } else {
                    let rows = found
                        .iter()
                        .enumerate()
                        .map(|(i, c)| line(10 + i as u64, c.name.into(), c.country.into(), Some(Msg::PlacePick(i))))
                        .collect();
                    items.push(
                        column(rows)
                            .spacing(st.space(Space::S))
                            .cross(Cross::Stretch)
                            .scroll()
                            .key(PLACE + 2)
                            .grow(1.0),
                    );
                }
            }
            Page::Health => items.push(self.health_page(s.health.as_ref())),
            Page::HealthItem(f) => items.push(self.health_item(*f, s.health.as_ref())),
        }
        let page = column(items).spacing(st.space(Space::M)).cross(Cross::Stretch);
        let Page::Place { text: typed, keyboard } = &s.page else {
            return page.padding_each(18.0, 52.0, 18.0, 24.0).on_tap(Msg::Ignore).key(SETTINGS);
        };
        // The keyboard on its own raised sheet, as everywhere in the system; Enter takes the first city found.
        let ready = !place::search(typed, 1).is_empty();
        let keys = keyboard.view(st, &self.regular, &self.semibold, "Set", ready, Msg::Key);
        let sheet = column(vec![keys])
            .cross(Cross::Stretch)
            .padding_each(0.0, 10.0, 0.0, 10.0)
            .fill(st.color(Role::SurfaceRaised), st.radius(Radius::Xl), st.elevation(style::Elevation::High))
            .key(PLACE + 1);
        column(vec![page.padding_each(18.0, 52.0, 18.0, 12.0).grow(1.0).key(PLACE + 4), sheet])
            .cross(Cross::Stretch)
            .on_tap(Msg::Ignore)
            .key(SETTINGS)
    }

    /// A key of the Place page's keyboard: false when that page is not open (the key is another's).
    pub(crate) fn place_key(&mut self, k: crate::keyboard::Key) -> bool {
        let Some(Settings { page: Page::Place { text, keyboard }, .. }) = &mut self.settings else { return false };
        if keyboard.press(k, text, 30) {
            self.pick_place(0);
        }
        true
    }

    /// Takes the city at `i` among those found for what is typed, and goes back to Settings' first page. The
    /// main loop sees the new city: it keeps it, and the clock and the sky follow.
    fn pick_place(&mut self, i: usize) {
        let Some(Settings { page, .. }) = &mut self.settings else { return };
        let Page::Place { text, .. } = &*page else { return };
        if let Some(c) = place::search(text, PLACE_MOST).get(i) {
            self.city = Some(*c);
            *page = Page::Main;
        }
    }
}

/// Taps in a row on About's own line before it lights up.
pub const SPARK_AT: u8 = 5;

/// A lumen is the unit of light, and this system's name. What About's own line shows after `taps` taps in a row:
/// the light it gives (in lumens), what gives as much, and how bright the row is (0 to 1). None: not lit (too few
/// taps, or one past the sun).
pub fn lumens(taps: u8) -> Option<(u32, &'static str, f32)> {
    const STEPS: [(u32, &str, f32); 7] = [
        (1, "A spark. Keep going.", 0.0),
        (12, "A candle.", 0.2),
        (100, "A torch in a tent.", 0.4),
        (800, "The lamp over a kitchen table.", 0.6),
        (3_000, "A car's headlight.", 0.8),
        (100_000, "Sunlight on a square metre.", 1.0),
        (0, "That is all of it. Go outside.", 1.0),
    ];
    STEPS.get(usize::from(taps.checked_sub(SPARK_AT)?)).copied()
}

impl Home {
    /// About's own line, lit: from the accent's glow to daylight as the lumens rise.
    fn lit(&self, key: u64, name: &str, (lm, what, bright): (u32, &'static str, f32), height: f32) -> View<Msg> {
        let st = &self.style;
        let size = |t: TextRole| st.text(t).size;
        // From the accent to a warm white; the ink is black or white, whichever reads better on the row (4.5:1 or
        // more at every step, held by a test).
        let (from, day) = (st.color(Role::Accent), [1.0, 0.96, 0.84, 1.0]);
        let fill: [f32; 4] = std::array::from_fn(|i| from[i] + (day[i] - from[i]) * bright);
        let ink = if style::contrast(fill, [0.07, 0.06, 0.04, 1.0]) >= style::contrast(fill, [1.0; 4]) {
            [0.07, 0.06, 0.04, 1.0]
        } else {
            [1.0; 4]
        };
        let title = if lm == 0 { name.to_string() } else { format!("{name} · {lm} lm") };
        column(vec![
            text(title, &self.semibold, size(TextRole::Subheading)).color(ink),
            text(what, &self.regular, size(TextRole::Caption)).color(ink),
        ])
        .spacing(st.space(Space::Xxs))
        .main(Main::Center)
        .padding_each(18.0, 0.0, 18.0, 0.0)
        .height(Size::Fixed(height))
        .fill(fill, st.radius(Radius::L), st.elevation(style::Elevation::Mid))
        .key(SETTINGS_ROW + key)
        .on_tap(Msg::AboutTap)
    }
}

/// Keys of the health pages' views.
pub const HEALTH: u64 = 5600;

impl Home {
    /// The colour a level is said in: the style's own roles for good, caution and danger.
    fn level_color(&self, l: health::Level) -> [f32; 4] {
        self.style.color(match l {
            health::Level::Has => Role::Positive,
            health::Level::Weak | health::Level::Unknown => Role::Warning,
            health::Level::Missing => Role::Danger,
        })
    }

    /// A dot in a level's colour, with the row's two lines beside it. As tall as its text: a line that wraps
    /// (large text, D110's access choices) makes the row taller, never cut.
    fn health_row(&self, key: u64, dot: Option<health::Level>, title: &str, sub: &str) -> View<Msg> {
        let st = &self.style;
        let size = |t: TextRole| st.text(t).size;
        let mut parts = vec![];
        if let Some(l) = dot {
            parts.push(column(vec![]).size(12.0, 12.0).fill(self.level_color(l), st.radius(Radius::Full), 0.0));
        }
        parts.push(
            column(vec![
                text(title, &self.semibold, size(TextRole::Subheading))
                    .color(st.color(Role::OnSurface))
                    .firm(crate::quick::FIRM),
                text(sub, &self.regular, size(TextRole::Caption)).color(st.color(Role::OnSurfaceDim)),
            ])
            .spacing(st.space(Space::Xxs))
            .main(Main::Center)
            .width(Size::Grow(1.0)),
        );
        row(parts)
            .spacing(st.space(Space::M))
            .cross(Cross::Center)
            .padding_each(18.0, 12.0, 18.0, 12.0)
            .fill(st.color(Role::Veil), st.radius(Radius::M), 0.0)
            .key(key)
    }

    /// Phone health (D111): one sentence on top, then every protection with what it is on this phone, the
    /// system's numbers, and what is not recorded yet said as that.
    fn health_page(&self, report: Option<&health::Report>) -> View<Msg> {
        let st = &self.style;
        let size = |t: TextRole| st.text(t).size;
        let dim = st.color(Role::OnSurfaceDim);
        let heading = |key: u64, t: String| {
            text(t, &self.semibold, size(TextRole::Label)).color(dim).key(key).padding_each(6.0, 8.0, 6.0, 0.0)
        };
        let Some(r) = report else {
            return text("Asking the system…", &self.regular, size(TextRole::Label))
                .color(self.sky_ink().1)
                .key(HEALTH + 1);
        };
        let (level, verdict) = r.verdict();
        let (has, _) = r.count();
        let mut rows = vec![
            row(vec![
                column(vec![]).size(16.0, 16.0).fill(self.level_color(level), st.radius(Radius::Full), 0.0),
                text(verdict, &self.semibold, size(TextRole::Subheading))
                    .color(st.color(Role::OnSurface))
                    .width(Size::Grow(1.0)),
            ])
            .spacing(st.space(Space::M))
            .cross(Cross::Center)
            .padding_each(18.0, 20.0, 18.0, 20.0)
            .fill(st.color(Role::Veil), st.radius(Radius::M), 0.0)
            .key(HEALTH + 2),
            heading(HEALTH + 3, format!("Protection · {has} of {} on", health::Fact::ALL.len())),
        ];
        for (i, it) in r.all().iter().enumerate() {
            let key = HEALTH + 10 + i as u64;
            rows.push(
                self.health_row(key, Some(it.level), it.fact.title(), it.fact.says(it.level)).on_tap(Msg::HealthRow(i)),
            );
        }
        let n = &r.numbers;
        let free = |free: Option<u64>, all: Option<u64>| match (free, all) {
            (Some(f), Some(a)) => format!("{} free of {}", health::size(f), health::size(a)),
            (None, Some(a)) => health::size(a),
            _ => "Not reported".to_string(),
        };
        rows.push(heading(HEALTH + 4, "System".into()));
        let system = [
            ("Memory", free(n.memory_free_kib, n.memory_kib)),
            ("Storage", free(n.storage_free_kib, n.storage_kib)),
            ("Warmest part", n.warmest_mc.map_or("Not reported".into(), |t| format!("{} °C", (t + 500) / 1000))),
            (
                "Running",
                match (n.processes, n.uptime_s) {
                    (Some(p), Some(u)) => format!("{p} programs · on for {}", health::span(u)),
                    (Some(p), None) => format!("{p} programs"),
                    _ => "Not reported".into(),
                },
            ),
        ];
        for (i, (title, sub)) in system.iter().enumerate() {
            rows.push(self.health_row(HEALTH + 30 + i as u64, None, title, sub));
        }
        rows.push(heading(HEALTH + 5, "Activity".into()));
        rows.push(self.health_row(
            HEALTH + 40,
            Some(health::Level::Unknown),
            "Not recorded yet",
            "Who talked to whom, who used the camera",
        ));
        // One pane that stays while the list scrolls in it: its backdrop is the sky alone, made again only when
        // the sky moves (a pane per row would be made again every scrolled frame).
        let list = column(rows).spacing(st.space(Space::S)).cross(Cross::Stretch).scroll().key(HEALTH).grow(1.0);
        self.pane(column(vec![list]).cross(Cross::Stretch).padding(8.0), Radius::L, false).grow(1.0).key(HEALTH + 6)
    }

    /// One protection in depth: what it is on this phone, what it is for and who it stops, what the owner can
    /// do, and the exact facts behind the level.
    fn health_item(&self, f: health::Fact, report: Option<&health::Report>) -> View<Msg> {
        let st = &self.style;
        let size = |t: TextRole| st.text(t).size;
        let (ink, dim) = (st.color(Role::OnSurface), st.color(Role::OnSurfaceDim));
        let it = report.and_then(|r| r.item(f));
        let level = it.map_or(health::Level::Unknown, |i| i.level);
        let para = |key: u64, head: &str, body: &str| {
            column(vec![
                text(head, &self.semibold, size(TextRole::Label)).color(dim),
                text(body, &self.regular, size(TextRole::Body)).color(ink).width(Size::Grow(1.0)),
            ])
            .spacing(st.space(Space::Xs))
            .cross(Cross::Stretch)
            .padding_each(18.0, 16.0, 18.0, 16.0)
            .fill(st.color(Role::Veil), st.radius(Radius::M), 0.0)
            .key(key)
        };
        let mut parts = vec![
            text(f.title(), &self.semibold, size(TextRole::Heading)).color(ink).key(HEALTH + 50),
            row(vec![
                column(vec![]).size(12.0, 12.0).fill(self.level_color(level), st.radius(Radius::Full), 0.0),
                text(format!("{} · {}", level.word(), f.says(level)), &self.regular, size(TextRole::Body))
                    .color(ink)
                    .width(Size::Grow(1.0)),
            ])
            .spacing(st.space(Space::S))
            .cross(Cross::Center)
            .key(HEALTH + 51),
            para(HEALTH + 52, "What it is for", f.why()),
        ];
        if let Some(fix) = f.fix(level) {
            parts.push(para(HEALTH + 53, "What you can do", fix));
        }
        if let Some(d) = it.map(|i| i.detail.as_str()).filter(|d| !d.is_empty()) {
            parts.push(para(HEALTH + 54, "On this phone", d));
        }
        // As the health page: one pane that stays while its text scrolls in it.
        let page = column(parts).spacing(st.space(Space::M)).cross(Cross::Stretch).scroll().key(HEALTH + 60).grow(1.0);
        self.pane(column(vec![page]).cross(Cross::Stretch).padding(12.0), Radius::L, false).grow(1.0).key(HEALTH + 61)
    }
}

/// A PC run's health report: a phone like the reference phone on a release system.
pub fn fake_health() -> health::Report {
    use health::{Fact, Item, Level};
    let item = |fact, level, detail: &str| Item { fact, level, detail: detail.into() };
    health::Report {
        items: vec![
            item(Fact::Encryption, Level::Has, "AES-256-XTS over the whole data partition (dm-crypt)"),
            item(Fact::Pin, Level::Has, ""),
            item(
                Fact::KeyHardware,
                Level::Has,
                "Wrapped under the PIN through the chip's own key engine, with Argon2id. Trying every PIN, on this \
                 phone only: 4 digits 2 h, 6 digits 11 days, 8 digits 3 years.",
            ),
            item(
                Fact::GuessLimit,
                Level::Weak,
                "The 20th wrong PIN in a row erases the key; the system keeps the count, no chip does. Trying \
                 every PIN, on this phone only: 4 digits 2 h, 6 digits 11 days, 8 digits 3 years.",
            ),
            item(Fact::Sandbox, Level::Has, "own user, namespaces, a system-call filter and limits per app"),
            item(Fact::SignedApps, Level::Has, "signature checked at install, every block checked when read"),
            item(Fact::KernelSwitches, Level::Weak, "7 set, 2 not in this kernel, 0 refused"),
            item(Fact::Kernel, Level::Weak, "Linux 4.9.190"),
            item(Fact::Bridge, Level::Has, ""),
        ],
        numbers: health::Numbers {
            memory_kib: Some(3_958_000),
            memory_free_kib: Some(3_420_000),
            storage_kib: Some(52_000_000),
            storage_free_kib: Some(49_300_000),
            uptime_s: Some(5 * 3600 + 120),
            warmest_mc: Some(31_400),
            processes: Some(41),
        },
    }
}

/// The fake answers of a PC run: the PIN is 1234.
pub fn fake_answer(r: &pinproto::Request, dev: &mut bool) -> pinproto::Reply {
    use pinproto::{Reply, Request};
    let right = |p: &[u8]| p == b"1234";
    match r {
        Request::State | Request::Lock | Request::Welcomed => Reply::Ok(
            pinproto::State {
                pin: true,
                locked: matches!(r, Request::Lock),
                developer: *dev,
                asking: if *dev { vec!["3f".repeat(32)] } else { vec![] },
                allowed: vec![],
                first_start: false,
                try_left: None,
            }
            .lines(),
        ),
        Request::Check(p) | Request::Change(p, _) if right(p) => Reply::Ok(vec![]),
        Request::Developer(p) if right(p) => {
            *dev = true;
            Reply::Ok(vec![])
        }
        Request::Check(_) | Request::Change(..) | Request::Developer(_) => {
            Reply::Wrong { wrong: 1, erase_at: 20, wait: 0 }
        }
        Request::Allow(_) | Request::Forget => Reply::Ok(vec![]),
        Request::Health => Reply::Ok(fake_health().lines()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_health_asks_init_each_time_and_shows_what_it_says() {
        use health::{Fact, Level};
        let mut h = crate::home::tests::home();
        h.settings = Some(Settings::default());
        let page = |h: &Home| h.settings.as_ref().map(|s| s.page.clone_kind());
        ui::App::update(&mut h, Msg::SettingsRow(5));
        assert!(matches!(h.pin_ask.take(), Some((PinFor::Health, pinproto::Request::Health))));
        assert_eq!(page(&h), Some("health"));
        assert!(h.settings.as_ref().unwrap().health.is_none(), "nothing is shown as known before init answers");
        h.pin_answer(PinFor::Health, pinproto::Reply::Ok(fake_health().lines()));
        let r = h.settings.as_ref().unwrap().health.clone().unwrap();
        assert_eq!((r.level(Fact::Encryption), r.level(Fact::VerifiedStart)), (Level::Has, Level::Unknown));
        // A protection's row opens it in depth; Back returns to the list, then to Settings.
        ui::App::update(&mut h, Msg::HealthRow(4));
        assert!(matches!(h.settings.as_ref().unwrap().page, Page::HealthItem(Fact::VerifiedStart)));
        ui::App::update(&mut h, Msg::HealthRow(99));
        assert!(matches!(h.settings.as_ref().unwrap().page, Page::HealthItem(Fact::VerifiedStart)));
        ui::App::update(&mut h, Msg::SettingsBack);
        assert_eq!(page(&h), Some("health"));
        ui::App::update(&mut h, Msg::SettingsBack);
        assert_eq!(page(&h), Some("main"));
        // An init that refuses or does not know the question: an empty report, which claims nothing.
        ui::App::update(&mut h, Msg::SettingsRow(5));
        h.pin_answer(PinFor::Health, pinproto::Reply::Error("not a request".into()));
        let r = h.settings.as_ref().unwrap().health.clone().unwrap();
        assert_eq!((r.count(), r.verdict().0), ((0, Fact::ALL.len()), Level::Unknown));
    }

    #[test]
    fn about_lights_up_after_taps_in_a_row_and_goes_dark_past_the_sun() {
        assert!((0..SPARK_AT).all(|t| lumens(t).is_none()));
        assert_eq!(lumens(SPARK_AT).map(|l| l.0), Some(1));
        let mut h = crate::home::tests::home();
        h.settings = Some(Settings::default());
        ui::App::update(&mut h, Msg::SettingsRow(3));
        let spark = |h: &Home| h.settings.as_ref().unwrap().spark;
        let mut seen = vec![];
        for _ in 0..12 {
            ui::App::update(&mut h, Msg::AboutTap);
            seen.push(lumens(spark(&h)).map(|l| l.0));
        }
        // Four taps nothing, then brighter each tap up to the sun, the last word, and dark again.
        let lit = [1, 12, 100, 800, 3_000, 100_000, 0].map(Some);
        assert_eq!(seen[..4], [None; 4]);
        assert_eq!(seen[4..11], lit);
        assert_eq!((seen[11], spark(&h)), (None, 0));
        // Every step can be read: ink against the row at 7:1 or better, in both styles.
        for dark in [true, false] {
            h.set_look(&style::Choices { dark, ..Default::default() });
            for t in SPARK_AT..SPARK_AT + 7 {
                let (_, _, bright) = lumens(t).unwrap();
                let (from, day) = (h.style.color(Role::Accent), [1.0, 0.96, 0.84, 1.0]);
                let fill: [f32; 4] = std::array::from_fn(|i| from[i] + (day[i] - from[i]) * bright);
                let best = style::contrast(fill, [0.07, 0.06, 0.04, 1.0]).max(style::contrast(fill, [1.0; 4]));
                assert!(best >= 4.5, "step {t} (dark {dark}): {best}");
            }
        }
        // Opening About again starts dark.
        ui::App::update(&mut h, Msg::AboutTap);
        ui::App::update(&mut h, Msg::SettingsBack);
        ui::App::update(&mut h, Msg::SettingsRow(3));
        assert_eq!(spark(&h), 0);
    }

    #[test]
    fn forgetting_takes_two_taps() {
        let mut h = crate::home::tests::home();
        h.settings = Some(Settings { page: Page::Developer, ..Default::default() });
        ui::App::update(&mut h, Msg::Forget);
        assert!(h.pin_ask.is_none() && h.settings.as_ref().unwrap().forget_armed);
        ui::App::update(&mut h, Msg::Forget);
        assert!(matches!(h.pin_ask, Some((PinFor::Forget, pinproto::Request::Forget))));
    }

    #[test]
    fn the_pad_takes_digits_and_wipes() {
        let mut p = PinPad::new("x");
        assert_eq!(p.press(PinKey::Ok), None, "nothing typed: nothing sent");
        for d in [1, 2, 3, 4] {
            p.press(PinKey::Digit(d));
        }
        p.press(PinKey::Delete);
        p.press(PinKey::Digit(9));
        assert_eq!(p.press(PinKey::Ok), Some(b"1239".to_vec()));
        assert!(p.digits.is_empty());
        for _ in 0..pinproto::MAX_PIN + 5 {
            p.press(PinKey::Digit(7));
        }
        assert_eq!(p.digits.len(), pinproto::MAX_PIN);
        p.busy = true;
        assert_eq!(p.press(PinKey::Ok), None, "busy: keys wait");
    }

    #[test]
    fn wrong_lines() {
        let w = |wrong, wait| wrong_line(&pinproto::Reply::Wrong { wrong, erase_at: 20, wait });
        assert_eq!(w(1, 0), "Wrong PIN");
        assert_eq!(w(5, 30), "Wrong PIN · 15 tries left before all data is erased · wait 30 s");
        assert_eq!(wrong_line(&pinproto::Reply::Wait(90)), "Too many wrong PINs: wait 2 min");
    }
}
