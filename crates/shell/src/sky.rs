//! The live home background (D74): soft light shapes at three depths and an aurora band, drifting slowly. It
//! never competes with the UI's own motion: it steps only on frames where nothing else moves, and rests while a
//! window covers it. [`sky`] shifts the shapes by depth (parallax) for when the home screen gets pages. It moves while the phone is used and for [`ALIVE`] after, eases to
//! a stop, and then asks for no frames: a still sky costs nothing.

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
}

impl Default for Live {
    fn default() -> Self {
        Live::new()
    }
}

impl Live {
    pub fn new() -> Live {
        Live { t: 0.0, speed: 0.0, last: None, until: 0, drawn: false, moved: 0, seen: true }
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
    }

    /// Whether it moves (a frame is wanted).
    pub fn moving(&self) -> bool {
        self.speed > 0.0
    }

    /// How long until it moves next (ns), while it moves.
    pub fn next_in(&self, now: u64) -> Option<u64> {
        self.moving().then(|| self.moved.saturating_add(STEP).saturating_sub(now))
    }

    /// Advances to `now` (ns), `seen` whether it shows (no window over it): the sky to draw when it changed, None
    /// when it is still and unchanged.
    pub fn step(&mut self, now: u64, seen: bool) -> Option<Paint> {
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
        Some(Paint::Sky(Box::new(sky(self.t as f32, 0.0))))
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

/// The sky at scene time `t` (s), shifted up by `shift` (a fraction of the height, for the nearest shapes; far ones
/// move less).
pub fn sky(t: f32, shift: f32) -> Sky {
    use std::f32::consts::TAU;
    let glows = SHAPES.map(|s| {
        let a = TAU * t / s.period + s.phase;
        // Near shapes move more with the list than far ones: depth.
        let par = shift * (0.04 + 0.22 * s.depth);
        let breathe = 1.0 + 0.12 * (a * 2.0).sin();
        Glow {
            at: [s.at[0] + s.orbit[0] * a.cos(), s.at[1] + s.orbit[1] * (a * 1.3).sin() - par],
            color: s.color,
            strength: s.strength * breathe,
            falloff: s.falloff,
        }
    });
    let band = Band {
        y: 0.60 - shift * 0.10,
        phase: [(t * 0.17) % TAU, (t * 0.11) % TAU],
        strength: 0.38,
        colors: [[0.10, 0.85, 0.80], [0.60, 0.30, 1.0]],
    };
    Sky { top: [0.020, 0.030, 0.090], bottom: [0.060, 0.035, 0.150], glows, band }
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
    fn near_shapes_move_more_with_depth() {
        let (a, b) = (sky(0.0, 0.0), sky(0.0, 0.2));
        let moved = |i: usize| (a.glows[i].at[1] - b.glows[i].at[1]).abs();
        assert!(moved(3) > 3.0 * moved(0), "{} {}", moved(3), moved(0));
    }
}
