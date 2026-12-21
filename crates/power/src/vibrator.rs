//! The vibrator (D124), from the kernel's own interfaces (D15), the first that is there:
//!
//! - **force feedback**: an input device that reports `FF_RUMBLE` (mainline's vibrator drivers: pm8xxx-vib,
//!   pwm-vibra, gpio-vibra, drv260x…). The only one of the three with a strength.
//! - **LED class**: `leds/vibrator` with `duration` and `activate` (phone kernels since 4.9; the AOSP default
//!   vibrator HAL's interface name, the same on every maker's phone).
//! - **timed output**: `timed_output/vibrator/enable` (phone kernels before that).
//!
//! A phone whose motor is reached only through its maker's vibrator HAL has none of these: that backend is not
//! built yet, and such a phone reports no vibrator.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};

/// The AOSP name of the motor in the LED class and in timed output.
pub const NAME: &str = "vibrator";
/// The longest pulse played (ms): feedback, never a ring.
pub const LONGEST: u16 = 100;

const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const FF_MAX: usize = 0x7f;
/// `EVIOCSFF`: `_IOW('E', 0x80, struct ff_effect)`.
const EVIOCSFF: u64 = (1 << 30) | ((std::mem::size_of::<FfEffect>() as u64) << 16) | (0x45 << 8) | 0x80;

/// `EVIOCGBIT(ev, len)`: `_IOC(_IOC_READ, 'E', 0x20 + ev, len)`.
const fn eviocgbit(ev: u16, len: usize) -> u64 {
    (2 << 30) | ((len as u64) << 16) | (0x45 << 8) | (0x20 + ev as u64)
}

/// The kernel's `struct ff_effect` (linux/input.h) on a 64-bit kernel, its union seen as a rumble.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger: [u16; 2],
    /// Length and delay (ms).
    replay: [u16; 2],
    _pad: u16,
    strong: u16,
    weak: u16,
    /// The rest of the union (its largest member holds a pointer, so it is 32 bytes at 8-byte alignment).
    _rest: [u32; 5],
    _tail: u64,
}

/// One pulse: how long (ms) and how strong (0 to 1; a motor that is only on or off ignores it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pulse {
    pub ms: u16,
    pub strength: f32,
}

#[derive(Debug)]
pub enum Vibrator {
    /// The event node, open for writing, and the effect's id once the kernel gave one.
    Ff(File, Option<i16>),
    Led(PathBuf),
    Timed(PathBuf),
}

fn led(class: &Path) -> Option<PathBuf> {
    let dir = class.join("leds").join(NAME);
    (dir.join("duration").exists() && dir.join("activate").exists()).then_some(dir)
}

fn timed(class: &Path) -> Option<PathBuf> {
    Some(class.join("timed_output").join(NAME).join("enable")).filter(|p| p.exists())
}

/// The input nodes under `input` (`/dev/input`) that rumble, opened for writing, in name order.
fn rumblers(input: &Path) -> Vec<File> {
    let mut nodes: Vec<PathBuf> = fs::read_dir(input).into_iter().flatten().flatten().map(|e| e.path()).collect();
    nodes.sort();
    let is_event = |p: &PathBuf| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("event"));
    let rumbles = |f: &File| {
        let mut bits = [0u8; FF_MAX / 8 + 1];
        // SAFETY: the request's length is the buffer's, so the kernel writes inside it.
        let got = unsafe { lsys::ioctl_ptr(f.as_raw_fd(), eviocgbit(EV_FF, bits.len()), bits.as_mut_ptr()) };
        let byte = bits.get(usize::from(FF_RUMBLE / 8)).copied().unwrap_or(0);
        got.is_ok() && byte & (1 << (FF_RUMBLE % 8)) != 0
    };
    let open = |p: PathBuf| OpenOptions::new().read(true).write(true).open(p).ok();
    nodes.into_iter().filter(is_event).filter_map(open).filter(rumbles).collect()
}

impl Vibrator {
    /// The phone's motor: under `class` (`/sys/class`) or among the nodes of `input` (`/dev/input`), or None.
    pub fn find(class: &Path, input: &Path) -> Option<Vibrator> {
        let ff = rumblers(input).into_iter().next().map(|f| Vibrator::Ff(f, None));
        ff.or_else(|| led(class).map(Vibrator::Led)).or_else(|| timed(class).map(Vibrator::Timed))
    }

    /// The files under `class` a service writes to play a pulse (for init to give them to it, D83). A
    /// force-feedback node comes with the input nodes' group instead.
    pub fn files(class: &Path) -> Vec<PathBuf> {
        let led = led(class).map(|d| vec![d.join("duration"), d.join("activate")]);
        led.or_else(|| timed(class).map(|p| vec![p])).unwrap_or_default()
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Vibrator::Ff(..) => "force feedback",
            Vibrator::Led(_) => "LED class",
            Vibrator::Timed(_) => "timed output",
        }
    }

    /// Plays one pulse now (a running one is replaced). Returns when the kernel has taken it, not when it ends.
    pub fn play(&mut self, p: Pulse) -> io::Result<()> {
        let ms = p.ms.clamp(1, LONGEST);
        match self {
            Vibrator::Ff(f, id) => {
                let strong = (p.strength.clamp(0.0, 1.0) * 65535.0) as u16;
                let mut e = FfEffect {
                    kind: FF_RUMBLE,
                    id: id.unwrap_or(-1),
                    replay: [ms, 0],
                    strong,
                    weak: strong,
                    ..FfEffect::default()
                };
                // SAFETY: `e` is the struct this request names, alive for the call; the kernel writes its id back.
                unsafe { lsys::ioctl_ptr(f.as_raw_fd(), EVIOCSFF, &mut e) }?;
                *id = Some(e.id);
                // A `struct input_event`: the time (unused), EV_FF, the effect, 1 = play once.
                let mut event = [0u8; 24];
                for (at, b) in
                    EV_FF.to_ne_bytes().iter().chain(&e.id.to_ne_bytes()).chain(&1i32.to_ne_bytes()).enumerate()
                {
                    if let Some(slot) = event.get_mut(16 + at) {
                        *slot = *b;
                    }
                }
                f.write_all(&event)
            }
            Vibrator::Led(dir) => {
                fs::write(dir.join("duration"), ms.to_string())?;
                fs::write(dir.join("activate"), "1")
            }
            Vibrator::Timed(enable) => fs::write(enable, ms.to_string()),
        }
    }

    /// Moves the motor to its own thread: a driver that is slow to take a pulse never holds up a frame.
    pub fn player(mut self) -> Player {
        let (tx, rx) = channel::<Pulse>();
        std::thread::spawn(move || {
            let mut said = false;
            while let Ok(mut p) = rx.recv() {
                // Pulses that came while the last one was being written: only the newest is felt.
                while let Ok(newer) = rx.try_recv() {
                    p = newer;
                }
                // A motor that refuses says so once (the log is not flooded at every tap).
                if let Err(e) = self.play(p)
                    && !said
                {
                    said = true;
                    eprintln!("vibrator ({}): {e}", self.kind());
                }
            }
        });
        Player(tx)
    }
}

/// A motor on its own thread.
#[derive(Clone, Debug)]
pub struct Player(Sender<Pulse>);

impl Player {
    /// Plays a pulse; never waits.
    pub fn play(&self, p: Pulse) {
        let _ = self.0.send(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-vib-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_effect_is_the_kernels_struct() {
        assert_eq!(std::mem::size_of::<FfEffect>(), 48);
        assert_eq!(std::mem::offset_of!(FfEffect, replay), 10);
        assert_eq!(std::mem::offset_of!(FfEffect, strong), 16);
        assert_eq!(EVIOCSFF, 0x4030_4580);
        assert_eq!(eviocgbit(EV_FF, 16), 0x8010_4535);
    }

    #[test]
    fn the_led_motor_is_found_and_played_then_timed_output() {
        let c = dir("class");
        let none = dir("noinput");
        assert!(Vibrator::find(&c, &none).is_none());
        assert!(Vibrator::files(&c).is_empty());
        let t = c.join("timed_output").join(NAME);
        fs::create_dir_all(&t).unwrap();
        fs::write(t.join("enable"), "0").unwrap();
        let mut v = Vibrator::find(&c, &none).unwrap();
        assert_eq!(v.kind(), "timed output");
        v.play(Pulse { ms: 12, strength: 0.5 }).unwrap();
        assert_eq!(fs::read_to_string(t.join("enable")).unwrap(), "12");
        // The LED class comes first where a kernel has both.
        let l = c.join("leds").join(NAME);
        fs::create_dir_all(&l).unwrap();
        fs::write(l.join("duration"), "0").unwrap();
        assert_eq!(Vibrator::find(&c, &none).unwrap().kind(), "timed output", "no `activate`: not the interface");
        fs::write(l.join("activate"), "0").unwrap();
        let mut v = Vibrator::find(&c, &none).unwrap();
        assert_eq!(v.kind(), "LED class");
        assert_eq!(Vibrator::files(&c), vec![l.join("duration"), l.join("activate")]);
        v.play(Pulse { ms: 5000, strength: 1.0 }).unwrap();
        assert_eq!(fs::read_to_string(l.join("duration")).unwrap(), LONGEST.to_string(), "never a ring");
        assert_eq!(fs::read_to_string(l.join("activate")).unwrap(), "1");
        fs::remove_dir_all(&c).unwrap();
        fs::remove_dir_all(&none).unwrap();
    }

    #[test]
    fn nodes_that_do_not_rumble_are_not_the_motor() {
        // A plain file answers no input request; a missing directory has nothing.
        let d = dir("input");
        fs::write(d.join("event0"), "x").unwrap();
        fs::write(d.join("mouse0"), "x").unwrap();
        assert!(rumblers(&d).is_empty());
        assert!(rumblers(Path::new("/nonexistent")).is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_player_plays_the_newest_pulse() {
        let c = dir("player");
        let t = c.join("timed_output").join(NAME);
        fs::create_dir_all(&t).unwrap();
        fs::write(t.join("enable"), "0").unwrap();
        let p = Vibrator::find(&c, Path::new("/nonexistent")).unwrap().player();
        p.play(Pulse { ms: 9, strength: 1.0 });
        p.play(Pulse { ms: 14, strength: 1.0 });
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while fs::read_to_string(t.join("enable")).unwrap() != "14" {
            assert!(std::time::Instant::now() < end, "the pulse was never played");
            std::thread::yield_now();
        }
        fs::remove_dir_all(&c).unwrap();
    }
}
