//! The charging screen (D72): when a charger turned the phone on, init shows the charge instead of starting the
//! system. Lumen's light breathes in a ring that fills with the charge; the screen sleeps after a while, a press of
//! the power key wakes it, holding the key starts the phone, and pulling the cable turns it off again.

use battery::{Battery, Status};
use display::Mode;
use glow::{Gamma, Pose};
use input::Event;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How long the power key is held to start the phone.
pub const HOLD: Duration = Duration::from_secs(1);
/// The screen sleeps this long after it was woken.
pub const AWAKE: Duration = Duration::from_secs(12);
/// How often the charge is read while nothing else happens (the kernel's power-supply events are the main loop's).
const READ_EVERY: Duration = Duration::from_secs(2);
const FPS: u32 = 30;
/// The light fades out over this before the screen sleeps.
const FADE: Duration = Duration::from_millis(300);
const FADE_STEPS: u32 = 10;
/// evdev's KEY_POWER.
const KEY_POWER: u16 = 116;

/// How the charging screen ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// The power key was held: start the phone.
    Start,
    /// The charger was taken away: turn off.
    Off,
}

/// The charging screen on its thread.
pub struct Charger {
    ready: Arc<AtomicBool>,
    thread: JoinHandle<Outcome>,
}

pub fn start() -> Charger {
    let ready = Arc::new(AtomicBool::new(false));
    let flag = ready.clone();
    let thread = thread::spawn(move || match run(&flag) {
        Ok(o) => o,
        Err(e) => {
            // Without a screen the phone cannot be charged knowingly: it starts as when the power key is held.
            crate::log(&format!("charging screen: {e}; starting the phone"));
            Outcome::Start
        }
    });
    Charger { ready, thread }
}

impl Charger {
    /// The vendor's drivers are set up: from now on a battery without a charger means the cable was pulled (before,
    /// it can mean a charger driver not probed yet).
    pub fn ready(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }

    pub fn wait(self) -> Outcome {
        self.thread.join().unwrap_or(Outcome::Start)
    }
}

/// What the screen shows of the battery; a change redraws the still part.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    percent: Option<u8>,
    status: &'static str,
}

fn shown(b: Option<&Battery>) -> Shown {
    let Some(b) = b else { return Shown { percent: None, status: "Charging" } };
    let status = match (b.status, b.bad_health()) {
        (_, Some("Overheat")) => "Too warm: charging paused",
        (_, Some("Cold")) => "Too cold: charging paused",
        (Status::Full, _) => "Charged",
        (Status::NotCharging, _) => "Not charging",
        _ => "Charging",
    };
    Shown { percent: b.percent, status }
}

/// The still part: night sky, halo, the ring filled to the charge, the charge and what the battery does.
fn still(m: &Mode, g: &Gamma, p: &mut crate::pinscreen::Painter, s: &Shown, buf: &mut [u8]) {
    let (u, cx, cy) = (glow::unit(m), light_at(m).0, light_at(m).1);
    glow::base(m, g, buf, cx, cy);
    let fill = f32::from(s.percent.unwrap_or(0)) / 100.0;
    glow::ring(m, g, buf, cx, cy, 86.0 * u, 4.0 * u, fill, [0.22, 0.80, 0.50]);
    let white = [1.0, 1.0, 1.0];
    let soft = [0.75, 0.80, 0.92];
    if let Some(pc) = s.percent {
        p.text(buf, &format!("{pc}%"), 40.0 * u, cx, cy + 150.0 * u, white, 1.0);
    }
    p.text(buf, s.status, 16.0 * u, cx, cy + 196.0 * u, soft, 1.0);
    let hint = "Hold the power key to start";
    p.text(buf, hint, 13.0 * u, cx, m.height as f32 - 56.0 * u, soft, 0.55);
}

fn light_at(m: &Mode) -> (f32, f32) {
    (m.width as f32 * 0.5, m.height as f32 * 0.38)
}

fn run(ready: &AtomicBool) -> io::Result<Outcome> {
    let mut d = crate::devnodes::open_display(&|| false)?;
    let m = d.mode();
    let mut input = input::open((m.width, m.height))?;
    let g = Gamma::new();
    let mut painter = crate::pinscreen::Painter::with_light(m, light_at(&m).1)?;
    // The backlight is looked up when it is used: its driver may be a vendor module that loads after this starts.
    // The bootloader lights the panel on its own: the kernel's brightness then reads 0 while the light is on, so the
    // screen sets a level of its own as soon as the driver is there, and fades from that level, not from the reading.
    let backlight = || power::backlight::Backlight::find(Path::new("/sys/class"));
    let mut level: Option<u32> = None;
    let (cx, cy) = light_at(&m);
    let class = Path::new(battery::CLASS);
    let mut bat = battery::read(class);
    let mut now_shown = shown(bat.as_ref());
    let mut base = vec![0u8; m.stride * m.height as usize];
    still(&m, &g, &mut painter, &now_shown, &mut base);
    crate::log(&format!("charging screen: {} {}x{}; {:?}", d.name(), m.width, m.height, bat));
    let start = Instant::now();
    let frame = Duration::from_secs(1) / FPS;
    let mut awake_until = Some(start + AWAKE);
    let mut full_copies = 0u32; // buffers that have the current still part
    let mut held: Option<Instant> = None;
    let mut read_at = start;
    let mut fed = false;
    let mut light_after_frame = false;
    loop {
        let now = Instant::now();
        if now >= read_at {
            read_at = now + READ_EVERY;
            let before = bat.clone();
            bat = battery::read(class);
            if bat != before {
                crate::log(&format!("charging screen: {bat:?}"));
            }
            // Taken away = seen feeding the battery after the vendor's drivers came up, then not: a charger driver
            // still starting (reporting nothing online) is not a pulled cable.
            let feeding = bat.as_ref().is_some_and(Battery::on_power);
            if ready.load(Ordering::SeqCst) {
                if feeding {
                    fed = true;
                } else if fed && bat.is_some() {
                    crate::log(&format!("charging screen: the charger was taken away ({bat:?}): turning off"));
                    return Ok(Outcome::Off);
                }
            }
            let s = shown(bat.as_ref());
            if s != now_shown {
                now_shown = s;
                still(&m, &g, &mut painter, &now_shown, &mut base);
                full_copies = 0;
            }
        }
        if let Some(h) = held
            && now.duration_since(h) >= HOLD
        {
            crate::log("charging screen: power key held: starting the phone");
            return Ok(Outcome::Start);
        }
        if awake_until.is_some_and(|t| now >= t) {
            awake_until = None;
            // As Android does: the light fades out and the panel shows black before it is powered down (a panel
            // switched off while it holds a picture can drift to grey).
            let b = backlight();
            if let Some(b) = &b {
                let l = *level.get_or_insert(b.max / 2);
                for k in (0..FADE_STEPS).rev() {
                    let _ = b.set(l * k / FADE_STEPS);
                    thread::sleep(FADE / FADE_STEPS);
                }
            }
            let black = glow::pack(&m, &g, [0.0; 3]);
            for _ in 0..m.buffers.max(1) {
                d.back().as_chunks_mut::<4>().0.iter_mut().for_each(|px| *px = black);
                d.present()?;
            }
            full_copies = 0;
            if let Err(e) = d.set_power(false) {
                crate::log(&format!("charging screen: panel off: {e}"));
            }
            if b.is_none() {
                crate::log("charging screen: no backlight to turn off");
            }
        }
        if awake_until.is_some() {
            let buf = d.back();
            if full_copies < m.buffers.max(1) {
                let n = buf.len().min(base.len());
                if let (Some(to), Some(from)) = (buf.get_mut(..n), base.get(..n)) {
                    to.copy_from_slice(from);
                }
                full_copies += 1;
            }
            glow::light(&m, &g, &base, buf, cx, cy, &Pose::charging(start.elapsed().as_secs_f32()));
            d.present()?;
            // Lit once the woken screen shows its picture (no flash of the black it slept with).
            if (light_after_frame || level.is_none())
                && let Some(b) = backlight()
            {
                let l = *level.get_or_insert(b.max / 2);
                if let Err(e) = b.set(l) {
                    crate::log(&format!("charging screen: backlight: {e}"));
                }
                light_after_frame = false;
            }
        }
        // Sleep to the next frame (awake), the hold time or the next read, whichever comes first; keys end it early.
        let mut next = read_at;
        if awake_until.is_some() {
            next = next.min(Instant::now() + frame);
        }
        if let Some(h) = held {
            next = next.min(h + HOLD);
        }
        let wait = next.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32;
        for e in input.wait(wait.max(1))? {
            let Event::Key { code: KEY_POWER, down, .. } = e else { continue };
            if !down {
                held = None;
                continue;
            }
            held = Some(Instant::now());
            if awake_until.is_none() {
                if let Err(e) = d.set_power(true) {
                    crate::log(&format!("charging screen: panel on: {e}"));
                }
                light_after_frame = true;
                full_copies = 0;
            }
            awake_until = Some(Instant::now() + AWAKE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use display::Display;

    #[test]
    fn the_screen_says_what_the_battery_does() {
        let b = |status, health: Option<&str>| Battery {
            percent: Some(42),
            status,
            plugged: true,
            health: health.map(str::to_string),
            temp_c: None,
        };
        assert_eq!(shown(None).status, "Charging");
        assert_eq!(shown(Some(&b(Status::Full, None))).status, "Charged");
        assert_eq!(shown(Some(&b(Status::Charging, Some("Overheat")))).status, "Too warm: charging paused");
        assert_eq!(shown(Some(&b(Status::Charging, Some("Good")))), Shown { percent: Some(42), status: "Charging" });
    }

    #[test]
    fn renders() {
        let mut mem = display::Memory::new(360, 780);
        let m = mem.mode();
        let g = Gamma::new();
        let mut p = crate::pinscreen::Painter::with_light(m, light_at(&m).1).unwrap();
        let mut base = vec![0u8; m.stride * m.height as usize];
        still(&m, &g, &mut p, &Shown { percent: Some(68), status: "Charging" }, &mut base);
        let (cx, cy) = light_at(&m);
        glow::light(&m, &g, &base.clone(), &mut base, cx, cy, &Pose::charging(0.9));
        mem.back().copy_from_slice(&base);
        // The ring is filled at three o'clock (25%), not at nine (75% > 68%).
        let px = mem.pixels();
        let at = |x: usize, y: usize| &px[(y * 360 + x) * 4..(y * 360 + x) * 4 + 4];
        let (right, left) = (at(cx as usize + 86, cy as usize), at(cx as usize - 86, cy as usize));
        assert!(right[1] > 150 && right[1] > right[0] + 60, "{right:?}");
        assert!(left[1] < 120, "{left:?}");
        if let Ok(path) = std::env::var("LUMEN_SHOT") {
            std::fs::write(path, pngw::encode(360, 780, px)).unwrap();
        }
    }
}
