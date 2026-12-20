//! The one gesture recogniser (D27): touch points in, taps and drags out. The first finger down leads; others are
//! ignored until it lifts.

use crate::view::Phase;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    /// The finger went down at (x, y): find what is under it.
    Down { x: f32, y: f32 },
    /// Lifted soon without moving past the slop.
    Tap { x: f32, y: f32 },
    /// Moved past the slop: totals since down, velocity in pixels per second.
    Drag { phase: Phase, dx: f32, dy: f32, vx: f32, vy: f32 },
    /// Lifted after too long to be a tap, without dragging.
    Cancel,
}

/// A finger that moves less than this (pixels) is still tapping.
pub struct Recogniser {
    slop: f32,
    /// The leading finger: id, where and when it went down.
    down: Option<(u32, f32, f32, u64)>,
    dragging: bool,
    /// Recent (time ns, x, y) for the velocity.
    trail: Vec<(u64, f32, f32)>,
}

/// Longest press that still counts as a tap.
const TAP_NS: u64 = 500_000_000;
/// The velocity is measured over the last this many ns of movement.
const VELOCITY_NS: u64 = 80_000_000;

impl Recogniser {
    pub fn new(slop: f32) -> Recogniser {
        Recogniser { slop, down: None, dragging: false, trail: vec![] }
    }

    /// Every finger down now (empty: all lifted) at `time_ns`; the gestures this makes.
    pub fn touch(&mut self, time_ns: u64, points: &[input::Point]) -> Vec<Gesture> {
        let mut out = vec![];
        match self.down {
            None => {
                if let Some(p) = points.first() {
                    self.down = Some((p.id, p.x, p.y, time_ns));
                    self.dragging = false;
                    self.trail = vec![(time_ns, p.x, p.y)];
                    out.push(Gesture::Down { x: p.x, y: p.y });
                }
            }
            Some((id, x0, y0, t0)) => match points.iter().find(|p| p.id == id) {
                Some(p) => {
                    self.trail.push((time_ns, p.x, p.y));
                    self.trail.retain(|(t, _, _)| time_ns.saturating_sub(*t) <= VELOCITY_NS * 2);
                    let (dx, dy) = (p.x - x0, p.y - y0);
                    if !self.dragging && dx.hypot(dy) > self.slop {
                        self.dragging = true;
                        out.push(Gesture::Drag { phase: Phase::Start, dx, dy, vx: 0.0, vy: 0.0 });
                    } else if self.dragging {
                        let (vx, vy) = self.velocity(time_ns);
                        out.push(Gesture::Drag { phase: Phase::Move, dx, dy, vx, vy });
                    }
                }
                None => {
                    // The trail holds the last move at least; else the finger lifted where it went down.
                    let &(_, x, y) = self.trail.last().unwrap_or(&(t0, x0, y0));
                    if self.dragging {
                        let (vx, vy) = self.velocity(time_ns);
                        out.push(Gesture::Drag { phase: Phase::End, dx: x - x0, dy: y - y0, vx, vy });
                    } else if time_ns.saturating_sub(t0) <= TAP_NS {
                        out.push(Gesture::Tap { x: x0, y: y0 });
                    } else {
                        out.push(Gesture::Cancel);
                    }
                    self.down = None;
                    // Another finger still down starts afresh.
                    if !points.is_empty() {
                        out.extend(self.touch(time_ns, points));
                    }
                }
            },
        }
        out
    }

    /// Pixels per second over the recent trail; a finger that stopped before lifting has none.
    fn velocity(&self, now: u64) -> (f32, f32) {
        let recent: Vec<_> = self.trail.iter().filter(|(t, _, _)| now.saturating_sub(*t) <= VELOCITY_NS).collect();
        let (Some(a), Some(b)) = (recent.first(), recent.last()) else { return (0.0, 0.0) };
        let dt = (b.0 - a.0) as f32 / 1e9;
        if recent.len() < 2 || dt <= 0.0 {
            return (0.0, 0.0);
        }
        ((b.1 - a.1) / dt, (b.2 - a.2) / dt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Vec<input::Point> {
        vec![input::Point { id: 7, x, y, pressure: 1.0 }]
    }
    const MS: u64 = 1_000_000;

    #[test]
    fn a_short_still_press_is_a_tap() {
        let mut r = Recogniser::new(10.0);
        assert_eq!(r.touch(0, &at(100.0, 200.0)), vec![Gesture::Down { x: 100.0, y: 200.0 }]);
        assert!(r.touch(50 * MS, &at(104.0, 203.0)).is_empty());
        assert_eq!(r.touch(90 * MS, &[]), vec![Gesture::Tap { x: 100.0, y: 200.0 }]);
        // Held too long: no tap.
        r.touch(1000 * MS, &at(10.0, 10.0));
        assert_eq!(r.touch(1700 * MS, &[]), vec![Gesture::Cancel]);
    }

    #[test]
    fn moving_past_the_slop_drags_and_lifting_gives_the_velocity() {
        let mut r = Recogniser::new(10.0);
        r.touch(0, &at(0.0, 0.0));
        // 1000 px/s to the right, sampled every 8 ms.
        let mut g = vec![];
        for i in 1..=20u64 {
            g.extend(r.touch(i * 8 * MS, &at(i as f32 * 8.0, 0.0)));
        }
        assert!(matches!(g[0], Gesture::Drag { phase: Phase::Start, .. }));
        let Gesture::Drag { phase: Phase::Move, dx, vx, .. } = g[g.len() - 1] else { panic!("{g:?}") };
        assert_eq!(dx, 160.0);
        assert!((vx - 1000.0).abs() < 1.0, "{vx}");
        let end = r.touch(168 * MS, &[]);
        let [Gesture::Drag { phase: Phase::End, dx, vx, vy, .. }] = end[..] else { panic!("{end:?}") };
        assert_eq!(dx, 160.0);
        assert!(vx > 800.0 && vy == 0.0);
    }

    #[test]
    fn a_finger_that_stops_before_lifting_has_no_velocity() {
        let mut r = Recogniser::new(10.0);
        r.touch(0, &at(0.0, 0.0));
        r.touch(10 * MS, &at(50.0, 0.0));
        r.touch(300 * MS, &at(50.0, 0.0));
        let end = r.touch(310 * MS, &[]);
        let [Gesture::Drag { phase: Phase::End, vx, .. }] = end[..] else { panic!("{end:?}") };
        assert_eq!(vx, 0.0);
    }
}
