//! The boot PIN screen (D59, D60): lumen-init draws it itself on the CPU (framebuffer + touch), before /data and
//! before any vendor service, so no other process ever sees the PIN. It asks for the PIN, or, on a disk whose key
//! is not under a PIN yet, has the owner choose one (typed twice, with how long it holds against guessing).
//! Changing the PIN and developer mode are in Settings (D87), not here.
//! Touch and keyboard digits both work (`lum pin` types through lumd's virtual keys).

use display::Mode;
use input::Event;
use std::collections::HashMap;
use std::io;
use style::{Role, TextRole};

const INTER: &[u8] = include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf");
/// Longest PIN taken (D57: any length; this only bounds the buffer).
pub const MAX_PIN: usize = 32;

const DIFFER: &str = "The two PINs differ: choose again";
/// The welcome screen's lines (D106): what the next step is for, in plain words.
const WELCOME: [&str; 4] = [
    "First, choose a PIN.",
    "It locks everything on this phone:",
    "without it, your data cannot be read.",
    "The longer the PIN, the safer.",
];

/// A keypad key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Digit(u8),
    Delete,
    Ok,
}

#[derive(Debug, PartialEq)]
enum Stage {
    Enter,
    Choose,
    /// The first entry of a new PIN, waiting for the same digits again.
    Confirm(Vec<u8>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Quiet,
    Warn,
    Good,
}

/// The keypad's state, apart from the screen: what is typed, the stage, the line under the dots.
pub struct Pad {
    stage: Stage,
    digits: Vec<u8>,
    pub message: Option<(String, Tone)>,
    /// The key under the finger.
    pub pressed: Option<Key>,
    /// Seconds an attacker pays per guess, and whether guessing needs this phone (the chip chain, which only this
    /// phone can run) or works on a copy of its storage (no hardware key, D56).
    guess_s: (f64, bool),
}

/// What a key press led to.
#[derive(Debug, PartialEq)]
pub enum Step {
    Typing,
    /// The PIN to try (wipe it after use).
    Submit(Vec<u8>),
}

impl Pad {
    pub fn new(choose: bool, guess_s: (f64, bool)) -> Pad {
        let stage = if choose { Stage::Choose } else { Stage::Enter };
        let mut p = Pad { stage, digits: Vec::with_capacity(MAX_PIN), message: None, pressed: None, guess_s };
        p.update_advice();
        p
    }

    pub fn title(&self) -> &'static str {
        match &self.stage {
            Stage::Enter => "Enter your PIN",
            Stage::Choose => "Choose a PIN",
            Stage::Confirm(_) => "Enter it again",
        }
    }

    pub fn len(&self) -> usize {
        self.digits.len()
    }

    pub fn press(&mut self, k: Key) -> Step {
        match k {
            Key::Digit(d) if self.digits.len() < MAX_PIN => self.digits.push(b'0' + d.min(9)),
            Key::Digit(_) => {}
            Key::Delete => {
                if let Some(last) = self.digits.last_mut() {
                    *last = 0;
                }
                self.digits.pop();
            }
            Key::Ok if self.digits.is_empty() => {}
            Key::Ok => {
                let typed = std::mem::replace(&mut self.digits, Vec::with_capacity(MAX_PIN));
                match std::mem::replace(&mut self.stage, Stage::Enter) {
                    Stage::Enter => return Step::Submit(typed),
                    Stage::Choose => self.stage = Stage::Confirm(typed),
                    Stage::Confirm(mut first) => {
                        let same = first == typed;
                        lsys::wipe(&mut first);
                        if same {
                            self.stage = Stage::Confirm(Vec::new());
                            return Step::Submit(typed);
                        }
                        let mut typed = typed;
                        lsys::wipe(&mut typed);
                        self.stage = Stage::Choose;
                        self.message = Some((DIFFER.into(), Tone::Warn));
                        return Step::Typing;
                    }
                }
            }
        }
        self.update_advice();
        Step::Typing
    }

    /// The PIN just tried was wrong, the `wrong`th since the last right one; at `wipe_at` the data is erased.
    pub fn wrong(&mut self, wrong: u16, wipe_at: u16) {
        self.forget();
        self.stage = Stage::Enter;
        self.message = Some((after_wrong(wrong, wipe_at), Tone::Warn));
    }

    /// Tries wait (D61): typing is refused and the time left shown.
    pub fn locked(&mut self, secs: u64) {
        lsys::wipe(&mut self.digits);
        self.digits.clear();
        self.forget();
        self.stage = Stage::Enter;
        self.message = Some((format!("Too many wrong PINs: try again in {}", countdown(secs)), Tone::Warn));
    }

    /// A message shown first (why this screen is here).
    pub fn note(&mut self, msg: &str) {
        self.message = Some((msg.into(), Tone::Warn));
    }

    /// Wipes what is typed, and a first entry of a new PIN.
    fn forget(&mut self) {
        lsys::wipe(&mut self.digits);
        self.digits.clear();
        if let Stage::Confirm(first) = &mut self.stage {
            lsys::wipe(first);
        }
    }

    pub fn checking(&mut self) {
        self.message = Some(("Checking…".into(), Tone::Quiet));
    }

    /// While a new PIN is chosen: how long it holds (D58 (3)). Length is the defence where the boot ROM is open.
    fn update_advice(&mut self) {
        match self.stage {
            Stage::Choose if self.digits.is_empty() => {
                if !matches!(&self.message, Some((m, _)) if m == DIFFER) {
                    self.message = Some(("Longer is stronger: 8 digits or more".into(), Tone::Quiet));
                }
            }
            Stage::Choose => {
                let n = self.digits.len();
                let tone = if n >= 8 { Tone::Good } else { Tone::Warn };
                let digits = if n == 1 { "1 digit" } else { &format!("{n} digits") };
                let (each, bound) = self.guess_s;
                let t = duration(10f64.powi(n as i32) * each);
                let how = if bound { "on this phone" } else { "from a copy" };
                self.message = Some((format!("{digits}: up to {t} to guess {how}"), tone));
            }
            Stage::Confirm(_) if self.digits.is_empty() => self.message = None,
            Stage::Enter if !self.digits.is_empty() => self.message = None,
            _ => {}
        }
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        self.forget();
    }
}

/// The line after a wrong PIN: plain at first, then how many tries are left before the data is erased.
pub fn after_wrong(wrong: u16, wipe_at: u16) -> String {
    let left = wipe_at.saturating_sub(wrong);
    if wrong < 3 || left > 15 {
        "Wrong PIN".into()
    } else if left == 1 {
        "Wrong PIN · 1 more wrong PIN erases all data".into()
    } else {
        format!("Wrong PIN · {left} tries left before all data is erased")
    }
}

/// A wait left, to the second while short.
pub fn countdown(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        3600..86400 => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
        _ => format!("{} d {} h", secs / 86400, secs % 86400 / 3600),
    }
}

/// A time span in words, rounded down to the largest unit.
pub fn duration(secs: f64) -> String {
    let units = [(365.25 * 86400.0, "year"), (86400.0, "day"), (3600.0, "hour"), (60.0, "minute"), (1.0, "second")];
    for (size, name) in units {
        if secs >= size {
            let n = (secs / size).floor();
            if n >= 1e6 {
                return format!("millions of {name}s");
            }
            return format!("{n:.0} {name}{}", if n == 1.0 { "" } else { "s" });
        }
    }
    "a moment".into()
}

/// The keypad's geometry for a screen: everything in units of width/360.
pub struct Layout {
    /// Pixels per layout unit.
    pub u: f32,
    pub(crate) w: f32,
    /// Centre of the top keypad row.
    pub(crate) pad_top: f32,
}

const COL: f32 = 96.0;
const ROW: f32 = 80.0;
const RADIUS: f32 = 34.0;
/// Room under the keypad (units): the keypad sits where the boot logo's light expects it (the splash shares it).
const BOTTOM: f32 = 152.0;

impl Layout {
    pub fn new(m: &Mode) -> Layout {
        let u = m.width as f32 / 360.0;
        let pad_top = m.height as f32 - (BOTTOM + 3.0 * ROW) * u;
        Layout { u, w: m.width as f32, pad_top }
    }
    fn keys() -> [Key; 12] {
        let d = Key::Digit;
        [d(1), d(2), d(3), d(4), d(5), d(6), d(7), d(8), d(9), Key::Delete, d(0), Key::Ok]
    }
    fn centre(&self, i: usize) -> (f32, f32) {
        let (c, r) = ((i % 3) as f32 - 1.0, (i / 3) as f32);
        (self.w * 0.5 + c * COL * self.u, self.pad_top + r * ROW * self.u)
    }
    /// The welcome screen's button: centre and size in pixels (232 x 56 units: far above 48 px).
    pub fn start_button(&self) -> (f32, f32, f32, f32) {
        (self.w * 0.5, self.pad_top + 2.6 * ROW * self.u, 232.0 * self.u, 56.0 * self.u)
    }
    pub fn hit_start(&self, x: f32, y: f32) -> bool {
        let (cx, cy, w, h) = self.start_button();
        (x - cx).abs() <= w * 0.5 && (y - cy).abs() <= h * 0.5
    }
    /// The key whose cell (COL x ROW units: far above 48 px) holds the point.
    pub fn hit(&self, x: f32, y: f32) -> Option<Key> {
        (0..12).find_map(|i| {
            let (cx, cy) = self.centre(i);
            let inside = (x - cx).abs() <= COL * self.u * 0.5 && (y - cy).abs() <= ROW * self.u * 0.5;
            Layout::keys().get(i).copied().filter(|_| inside)
        })
    }
}

/// Height (pixels) of Lumen's light above the keypad: the splash and the PIN screen share it.
pub fn light_y(m: &Mode) -> f32 {
    glow::light_at(m).1
}

/// A style colour as this painter takes it: the colour and its opacity.
fn ink(c: style::Color) -> ([f32; 3], f32) {
    ([c[0], c[1], c[2]], c[3])
}

/// Draws the screen into CPU buffers: the night background is made once, glyphs are rasterized once.
pub struct Painter {
    m: Mode,
    lay: Layout,
    bg: Vec<u8>,
    font: text::Font,
    glyphs: HashMap<(u16, u32), text::Bitmap>,
    /// Lumen's own style, dark: this screen comes before /data opens, where the user's choices will be kept.
    style: style::Style,
}

impl Painter {
    pub fn new(m: Mode) -> io::Result<Painter> {
        Painter::with_light(m, light_y(&m))
    }

    /// With the light at height `light_y` (another screen than the keypad).
    pub fn with_light(m: Mode, light_y: f32) -> io::Result<Painter> {
        let lay = Layout::new(&m);
        let mut bg = vec![0u8; m.stride * m.height as usize];
        crate::splash::draw_light(&m, &mut bg, light_y);
        let font = text::Font::new(INTER.to_vec()).map_err(io::Error::other)?;
        Ok(Painter { m, lay, bg, font, glyphs: HashMap::new(), style: style::Style::default() })
    }

    pub fn layout(&self) -> &Layout {
        &self.lay
    }

    /// The first screen of a new phone (D106): what Lumen is in two lines, what comes next, one button.
    pub fn draw_welcome(&mut self, buf: &mut [u8], pressed: bool) {
        self.clear(buf);
        let (u, cx, top) = (self.lay.u, self.lay.w * 0.5, self.lay.pad_top);
        let st = self.style.clone();
        let size = |t: TextRole| st.text(t).size * u;
        let (white, on) = ink(st.color(Role::OnGlass));
        let (soft, dim) = ink(st.color(Role::OnGlassDim));
        self.text(buf, "Welcome to LumenOS", size(TextRole::Title), cx, top - 160.0 * u, white, on);
        let lead = "An open phone that keeps what is yours, yours.";
        self.text(buf, lead, size(TextRole::Label), cx, top - 116.0 * u, soft, dim);
        for (i, line) in WELCOME.iter().enumerate() {
            self.text(buf, line, size(TextRole::Body), cx, top + (i as f32 * 26.0 - 20.0) * u, white, on);
        }
        let (bx, by, bw, bh) = self.lay.start_button();
        self.pill(buf, (bx, by, bw, bh), white, if pressed { 0.34 } else { 0.14 });
        self.text(buf, "Choose a PIN", size(TextRole::Subheading), bx, by, white, 1.0);
    }

    /// A filled bar with round ends: its centre, width and height.
    pub fn pill(&self, buf: &mut [u8], (cx, cy, w, h): (f32, f32, f32, f32), c: [f32; 3], alpha: f32) {
        let r = h * 0.5;
        let (x0, x1) = (cx - w * 0.5 + r, cx + w * 0.5 - r);
        let (iw, ih) = (self.m.width as i32, self.m.height as i32);
        for y in ((cy - r - 1.0) as i32).max(0)..=((cy + r + 1.0) as i32).min(ih - 1) {
            for x in ((cx - w * 0.5 - 1.0) as i32).max(0)..=((cx + w * 0.5 + 1.0) as i32).min(iw - 1) {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                // Distance to the bar's middle line, from x0 to x1.
                let d = ((px - px.clamp(x0, x1)).powi(2) + (py - cy).powi(2)).sqrt();
                let cover = (r - d + 0.5).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.blend(buf, y as usize * self.m.stride + x as usize * 4, c, cover * alpha);
                }
            }
        }
    }

    pub fn draw(&mut self, pad: &Pad, buf: &mut [u8], busy: bool) {
        self.clear(buf);
        let (u, cx, top) = (self.lay.u, self.lay.w * 0.5, self.lay.pad_top);
        let st = self.style.clone();
        let (white, _) = ink(st.color(Role::OnGlass));
        self.text(buf, pad.title(), st.text(TextRole::Heading).size * u, cx, top - 160.0 * u, white, 1.0);
        // One dot per digit, closer together when many.
        let k = pad.len();
        let gap = (22.0 * u).min(300.0 * u / k.max(1) as f32);
        for i in 0..k {
            let x = cx + (i as f32 - (k as f32 - 1.0) * 0.5) * gap;
            self.disc(buf, x, top - 108.0 * u, 6.0 * u, white, 1.0);
        }
        if let Some((msg, tone)) = &pad.message {
            let (c, a) = match tone {
                Tone::Quiet => ink(st.color(Role::OnGlassDim)),
                Tone::Warn => ink(st.color(Role::Warning)),
                Tone::Good => ink(st.color(Role::Positive)),
            };
            self.text(buf, msg, st.text(TextRole::Label).size * u, cx, top - 64.0 * u, c, a);
        }
        let fade = if busy { 0.35 } else { 1.0 };
        for (i, key) in Layout::keys().iter().enumerate() {
            let (x, y) = self.lay.centre(i);
            let fill = if pad.pressed == Some(*key) { 0.30 } else { 0.08 };
            // Digits sit on discs; Delete and OK show one only while pressed.
            if matches!(key, Key::Digit(_)) || pad.pressed == Some(*key) {
                self.disc(buf, x, y, RADIUS * u, white, fill * fade);
            }
            match key {
                Key::Digit(d) => self.text(buf, &d.to_string(), 30.0 * u, x, y, white, fade),
                Key::Delete => self.text(buf, "Delete", 15.0 * u, x, y, white, 0.85 * fade),
                Key::Ok => self.text(buf, "OK", 17.0 * u, x, y, white, fade),
            }
        }
    }

    /// Copies the background in.
    pub fn clear(&self, buf: &mut [u8]) {
        let n = buf.len().min(self.bg.len());
        if let (Some(to), Some(from)) = (buf.get_mut(..n), self.bg.get(..n)) {
            to.copy_from_slice(from);
        }
    }

    /// Blends `c` (sRGB) over the pixel at byte offset `at` with coverage `a`.
    fn blend(&self, buf: &mut [u8], at: usize, c: [f32; 3], a: f32) {
        let Some(px) = buf.get_mut(at..at + 4) else { return };
        let f = self.m.format;
        let Ok(old) = <[u8; 4]>::try_from(&*px) else { return };
        let word = u32::from_le_bytes(old);
        let mix = |shift: u32, v: f32| {
            let old = (word >> shift & 0xff) as f32;
            ((old + (v * 255.0 - old) * a).round().clamp(0.0, 255.0) as u32) << shift
        };
        let out = mix(f.r, c[0]) | mix(f.g, c[1]) | mix(f.b, c[2]) | f.a.map_or(0, |s| 0xff << s);
        px.copy_from_slice(&out.to_le_bytes());
    }

    pub fn disc(&self, buf: &mut [u8], cx: f32, cy: f32, r: f32, c: [f32; 3], alpha: f32) {
        let (w, h) = (self.m.width as i32, self.m.height as i32);
        let (y0, y1) = (((cy - r - 1.0) as i32).max(0), ((cy + r + 1.0) as i32).min(h - 1));
        let (x0, x1) = (((cx - r - 1.0) as i32).max(0), ((cx + r + 1.0) as i32).min(w - 1));
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let cover = (r - d + 0.5).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.blend(buf, y as usize * self.m.stride + x as usize * 4, c, cover * alpha);
                }
            }
        }
    }

    /// One line of text, centred on `cx`, its capitals centred on `cy`.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, buf: &mut [u8], s: &str, size: f32, cx: f32, cy: f32, c: [f32; 3], alpha: f32) {
        let l = text::layout(&self.font, s, size, f32::INFINITY);
        let Some(line) = l.lines.first() else { return };
        // Inter's capitals are 0.727 em tall.
        let baseline = (cy + 0.3635 * size).round();
        let x0 = (cx - line.width * 0.5).round();
        for g in &line.glyphs {
            let key = (g.id, size.to_bits());
            if !self.glyphs.contains_key(&key) {
                let b = text::rasterize(&self.font, g.id, size, 0.0);
                self.glyphs.insert(key, b);
            }
            let Some(b) = self.glyphs.get(&key) else { continue };
            let ox = (x0 + g.x).round() as i32 + b.left;
            let oy = (baseline + g.y - line.baseline).round() as i32 + b.top;
            for row in 0..b.height {
                for col in 0..b.width {
                    let (x, y) = (ox + col as i32, oy + row as i32);
                    let cover = b.data.get(row * b.width + col).copied().unwrap_or(0);
                    if cover == 0 || x < 0 || y < 0 || x >= self.m.width as i32 || y >= self.m.height as i32 {
                        continue;
                    }
                    let at = y as usize * self.m.stride + x as usize * 4;
                    self.blend(buf, at, c, cover as f32 / 255.0 * alpha);
                }
            }
        }
    }
}

/// The wrong-PIN policy the screen enforces (D61), from the disk's guard.
pub struct Limit {
    /// Wrong PINs since the last right one, as the disk counted them.
    pub wrong: u16,
    pub wipe_at: u16,
    /// Seconds to wait before the next try after that many wrong PINs.
    pub wait: fn(u16) -> u64,
}

/// Shows the screen until `attempt` takes a PIN. `attempt` errs with PermissionDenied for a wrong PIN (asked
/// again, after the policy's wait); any other error ends the screen. `choose`: the disk has no PIN yet, the owner
/// picks one. `note`: a line shown first. Returns `attempt`'s line.
pub fn run(
    choose: bool,
    note: Option<&str>,
    mut limit: Limit,
    guess_s: (f64, bool),
    mut attempt: impl FnMut(&[u8]) -> io::Result<String>,
) -> io::Result<String> {
    use std::time::{Duration, Instant};
    let mut d = crate::devnodes::open_display(&|| false)?;
    let m = d.mode();
    let mut input = input::open((m.width, m.height))?;
    let mut paint = Painter::new(m)?;
    let mut pad = Pad::new(choose, guess_s);
    if let Some(n) = note {
        pad.note(n);
    }
    // A new phone starts with a welcome (D106); after an erase the note says what happened instead.
    let mut welcome = choose && note.is_none();
    let mut pressed = false;
    while welcome {
        paint.draw_welcome(d.back(), pressed);
        d.present()?;
        for e in input.wait(-1)? {
            match e {
                Event::Touch { points, .. } => match points.first() {
                    Some(p) => pressed = paint.layout().hit_start(p.x, p.y),
                    // Lifted on the button: on to the PIN.
                    None => welcome = !std::mem::take(&mut pressed),
                },
                Event::Key { code: 28 | 96, down: true, .. } => welcome = false,
                // A keyboard's digit goes on too, and counts as the PIN's first digit.
                Event::Key { code, down: true, .. } => {
                    if let Some(digit) = input::codes::digit(code) {
                        welcome = false;
                        pad.press(Key::Digit(digit));
                    }
                }
                _ => {}
            }
        }
    }
    // A wait owed from before this boot starts again in full: a reboot never shortens it.
    let owed = (limit.wait)(limit.wrong);
    let mut until = (owed > 0).then(|| Instant::now() + Duration::from_secs(owed));
    let mut tries = 0u32;
    loop {
        let left = until.and_then(|t| t.checked_duration_since(Instant::now())).filter(|l| !l.is_zero());
        match left {
            Some(l) => pad.locked(l.as_secs() + u64::from(l.subsec_nanos() > 0)),
            None if until.take().is_some() => pad.message = Some((after_wrong(limit.wrong, limit.wipe_at), Tone::Warn)),
            None => {}
        }
        paint.draw(&pad, d.back(), left.is_some());
        d.present()?;
        // While waiting, wake at the next whole second to count down.
        let timeout = left.map_or(-1, |l| (l.subsec_millis() as i32).clamp(1, 1000));
        for e in input.wait(timeout)? {
            if left.is_some() {
                continue;
            }
            let key = match e {
                Event::Touch { points, .. } => match points.first() {
                    Some(p) => {
                        pad.pressed = paint.layout().hit(p.x, p.y);
                        None
                    }
                    None => pad.pressed.take(),
                },
                Event::Key { code, down: true, .. } => match code {
                    14 => Some(Key::Delete),
                    28 | 96 => Some(Key::Ok),
                    c => input::codes::digit(c).map(Key::Digit),
                },
                _ => None,
            };
            let Some(Step::Submit(mut pin)) = key.map(|k| pad.press(k)) else { continue };
            pad.checking();
            paint.draw(&pad, d.back(), true);
            d.present()?;
            tries += 1;
            // The check is work on the processor (the PIN stretch) with the owner waiting: at the top frequency.
            let top = power::TopHold::new();
            let r = attempt(&pin);
            drop(top);
            lsys::wipe(&mut pin);
            match r {
                Ok(line) => {
                    crate::splash::draw(&m, d.back());
                    let _ = d.present();
                    return Ok(format!("{line}; PIN taken at try {tries}"));
                }
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    limit.wrong = limit.wrong.saturating_add(1);
                    crate::log(&format!("pin: wrong PIN ({} since the last right one)", limit.wrong));
                    pad.wrong(limit.wrong, limit.wipe_at);
                    let w = (limit.wait)(limit.wrong);
                    until = (w > 0).then(|| Instant::now() + Duration::from_secs(w));
                }
                Err(e) => return Err(e),
            }
            // What was typed while the key was checked is not kept: the screen showed it was busy.
            let _ = input.wait(0);
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use display::Display;

    fn typed(p: &mut Pad, s: &str) -> Step {
        for c in s.bytes() {
            p.press(Key::Digit(c - b'0'));
        }
        p.press(Key::Ok)
    }

    #[test]
    fn the_light_sits_280_units_over_the_keypad_as_the_logo_has_it() {
        for (w, h) in [(720, 1560), (360, 640), (1080, 2400)] {
            let m = display::Memory::new(w, h).mode();
            let lay = Layout::new(&m);
            assert!((light_y(&m) - (lay.pad_top - 280.0 * lay.u).max(40.0 * lay.u)).abs() < 1e-3, "{w}x{h}");
        }
    }

    #[test]
    fn entering_submits_the_digits() {
        let mut p = Pad::new(false, (1.0, true));
        assert_eq!(p.press(Key::Ok), Step::Typing, "nothing typed: nothing tried");
        p.press(Key::Digit(9));
        p.press(Key::Delete);
        assert_eq!(typed(&mut p, "2580"), Step::Submit(b"2580".to_vec()));
        p.wrong(1, 20);
        assert_eq!(p.message, Some(("Wrong PIN".into(), Tone::Warn)));
        p.wrong(5, 20);
        assert_eq!(p.message, Some(("Wrong PIN · 15 tries left before all data is erased".into(), Tone::Warn)));
        p.wrong(19, 20);
        assert_eq!(p.message, Some(("Wrong PIN · 1 more wrong PIN erases all data".into(), Tone::Warn)));
        p.press(Key::Digit(4));
        p.locked(90);
        assert_eq!(p.len(), 0, "a wait clears what was typed");
        assert_eq!(p.message, Some(("Too many wrong PINs: try again in 1 min 30 s".into(), Tone::Warn)));
        assert_eq!(countdown(3 * 86400 + 7200), "3 d 2 h");
        assert_eq!(typed(&mut p, "1"), Step::Submit(b"1".to_vec()));
    }

    #[test]
    fn choosing_asks_twice() {
        let mut p = Pad::new(true, (1.0, true));
        assert_eq!(typed(&mut p, "123456"), Step::Typing);
        assert_eq!(p.title(), "Enter it again");
        assert_eq!(typed(&mut p, "123457"), Step::Typing, "a different second entry starts over");
        assert_eq!(p.title(), "Choose a PIN");
        assert_eq!(typed(&mut p, "24681357"), Step::Typing);
        assert_eq!(typed(&mut p, "24681357"), Step::Submit(b"24681357".to_vec()));
    }

    #[test]
    fn advice_follows_the_length() {
        let mut p = Pad::new(true, (1.0, true));
        for _ in 0..4 {
            p.press(Key::Digit(1));
        }
        assert_eq!(p.message, Some(("4 digits: up to 2 hours to guess on this phone".into(), Tone::Warn)));
        for _ in 0..4 {
            p.press(Key::Digit(1));
        }
        assert_eq!(p.message, Some(("8 digits: up to 3 years to guess on this phone".into(), Tone::Good)));
        // No hardware key (D56): guessed from a copy, at the assumed attacker's speed.
        let mut p = Pad::new(true, (1.0 / 10_000.0, false));
        for _ in 0..8 {
            p.press(Key::Digit(1));
        }
        assert_eq!(p.message, Some(("8 digits: up to 2 hours to guess from a copy".into(), Tone::Good)));
        assert_eq!(duration(0.5), "a moment");
        assert_eq!(duration(1e30), "millions of years");
    }

    #[test]
    fn pins_are_bounded() {
        let mut p = Pad::new(false, (1.0, true));
        for _ in 0..MAX_PIN + 10 {
            p.press(Key::Digit(7));
        }
        assert_eq!(p.len(), MAX_PIN);
        for _ in 0..MAX_PIN + 10 {
            p.press(Key::Delete);
        }
        assert_eq!(p.len(), 0);
    }

    #[test]
    fn keys_are_big_and_hit() {
        let m = display::Memory::new(720, 1600).mode();
        let l = Layout::new(&m);
        assert!(COL * l.u >= 48.0 && ROW * l.u >= 48.0);
        for (i, k) in Layout::keys().iter().enumerate() {
            let (x, y) = l.centre(i);
            assert_eq!(l.hit(x, y), Some(*k));
            assert_eq!(l.hit(x + 40.0 * l.u, y + 30.0 * l.u), Some(*k));
        }
        assert_eq!(l.hit(10.0, 10.0), None);
        let (_, last) = l.centre(10);
        assert_eq!(l.hit(l.w * 0.5, last + ROW * l.u * 0.5 - 1.0), Some(Key::Digit(0)));
        assert_eq!(l.hit(l.w * 0.5, last + ROW * l.u * 0.5 + 1.0), None, "no switches under the keypad (D87)");
    }

    #[test]
    fn the_welcome_renders_and_its_button_is_large_enough() {
        for (w, h) in [(720u32, 1560u32), (1080, 2400), (360, 640)] {
            let mut mem = display::Memory::new(w, h);
            let mut paint = Painter::new(mem.mode()).unwrap();
            paint.draw_welcome(mem.back(), false);
            let (cx, cy, bw, bh) = paint.layout().start_button();
            assert!(bw >= 48.0 && bh >= 48.0, "{bw} x {bh}");
            assert!(cy + bh * 0.5 < h as f32 && cx - bw * 0.5 > 0.0, "the button is on the screen");
            assert!(paint.layout().hit_start(cx, cy) && !paint.layout().hit_start(cx, cy - bh));
            if let Ok(dir) = std::env::var("LUMEN_SHOT_DIR") {
                std::fs::write(format!("{dir}/welcome-{w}x{h}.png"), pngw::encode(w, h, mem.pixels())).unwrap();
            }
        }
    }

    #[test]
    fn renders() {
        for (w, h) in [(720u32, 1600u32), (360, 640)] {
            let mut mem = display::Memory::new(w, h);
            let mut paint = Painter::new(mem.mode()).unwrap();
            let mut p = Pad::new(w != 720, (1.0, true));
            for d in [1, 2, 3, 4, 5, 6] {
                p.press(Key::Digit(d));
            }
            p.pressed = Some(Key::Digit(5));
            paint.draw(&p, mem.back(), false);
            if let Ok(dir) = std::env::var("LUMEN_SHOT_DIR") {
                std::fs::write(format!("{dir}/pin-{w}x{h}.png"), pngw::encode(w, h, mem.pixels())).unwrap();
            }
        }
    }
}
