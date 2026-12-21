//! The live home background (D74): soft light shapes at three depths and an aurora band, drifting slowly. It
//! never competes with the UI's own motion: it steps only on frames where nothing else moves, and rests while a
//! window covers it. [`sky`] shifts the shapes by depth (parallax) for when the home screen gets pages. It moves while the phone is used and for [`ALIVE`] after, eases to
//! a stop, and then asks for no frames: a still sky costs nothing.

use crate::sun::Light;
use render::{Band, Glow, LayerId, Paint, Scene, Sky};

/// How long the sky keeps moving after the last touch or wake (ns).
pub const ALIVE: u64 = 20_000_000_000;
/// How fast it eases in and out (ns, time constant).
const EASE: f64 = 0.8e9;
/// The longest step one frame advances (s): after a pause it does not jump.
const MAX_STEP: f64 = 0.1;
/// How often it moves (ns): its shapes travel a few pixels a second, so 20 steps a second are smooth, and the
/// frames between them are left to whatever else moves (or to nothing).
pub const STEP: u64 = 50_000_000;
/// How soon a still sky is drawn in a new light (ns).
const DUE: u64 = 5_000_000;

/// A light shape: where it rests, its orbit (radius and period, s), depth (0 far .. 1 near) and look.
struct Shape {
    at: [f32; 2],
    orbit: [f32; 2],
    period: f32,
    phase: f32,
    depth: f32,
    color: [f32; 3],
    strength: f32,
    falloff: f32,
}

const SHAPES: [Shape; 4] = [
    // Far: big, soft, slow.
    Shape {
        at: [0.20, 0.14],
        orbit: [0.07, 0.04],
        period: 90.0,
        phase: 0.0,
        depth: 0.0,
        color: [0.45, 0.22, 1.0],
        strength: 0.55,
        falloff: 5.0,
    },
    Shape {
        at: [0.86, 0.78],
        orbit: [0.06, 0.05],
        period: 75.0,
        phase: 2.1,
        depth: 0.35,
        color: [0.08, 0.45, 1.0],
        strength: 0.45,
        falloff: 6.0,
    },
    // Near: smaller, quicker.
    Shape {
        at: [0.75, 0.30],
        orbit: [0.08, 0.06],
        period: 52.0,
        phase: 4.0,
        depth: 0.7,
        color: [0.95, 0.25, 0.60],
        strength: 0.32,
        falloff: 14.0,
    },
    Shape {
        at: [0.22, 0.92],
        orbit: [0.07, 0.03],
        period: 64.0,
        phase: 1.0,
        depth: 1.0,
        color: [0.10, 0.80, 0.70],
        strength: 0.30,
        falloff: 12.0,
    },
];

/// The sky's clock and motion.
pub struct Live {
    /// Scene time (s): advances only while it moves.
    t: f64,
    /// 0 still .. 1 full speed.
    speed: f64,
    last: Option<u64>,
    until: u64,
    drawn: bool,
    /// When it was last drawn (ns).
    moved: u64,
    seen: bool,
    /// The sun's light on it (D128), and whether a step is owed for a new light (the sky may be still).
    light: Light,
    due: bool,
}

impl Default for Live {
    fn default() -> Self {
        Live::new()
    }
}

impl Live {
    pub fn new() -> Live {
        Live {
            t: 0.0,
            speed: 0.0,
            last: None,
            until: 0,
            drawn: false,
            moved: 0,
            seen: true,
            light: crate::sun::NIGHT,
            due: false,
        }
    }

    /// The sun has moved (D128): the sky is drawn in its light at the next step, moving or not.
    pub fn set_light(&mut self, light: Light) {
        if light != self.light {
            self.light = light;
            self.drawn = false;
            self.due = true;
        }
    }

    /// The phone is used (a touch, a key, the screen woken): the sky moves for [`ALIVE`] from `now` (ns).
    pub fn touch(&mut self, now: u64) {
        self.until = now.saturating_add(ALIVE);
    }

    /// The screen went off: the sky stops at once (nothing sees it).
    pub fn stop(&mut self) {
        self.until = 0;
        self.speed = 0.0;
        self.last = None;
        self.due = false;
    }

    /// A step is owed for a new light.
    pub fn due(&self) -> bool {
        self.due
    }

    /// Whether it moves (a frame is wanted).
    pub fn moving(&self) -> bool {
        self.speed > 0.0
    }

    /// How long until it moves next (ns), while it moves.
    pub fn next_in(&self, now: u64) -> Option<u64> {
        // A new light is drawn soon, moving or not (asked once: a sky nobody sees draws it when it is seen).
        if self.due {
            return Some(DUE);
        }
        self.moving().then(|| self.moved.saturating_add(STEP).saturating_sub(now))
    }

    /// Advances to `now` (ns), `seen` whether it shows (no window over it): the sky to draw when it changed, None
    /// when it is still and unchanged.
    pub fn step(&mut self, now: u64, seen: bool) -> Option<Paint> {
        self.due = false;
        if self.drawn && self.moving() && now < self.moved.saturating_add(STEP) {
            return None;
        }
        if !seen {
            // Nothing sees it: it rests where it is.
            self.seen = false;
            self.speed = 0.0;
            self.last = None;
            return None;
        }
        if !self.seen {
            // Seen again: it moves as if just touched.
            self.seen = true;
            self.touch(now);
        }
        let target = if now < self.until { 1.0 } else { 0.0 };
        if let Some(last) = self.last {
            let dt = now.saturating_sub(last) as f64;
            let k = 1.0 - (-dt / EASE).exp();
            self.speed += (target - self.speed) * k;
            if target == 0.0 && self.speed < 0.01 {
                self.speed = 0.0;
            }
            self.t += (dt / 1e9).min(MAX_STEP) * self.speed;
        } else if target > 0.0 {
            self.speed = self.speed.max(0.01);
        }
        self.last = (self.speed > 0.0).then_some(now);
        if self.drawn && self.speed == 0.0 {
            return None;
        }
        self.drawn = true;
        self.moved = now;
        Some(Paint::Sky(Box::new(sky(self.t as f32, 0.0, self.light))))
    }
}

/// The home background layer and its motion.
pub struct Background {
    id: LayerId,
    pub live: Live,
}

impl Background {
    /// The sky layer of `scene` (the one [`crate::new_ui`] added), if there is one.
    pub fn find(scene: &Scene) -> Option<Background> {
        let id = scene.layers().find(|(_, l)| matches!(l.paint(), Paint::Sky(_))).map(|(id, _)| id)?;
        Some(Background { id, live: Live::new() })
    }

    /// Moves the sky to `now` (ns), `seen` whether it shows: whether it changed (a frame is wanted).
    pub fn step(&mut self, scene: &mut Scene, now: u64, seen: bool) -> bool {
        match self.live.step(now, seen) {
            Some(p) => {
                scene.set_paint(self.id, p);
                true
            }
            None => false,
        }
    }
}

/// The sky's colours under one light: the gradient's ends, what the light shapes lean to and how far, and the
/// band.
struct Look {
    top: [f32; 3],
    bottom: [f32; 3],
    glow: [f32; 3],
    lean: f32,
    band: f32,
    band_colors: [[f32; 3]; 2],
}

/// Night: the shapes in their own colours, the aurora at its strongest.
const NIGHT: Look = Look {
    top: [0.020, 0.030, 0.090],
    bottom: [0.060, 0.035, 0.150],
    glow: [0.0; 3],
    lean: 0.0,
    band: 0.38,
    band_colors: [[0.10, 0.85, 0.80], [0.60, 0.30, 1.0]],
};
/// Day: a deep blue (never a bright one: the home's ink is white on it, D110), the shapes paler and bluer, the
/// band a faint haze.
const DAY: Look = Look {
    top: [0.035, 0.110, 0.340],
    bottom: [0.090, 0.260, 0.500],
    glow: [0.45, 0.70, 1.0],
    lean: 0.55,
    band: 0.16,
    band_colors: [[0.50, 0.90, 1.0], [0.70, 0.80, 1.0]],
};
/// The sun rising: indigo over rose.
const DAWN: Look = Look {
    top: [0.100, 0.070, 0.260],
    bottom: [0.460, 0.220, 0.300],
    glow: [1.0, 0.55, 0.62],
    lean: 0.6,
    band: 0.26,
    band_colors: [[1.0, 0.70, 0.55], [0.75, 0.45, 1.0]],
};
/// The sun setting: violet over amber.
const DUSK: Look = Look {
    top: [0.110, 0.050, 0.220],
    bottom: [0.500, 0.200, 0.100],
    glow: [1.0, 0.45, 0.18],
    lean: 0.6,
    band: 0.26,
    band_colors: [[1.0, 0.55, 0.20], [0.85, 0.30, 0.70]],
};

fn mix(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k
}

fn mix3(a: [f32; 3], b: [f32; 3], k: f32) -> [f32; 3] {
    [mix(a[0], b[0], k), mix(a[1], b[1], k), mix(a[2], b[2], k)]
}

impl Look {
    fn mix(&self, to: &Look, k: f32) -> Look {
        // What the shapes lean to is a colour only where they lean at all: weighed by how far.
        let (wa, wb) = (self.lean * (1.0 - k), to.lean * k);
        let glow = if wa + wb > 0.0 { mix3(self.glow, to.glow, wb / (wa + wb)) } else { [0.0; 3] };
        Look {
            top: mix3(self.top, to.top, k),
            bottom: mix3(self.bottom, to.bottom, k),
            glow,
            lean: mix(self.lean, to.lean, k),
            band: mix(self.band, to.band, k),
            band_colors: [
                mix3(self.band_colors[0], to.band_colors[0], k),
                mix3(self.band_colors[1], to.band_colors[1], k),
            ],
        }
    }

    /// Night to day by the sun's height, then the low sun's colour over it.
    fn under(light: Light) -> Look {
        let low = if light.rising { &DAWN } else { &DUSK };
        NIGHT.mix(&DAY, light.day.clamp(0.0, 1.0)).mix(low, light.low.clamp(0.0, 1.0) * 0.85)
    }
}

/// The accent the sky's light gives (D128): the hue (degrees) its shapes lean to under `light`, None at night
/// (the theme's own accent then). `own` is that accent's hue: the sky's comes in as its light does, without a
/// jump.
pub fn accent(light: Light, own: f32) -> Option<f32> {
    let look = Look::under(light);
    let sky = style::color::hue([look.glow[0], look.glow[1], look.glow[2], 1.0])?;
    // Wholly the sky's from where its shapes are half way to its colour.
    let w = (look.lean / 0.3).clamp(0.0, 1.0);
    if w <= 0.0 {
        return None;
    }
    // Round the hue circle the short way (from violet to the dusk's amber through rose, not through grey).
    let turn = (sky - own + 180.0).rem_euclid(360.0) - 180.0;
    Some((own + turn * w).rem_euclid(360.0))
}

/// The sky at scene time `t` (s), shifted up by `shift` (a fraction of the height, for the nearest shapes; far ones
/// move less), under the sun's `light` (D128).
pub fn sky(t: f32, shift: f32, light: Light) -> Sky {
    use std::f32::consts::TAU;
    let look = Look::under(light);
    let glows = SHAPES.map(|s| {
        let a = TAU * t / s.period + s.phase;
        // Near shapes move more with the list than far ones: depth.
        let par = shift * (0.04 + 0.22 * s.depth);
        let breathe = 1.0 + 0.12 * (a * 2.0).sin();
        Glow {
            at: [s.at[0] + s.orbit[0] * a.cos(), s.at[1] + s.orbit[1] * (a * 1.3).sin() - par],
            color: mix3(s.color, look.glow, look.lean),
            strength: s.strength * breathe,
            falloff: s.falloff,
        }
    });
    let band = Band {
        y: 0.60 - shift * 0.10,
        phase: [(t * 0.17) % TAU, (t * 0.11) % TAU],
        strength: look.band,
        colors: look.band_colors,
    };
    Sky { top: look.top, bottom: look.bottom, glows, band }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    #[test]
    fn moves_while_used_then_eases_to_a_stop_and_asks_for_nothing() {
        let mut l = Live::new();
        assert!(l.step(0, true).is_some(), "the first frame draws it");
        assert!(l.step(S / 10, true).is_none(), "untouched: still, no frames");
        l.touch(S);
        let (mut frames, mut last) = (0, 0);
        let mut t = S;
        while t < S + ALIVE + 10 * S {
            if l.step(t, true).is_some() {
                frames += 1;
                last = t;
            }
            t += S / 100;
        }
        assert!(last > S + ALIVE, "it moved the whole time it was used, then eased out");
        assert!(frames > 20 * 20 && frames < 20 * 26, "{frames} steps: about 20 a second");
        assert!(!l.moving());
        assert_eq!(l.next_in(t), None);
    }

    #[test]
    fn it_rests_while_covered_and_moves_again_when_shown() {
        let mut l = Live::new();
        l.touch(0);
        assert!(l.step(0, true).is_some());
        assert!(l.step(S, false).is_none(), "covered: rests");
        assert!(!l.moving());
        assert!(l.step(2 * S, false).is_none());
        assert!(l.step(30 * S, true).is_some(), "shown again (long after the touch): moving");
        assert!(l.moving());
    }

    #[test]
    fn a_long_pause_does_not_jump_and_the_screen_off_stops_it() {
        let mut l = Live::new();
        l.touch(0);
        l.step(0, true);
        l.step(S / 10, true);
        assert_eq!(l.next_in(S / 10), Some(STEP));
        let before = l.t;
        l.step(10 * S, true);
        assert!(l.t - before <= MAX_STEP + 1e-9);
        l.stop();
        assert!(!l.moving());
    }

    #[test]
    fn the_sky_takes_the_suns_light_and_white_ink_stays_readable_on_it() {
        use crate::sun::{NIGHT, light_of};
        // No place known: the sky as it always was.
        let night = sky(3.0, 0.0, NIGHT);
        assert_eq!(
            (night.top, night.bottom, night.band.strength),
            ([0.020, 0.030, 0.090], [0.060, 0.035, 0.150], 0.38)
        );
        assert_eq!(night.glows[0].color, SHAPES[0].color);
        // Day is bluer and lighter, dawn and dusk are warm below, and they differ.
        let (day, dawn, dusk) = (
            sky(3.0, 0.0, light_of(40.0, false)),
            sky(3.0, 0.0, light_of(0.0, true)),
            sky(3.0, 0.0, light_of(0.0, false)),
        );
        assert!(day.bottom[2] > 3.0 * night.bottom[2] && day.bottom[2] > day.bottom[0]);
        assert!(dawn.bottom[0] > dawn.bottom[2] && dusk.bottom[0] > 2.0 * dusk.bottom[2]);
        assert!(dawn.bottom != dusk.bottom && day.glows[2].color != night.glows[2].color);
        // Through a whole day no step shows, and the gradient never gets so light that white ink fails on it
        // (4.5 to 1 needs a ground under 0.18 of white's light; the shapes add theirs, so well under).
        let lum = |c: [f32; 3]| {
            let lin = c.map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
            0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
        };
        for rising in [true, false] {
            let mut last = sky(3.0, 0.0, light_of(-30.0, rising));
            for i in -300..=900 {
                let s = sky(3.0, 0.0, light_of(f64::from(i) / 10.0, rising));
                assert!(lum(s.top) < 0.10 && lum(s.bottom) < 0.10, "{i}: {:?} {:?}", s.top, s.bottom);
                let step = s.bottom.iter().zip(last.bottom).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(step < 0.01, "{i}: {step}");
                last = s;
            }
        }
    }

    #[test]
    fn a_new_light_draws_the_sky_once_even_when_it_is_still() {
        let mut l = Live::new();
        assert!(l.step(0, true).is_some());
        assert!(l.step(S, true).is_none(), "still");
        assert_eq!(l.next_in(S), None);
        l.set_light(crate::sun::light_of(30.0, false));
        assert_eq!(l.next_in(S), Some(DUE), "a step is asked for");
        assert!(l.step(2 * S, true).is_some(), "the new light");
        assert_eq!(l.next_in(2 * S), None, "once");
        assert!(l.step(3 * S, true).is_none());
        l.set_light(crate::sun::light_of(30.0, false));
        assert!(l.step(4 * S, true).is_none(), "the same light: nothing");
    }

    #[test]
    fn near_shapes_move_more_with_depth() {
        let (a, b) = (sky(0.0, 0.0, crate::sun::NIGHT), sky(0.0, 0.2, crate::sun::NIGHT));
        let moved = |i: usize| (a.glows[i].at[1] - b.glows[i].at[1]).abs();
        assert!(moved(3) > 3.0 * moved(0), "{} {}", moved(3), moved(0));
    }

    /// The accent follows the sky (D128): the theme's own at night, blue by day, rose at dawn, amber at dusk,
    /// and never with a jump as the sun climbs or sinks.
    #[test]
    fn the_accent_is_the_skys_hue_and_comes_without_a_jump() {
        use crate::sun::light_of;
        const OWN: f32 = 262.0;
        assert_eq!(accent(crate::sun::NIGHT, OWN), None);
        assert_eq!(accent(light_of(-30.0, true), OWN), None);
        let day = accent(light_of(40.0, false), OWN).unwrap();
        assert!((225.0..270.0).contains(&day), "{day}");
        let dawn = accent(light_of(0.0, true), OWN).unwrap();
        assert!(!(40.0..320.0).contains(&dawn), "{dawn}");
        let dusk = accent(light_of(0.0, false), OWN).unwrap();
        assert!((30.0..85.0).contains(&dusk), "{dusk}");
        for rising in [true, false] {
            let mut last = OWN;
            for i in -200..=600 {
                let now = accent(light_of(f64::from(i) * 0.1, rising), OWN).unwrap_or(OWN);
                let step = (now - last + 180.0).rem_euclid(360.0) - 180.0;
                assert!(step.abs() < 6.0, "{step} degrees of hue at {} degrees of sun", f64::from(i) * 0.1);
                last = now;
            }
        }
    }
}
