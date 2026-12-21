//! Quick settings (D131): a glass panel pulled down from the status bar, over the home or an app. It follows the
//! finger and can be pushed back at any point (D122); it holds what Lumen controls today: Wi-Fi, the brightness,
//! the dark or light look, lock now, the time and battery, and a way into Settings. Never over the lock screen.

use crate::home::{Home, Msg, WifiAsk};
use style::{Radius, Role, TextRole};
use ui::{Cross, Main, Phase, Size, Spring, View, column, row, spacer, text};

pub const QUICK: u64 = 4400;
pub const QUICK_PANEL: u64 = 4401;
pub const QUICK_SHADE: u64 = 4402;
pub const QUICK_TILE: u64 = 4410;
pub const QUICK_BRIGHT: u64 = 4420;
pub const QUICK_BRIGHT_FILL: u64 = 4421;

/// How much heavier a title gets under the finger (living type, D127), in weight units.
pub const FIRM: f32 = 80.0;

/// How far a pull must reach (units) to open the panel or a push to close it, unless flung.
pub const PULL: f32 = 80.0;
/// A fling this fast (units per second) opens or closes it whatever the distance.
const FLING: f32 = 600.0;
/// About the panel's height (units): where it starts above the screen while pulled.
const HEIGHT: f32 = 360.0;
/// How far above its closed place the panel waits when not pulled (units): clear of the screen whatever its
/// real height is against [`HEIGHT`].
const PARK: f32 = 40.0;
/// The panel's blur (units): frosted, unlike the home's clear panes; controls over an app's content must read
/// alone, without the text behind them showing through as smudges.
const FROST: f32 = 32.0;
/// The dimmest the slider sets (a screen never goes black from here).
pub const BRIGHT_MIN: f32 = 0.02;

/// The panel while it shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Quick {
    /// Open (let go past [`PULL`]); otherwise still being pulled down.
    pub open: bool,
    /// How far the finger has moved it now (units): down from closed while pulled, up from open while pushed.
    pub pull: f32,
    /// The brightness when a drag on the slider began.
    pub bright_from: Option<f32>,
    /// A finger holds the panel now: it follows exactly, no spring (a spring trails the finger).
    pub held: bool,
}

/// The four tiles, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Wifi,
    Look,
    Lock,
    Settings,
    /// The Wi-Fi tile's arrow: the network list.
    Networks,
}

impl Tile {
    pub const ALL: [Tile; 4] = [Tile::Wifi, Tile::Look, Tile::Lock, Tile::Settings];
}

impl Home {
    /// A quick-settings message; false when it is not one.
    pub(crate) fn quick_update(&mut self, m: &Msg) -> bool {
        match m {
            Msg::QuickPull(d) => {
                // Not over the lock screen or the first start: what is under them is not the owner's yet (D84).
                if self.lock.is_some() || self.first.is_some() {
                    self.quick = None;
                    return true;
                }
                let q = self.quick.get_or_insert_with(Quick::default);
                if d.phase == Phase::End {
                    let open = q.pull > PULL || d.vy > FLING;
                    self.quick = open.then_some(Quick { open: true, pull: 0.0, bright_from: None, held: false });
                    if open {
                        self.taps += 1;
                        self.feel = Some(style::Motion::Spatial);
                    }
                } else if !q.open {
                    q.held = true;
                    q.pull = d.dy.max(0.0);
                }
            }
            Msg::QuickPush(d) => {
                let Some(q) = &mut self.quick else { return true };
                if d.phase == Phase::End {
                    if q.pull < -PULL || d.vy < -FLING {
                        self.feel = Some(style::Motion::Spatial);
                        self.quick = None;
                    } else {
                        q.pull = 0.0;
                        q.held = false;
                    }
                } else {
                    q.held = true;
                    q.pull = d.dy.min(0.0);
                }
            }
            Msg::QuickClose => self.quick = None,
            Msg::QuickTile(t) => {
                self.taps += 1;
                match t {
                    // On or off (D131); with no Wi-Fi service at all, the list says why.
                    Tile::Wifi => match self.wifi.as_ref().map(|w| w.state) {
                        Some(wifiproto::State::Disabled) => self.wifi_ask = Some(WifiAsk::Power(true)),
                        Some(_) => self.wifi_ask = Some(WifiAsk::Power(false)),
                        None => {
                            self.quick = None;
                            self.update_msg(Msg::WifiOpen);
                        }
                    },
                    Tile::Networks => {
                        self.quick = None;
                        self.update_msg(Msg::WifiOpen);
                    }
                    Tile::Look => {
                        let choices = style::Choices { dark: !self.choices.dark, ..self.choices };
                        self.set_look(&choices);
                    }
                    Tile::Lock => {
                        self.quick = None;
                        self.lock_now();
                    }
                    Tile::Settings => {
                        self.quick = None;
                        self.update_msg(Msg::SettingsOpen);
                    }
                }
            }
            Msg::Brightness(d) => {
                let (track, now) = (self.quick_track(), self.brightness);
                let Some(q) = &mut self.quick else { return true };
                let from = *q.bright_from.get_or_insert(now);
                let b = (from + d.dx / track).clamp(BRIGHT_MIN, 1.0);
                if (b - self.brightness).abs() > 0.002 {
                    self.brightness = b;
                    self.brightness_ask = Some(b);
                }
                if d.phase == Phase::End {
                    q.bright_from = None;
                }
            }
            _ => return false,
        }
        true
    }

    /// The Wi-Fi service took the switch (D131): shown now, before its status file catches up.
    pub fn wifi_switched(&mut self, on: bool) {
        if let Some(w) = &mut self.wifi {
            if on && w.state == wifiproto::State::Disabled {
                w.state = wifiproto::State::Searching;
            } else if !on {
                *w = wifiproto::Status { state: wifiproto::State::Disabled, ..wifiproto::Status::default() };
            }
        }
    }

    /// The slider's track length (units): the panel's width inside its margins.
    fn quick_track(&self) -> f32 {
        (self.width - 2.0 * 10.0 - 2.0 * 18.0).max(100.0)
    }

    /// The panel and the shade under it. `parked`: not pulled, it waits a little above the screen, takes no
    /// touch and lets every touch through to what is under it.
    pub(crate) fn quick_panel(&self, q: &Quick, parked: bool) -> View<Msg> {
        let n = &self.night;
        let (ink, dim) = (n.color(Role::OnGlass), n.color(Role::OnGlassDim));
        let size = |t: TextRole| n.text(t).size;
        let glass = |v: View<Msg>, r: Radius, strong: bool| {
            let tint = if strong { n.color(Role::GlassStrong) } else { n.color(Role::Glass) };
            v.glass(tint, n.radius(r), FROST, style::GLASS[1])
        };
        let battery = self.battery.as_ref().and_then(|b| b.percent).map_or(String::new(), |p| format!("{p}%"));
        let head = row(vec![
            column(vec![
                text(self.clock.clone(), &self.semibold, size(TextRole::Display)).color(ink),
                text(self.date.clone(), &self.semibold, size(TextRole::Label)).color(dim),
            ])
            .spacing(2.0),
            spacer().grow(1.0),
            text(battery, &self.semibold, size(TextRole::Body)).color(ink),
        ])
        .cross(Cross::End);
        let wifi = match &self.wifi {
            None => "No Wi-Fi".to_string(),
            Some(w) if w.state == wifiproto::State::Online => "Connected".to_string(),
            Some(w) if w.state == wifiproto::State::Disabled => "Off".to_string(),
            Some(w) if w.state == wifiproto::State::Off => "Not working".to_string(),
            Some(w) if w.state == wifiproto::State::Joining => "Joining".to_string(),
            Some(_) => "Not connected".to_string(),
        };
        let look = if self.choices.dark { "Dark" } else { "Light" };
        let tile = |t: Tile| {
            let (title, sub) = match t {
                Tile::Wifi | Tile::Networks => ("Wi-Fi", wifi.clone()),
                Tile::Look => ("Look", look.to_string()),
                Tile::Lock => ("Lock", "Now".to_string()),
                Tile::Settings => ("Settings", "All of them".to_string()),
            };
            let i = Tile::ALL.iter().position(|x| *x == t).unwrap_or(0) as u64;
            let on = matches!(t, Tile::Wifi) && self.wifi.as_ref().is_some_and(|w| w.state == wifiproto::State::Online);
            let body = column(vec![
                // Living type (D127): a tile that is on reads heavier; the title firms up under the finger.
                text(title, &self.semibold, size(TextRole::Subheading))
                    .color(ink)
                    .weight(if on { 700.0 } else { 600.0 })
                    .firm(FIRM),
                text(sub, &self.regular, size(TextRole::Caption)).color(dim),
            ])
            .spacing(2.0)
            .main(Main::Center)
            .padding_each(16.0, 0.0, 12.0, 0.0)
            .height(Size::Fixed(72.0))
            .width(Size::Grow(1.0));
            let body = if on {
                body.fill(n.color_at(Role::Accent, 0.55), n.radius(Radius::L), 0.0)
            } else {
                glass(body, Radius::L, false)
            };
            let body = body.key(QUICK_TILE + i).on_tap(Msg::QuickTile(t));
            if t != Tile::Wifi {
                return body;
            }
            // The Wi-Fi tile's arrow, its own 48-unit target: the list of networks.
            let arrow = column(vec![text("›", &self.semibold, size(TextRole::Heading)).color(ink)])
                .main(Main::Center)
                .cross(Cross::Center)
                .size(48.0, 72.0)
                .key(QUICK_TILE + 9)
                .on_tap(Msg::QuickTile(Tile::Networks));
            ui::stack(vec![body, row(vec![spacer().grow(1.0), arrow])]).width(Size::Grow(1.0))
        };
        let tiles = column(vec![
            row(vec![tile(Tile::Wifi), tile(Tile::Look)]).spacing(10.0),
            row(vec![tile(Tile::Lock), tile(Tile::Settings)]).spacing(10.0),
        ])
        .spacing(10.0);
        // The slider: a track with its lit part, dragged sideways from wherever the finger lands on it.
        let track = self.quick_track();
        let lit = (track * self.brightness.clamp(BRIGHT_MIN, 1.0)).max(44.0);
        // The lit part is a soft glow with a solid knob at its end: the knob is what the eye and the finger find.
        let knob = row(vec![]).size(36.0, 36.0).fill(n.color(Role::OnGlass), n.radius(Radius::Full), 0.0);
        let fill = row(vec![spacer().grow(1.0), knob]).cross(Cross::Center).padding(4.0).size(lit, 44.0).fill(
            n.color_at(Role::OnGlass, 0.32),
            n.radius(Radius::Full),
            0.0,
        );
        let slider = glass(row(vec![fill.key(QUICK_BRIGHT_FILL), spacer().grow(1.0)]), Radius::Full, false)
            .height(Size::Fixed(44.0))
            .key(QUICK_BRIGHT)
            .on_drag(Msg::Brightness);
        let grip = row(vec![]).size(40.0, 5.0).fill(n.color_at(Role::OnGlass, 0.5), n.radius(Radius::Full), 0.0);
        let panel = glass(
            column(vec![
                head,
                tiles,
                text("Brightness", &self.semibold, size(TextRole::Label)).color(dim),
                slider,
                column(vec![grip]).cross(Cross::Center),
            ])
            .spacing(12.0)
            .cross(Cross::Stretch)
            .padding_each(18.0, 18.0, 18.0, 10.0),
            Radius::Xl,
            true,
        )
        .key(QUICK_PANEL)
        .disabled(parked);
        // Pulled: from above the screen down with the finger; open: at its place, pushed up with the finger.
        let (y, shown) = if parked {
            (-HEIGHT - PARK, 0.0)
        } else if q.open {
            (q.pull.min(0.0), 1.0 + q.pull.min(0.0) / HEIGHT)
        } else {
            ((q.pull - HEIGHT).min(0.0), (q.pull / HEIGHT).min(1.0))
        };
        // The shade under the panel: one colour whose opacity follows the pull, so the background darkens with
        // the finger. (Its colour changed with the pull before: every step was a new paint, made ready behind
        // the old one and shown only once the finger stopped: the dark came all at once.)
        let shade =
            spacer().grow(1.0).fill(n.color(Role::Scrim), 0.0, 0.0).opacity(shown.clamp(0.0, 1.0)).key(QUICK_SHADE);
        let over = column(vec![panel.offset(0.0, y), spacer().grow(1.0)])
            .cross(Cross::Stretch)
            .padding_each(10.0, 8.0, 10.0, 0.0)
            .grow(1.0)
            .key(QUICK);
        // Parked, nothing here takes a touch: a tap falls through to the home.
        let over = if parked { over } else { over.on_tap(Msg::QuickClose).on_drag(Msg::QuickPush) };
        let all = ui::stack(vec![shade, over]).grow(1.0);
        // Under the finger the panel and its shade follow it exactly; let go, they settle on the usual spring.
        if q.held { all.spring(Spring::NONE) } else { all }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::home::tests::home;
    use ui::Drag;

    fn drag(phase: Phase, dx: f32, dy: f32, vy: f32) -> Drag {
        Drag { phase, dx, dy, vx: 0.0, vy }
    }

    #[test]
    fn a_pull_past_the_mark_opens_it_and_a_push_closes_it() {
        let mut h = home();
        h.update_msg(Msg::QuickPull(drag(Phase::Start, 0.0, 0.0, 0.0)));
        h.update_msg(Msg::QuickPull(drag(Phase::Move, 0.0, 40.0, 0.0)));
        assert_eq!(h.quick.as_ref().map(|q| (q.open, q.pull)), Some((false, 40.0)));
        // Let go short of the mark, slowly: back up, gone.
        h.update_msg(Msg::QuickPull(drag(Phase::End, 0.0, 40.0, 0.0)));
        assert!(h.quick.is_none());
        // Past it: open.
        h.update_msg(Msg::QuickPull(drag(Phase::Move, 0.0, PULL + 10.0, 0.0)));
        h.update_msg(Msg::QuickPull(drag(Phase::End, 0.0, PULL + 10.0, 0.0)));
        assert_eq!(h.quick.as_ref().map(|q| (q.open, q.pull)), Some((true, 0.0)));
        // Pushed up a little and let go: stays; flung up: closed.
        h.update_msg(Msg::QuickPush(drag(Phase::Move, 0.0, -30.0, 0.0)));
        h.update_msg(Msg::QuickPush(drag(Phase::End, 0.0, -30.0, 0.0)));
        assert!(h.quick.as_ref().is_some_and(|q| q.open && q.pull == 0.0));
        // The panel landing open was felt (D124); staying where it was is not; landing shut is.
        assert_eq!(ui::App::feel(&mut h), Some(style::Motion::Spatial));
        assert_eq!(ui::App::feel(&mut h), None);
        h.update_msg(Msg::QuickPush(drag(Phase::End, 0.0, -10.0, -2000.0)));
        assert!(h.quick.is_none());
        assert_eq!(ui::App::feel(&mut h), Some(style::Motion::Spatial));
        // A short fast flick down opens it too.
        h.update_msg(Msg::QuickPull(drag(Phase::End, 0.0, 20.0, 2000.0)));
        assert!(h.quick.as_ref().is_some_and(|q| q.open));
    }

    /// D133: not pulled, the panel is in the tree above the screen (so its layers are painted before the finger
    /// comes), and takes no touch: a tap anywhere on the screen never reaches it or closes anything.
    #[test]
    fn not_pulled_the_panel_waits_above_the_screen_and_takes_no_touch() {
        let (w, hh) = (360.0, 780.0);
        let mut h = home();
        h.width = w;
        let mut ui = ui::Ui::new(h, [w, hh], 1.0, render::Mode::Beautiful);
        // Until the springs rest (the first frame places everything at once).
        for f in 0..120 {
            ui.frame(f * 16_666_667);
        }
        let r = ui.rect(QUICK_PANEL).expect("the panel is in the tree");
        assert!(r.y + r.h <= 0.0, "it lies above the screen: {r:?}");
        assert!(r.y + r.h > -hh, "within a screen of it, where the renderer paints ahead: {r:?}");
        let finger = |x: f32, y: f32| vec![input::Point { id: 1, x, y, pressure: 1.0 }];
        let mut t = 3_000_000_000u64;
        for y in [100.0, 400.0, 700.0] {
            ui.touch(t, &finger(180.0, y));
            ui.frame(t);
            ui.touch(t + 50_000_000, &[]);
            ui.frame(t + 50_000_000);
            t += 500_000_000;
        }
        assert!(ui.app.quick.is_none());
        // Under the lock screen it is not in the tree at all (D84).
        ui.with(|h| h.lock_now());
        ui.frame(t);
        assert!(ui.rect(QUICK_PANEL).is_none());
    }

    #[test]
    fn never_over_the_lock_screen() {
        let mut h = home();
        h.lock_now();
        h.update_msg(Msg::QuickPull(drag(Phase::Move, 0.0, 200.0, 0.0)));
        h.update_msg(Msg::QuickPull(drag(Phase::End, 0.0, 200.0, 0.0)));
        assert!(h.quick.is_none());
    }

    #[test]
    fn the_slider_sets_the_brightness_by_how_far_it_is_dragged() {
        let mut h = home();
        h.quick = Some(Quick { open: true, ..Quick::default() });
        h.brightness = 0.5;
        let track = h.quick_track();
        h.update_msg(Msg::Brightness(drag(Phase::Start, 0.0, 0.0, 0.0)));
        h.update_msg(Msg::Brightness(drag(Phase::Move, track * 0.25, 3.0, 0.0)));
        assert!((h.brightness - 0.75).abs() < 1e-3);
        assert_eq!(h.brightness_ask, Some(h.brightness));
        // Far past either end: held at the ends, never black.
        h.update_msg(Msg::Brightness(drag(Phase::Move, -track * 4.0, 0.0, 0.0)));
        assert_eq!(h.brightness, BRIGHT_MIN);
        h.update_msg(Msg::Brightness(drag(Phase::End, track * 4.0, 0.0, 0.0)));
        assert_eq!(h.brightness, 1.0);
        assert!(h.quick.as_ref().is_some_and(|q| q.bright_from.is_none()));
    }

    #[test]
    fn the_wifi_tile_switches_and_its_arrow_lists() {
        let mut h = home();
        h.quick = Some(Quick { open: true, ..Quick::default() });
        h.wifi = Some(wifiproto::Status { state: wifiproto::State::Online, ..Default::default() });
        h.update_msg(Msg::QuickTile(Tile::Wifi));
        assert_eq!(h.wifi_ask.take(), Some(WifiAsk::Power(false)));
        h.wifi_switched(false);
        assert_eq!(h.wifi.as_ref().map(|w| w.state), Some(wifiproto::State::Disabled));
        h.update_msg(Msg::QuickTile(Tile::Wifi));
        assert_eq!(h.wifi_ask.take(), Some(WifiAsk::Power(true)));
        h.wifi_switched(true);
        assert_eq!(h.wifi.as_ref().map(|w| w.state), Some(wifiproto::State::Searching));
        assert!(h.quick.is_some(), "the switch keeps the panel open");
        h.update_msg(Msg::QuickTile(Tile::Networks));
        assert!(h.quick.is_none() && h.wifi_sheet.is_some());
    }

    #[test]
    fn its_tiles_open_settings_lock_and_turn_the_look() {
        let mut h = home();
        h.quick = Some(Quick { open: true, ..Quick::default() });
        let dark = h.choices.dark;
        h.update_msg(Msg::QuickTile(Tile::Look));
        assert_eq!(h.choices.dark, !dark);
        assert!(h.quick.is_some(), "the look turns under it");
        h.update_msg(Msg::QuickTile(Tile::Settings));
        assert!(h.quick.is_none() && h.settings.is_some());
        h.quick = Some(Quick { open: true, ..Quick::default() });
        h.update_msg(Msg::QuickTile(Tile::Lock));
        assert!(h.quick.is_none() && h.lock.is_some());
    }
}
