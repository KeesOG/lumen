//! A finger's reported path, evened out where the panel made it uneven (D27, D137). Cheap touch controllers hold
//! back a slowly moving finger: they report it creeping one pixel per report, then catch up in one or two jumps
//! of 5 to 12 pixels, several times a second. Followed as reported, a slow scroll moves in fits.
//!
//! Each axis of each finger is followed at the speed of its last tenth of a second (a line through the samples),
//! a little behind the reports: as far as those samples stray from their line (nothing on a panel that reports
//! evenly, where this changes nothing), never more than [`BAND`], and never past the newest report on the side
//! the finger moves to, so nothing overshoots a finger that stops. A fast finger is followed as reported; a
//! distance behind that is no longer allowed closes over a few frames, not in one step.

use crate::decode::Point;
use std::collections::VecDeque;

/// How far behind the reports a position may be, in display units: the largest catch-up jump seen.
const BAND: f32 = 8.0;
/// The speed (units per second) up to which a finger is evened out fully, and from which not at all.
const SLOW: f32 = 350.0;
const FAST: f32 = 700.0;
/// The stretch of samples the speed is taken from, and how much of it must be there before anything is evened
/// out (a finger that goes down and off at once is followed as reported).
const WINDOW_NS: u64 = 100_000_000;
const FULL_NS: u64 = 75_000_000;
/// A distance behind that is no longer allowed falls by e in this time.
const CLOSE_S: f32 = 0.05;
/// Samples kept per finger (100 ms at 240 Hz and some spare) and fingers followed.
const SAMPLES: usize = 32;
const FINGERS: usize = 10;

#[derive(Default, Clone, Copy)]
struct Axis {
    /// Where the finger is taken to be, and how far that was from the report after the last sample.
    at: f32,
    behind: f32,
}

#[derive(Default)]
struct Finger {
    id: u32,
    /// (time, x, y) as reported, newest last.
    seen: VecDeque<(u64, f32, f32)>,
    x: Axis,
    y: Axis,
}

/// Evens out the fingers' paths. `unit`: display pixels per unit (the limits are sizes a finger feels).
pub struct Steady {
    unit: f32,
    fingers: Vec<Finger>,
}

impl Default for Steady {
    fn default() -> Steady {
        Steady { unit: 1.0, fingers: vec![] }
    }
}

impl Steady {
    pub fn set_unit(&mut self, unit: f32) {
        if unit.is_finite() && unit > 0.0 {
            self.unit = unit;
        }
    }

    /// The fingers changed: they start where they are reported.
    pub fn start(&mut self, time_ns: u64, points: &[Point]) {
        self.fingers.clear();
        for p in points.iter().take(FINGERS) {
            let mut f = Finger {
                id: p.id,
                x: Axis { at: p.x, behind: 0.0 },
                y: Axis { at: p.y, behind: 0.0 },
                ..Finger::default()
            };
            f.seen.push_back((time_ns, p.x, p.y));
            self.fingers.push(f);
        }
    }

    /// A move of the same fingers: `points` as reported become the points to show.
    pub fn feed(&mut self, time_ns: u64, points: &mut [Point]) {
        let unit = self.unit;
        for p in points.iter_mut() {
            let Some(f) = self.fingers.iter_mut().find(|f| f.id == p.id) else { continue };
            let Some(&(before, ..)) = f.seen.back() else { continue };
            // Times that do not move on (or a position that is no number) say nothing: as reported.
            if time_ns <= before || !p.x.is_finite() || !p.y.is_finite() {
                continue;
            }
            f.seen.push_back((time_ns, p.x, p.y));
            while f.seen.len() > SAMPLES || f.seen.front().is_some_and(|s| time_ns - s.0 > WINDOW_NS) {
                f.seen.pop_front();
            }
            let dt = (time_ns - before) as f32 / 1e9;
            let full = f.seen.front().is_some_and(|s| time_ns - s.0 >= FULL_NS) && f.seen.len() >= 3;
            let (lx, ly) =
                if full { (line(&f.seen, time_ns, |s| s.1), line(&f.seen, time_ns, |s| s.2)) } else { (None, None) };
            p.x = follow(&mut f.x, p.x, lx, dt, unit);
            p.y = follow(&mut f.y, p.y, ly, dt, unit);
        }
    }
}

/// The straight line through the samples' `axis` values over time: its slope (pixels per second) and how far
/// the samples stray from it (the largest above plus the largest below). None when they give no line.
fn line(seen: &VecDeque<(u64, f32, f32)>, now: u64, axis: impl Fn(&(u64, f32, f32)) -> f32) -> Option<(f32, f32)> {
    let n = seen.len() as f32;
    // Seconds before now: small numbers, whatever the clock reads.
    let secs = |s: &(u64, f32, f32)| -(now.saturating_sub(s.0) as f32) / 1e9;
    let (mt, mz) = seen.iter().fold((0.0, 0.0), |m, s| (m.0 + secs(s) / n, m.1 + axis(s) / n));
    let (num, den) = seen.iter().fold((0.0, 0.0), |a, s| {
        let t = secs(s) - mt;
        (a.0 + t * (axis(s) - mz), a.1 + t * t)
    });
    if den <= 0.0 {
        return None;
    }
    let slope = num / den;
    let (lo, hi) = seen.iter().fold((0.0f32, 0.0f32), |r, s| {
        let off = axis(s) - (mz + slope * (secs(s) - mt));
        (r.0.min(off), r.1.max(off))
    });
    (slope.is_finite() && (hi - lo).is_finite()).then_some((slope, hi - lo))
}

/// One axis after a report at `z`, `dt` seconds after the last: `line` as [`line`] gives it.
fn follow(a: &mut Axis, z: f32, line: Option<(f32, f32)>, dt: f32, unit: f32) -> f32 {
    let (speed, band) = match line {
        Some((slope, stray)) => {
            let k = ((slope.abs() / unit - SLOW) / (FAST - SLOW)).clamp(0.0, 1.0);
            (slope, stray.min(BAND * unit) * (1.0 - k * k * (3.0 - 2.0 * k)))
        }
        None => (0.0, 0.0),
    };
    let mut at = a.at + speed * dt;
    // Never past the report on the side the finger moves to.
    if speed > 0.0 {
        at = at.min(z);
    } else if speed < 0.0 {
        at = at.max(z);
    }
    // Behind by the band at most; what it was behind before closes, it does not jump.
    let room = band.max(a.behind * (-dt / CLOSE_S).exp());
    at = at.clamp(z - room, z + room);
    *a = Axis { at, behind: (z - at).abs() };
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// A finger's y by report, 8.35 ms apart, fed through; what comes out.
    fn run(steps: &[f32], unit: f32) -> (Vec<f32>, Vec<f32>) {
        let mut s = Steady::default();
        s.set_unit(unit);
        let pt = |y: f32| Point { id: 7, x: 100.0, y, pressure: 1.0 };
        let (mut y, mut t) = (500.0, 1_000 * MS);
        s.start(t, &[pt(y)]);
        let (mut raw, mut out) = (vec![y], vec![y]);
        for d in steps {
            y += d;
            t += 8_350_000;
            let mut p = [pt(y)];
            s.feed(t, &mut p);
            assert_eq!(p[0].x, 100.0, "an axis that does not move stays");
            raw.push(y);
            out.push(p[0].y);
        }
        (raw, out)
    }

    /// How uneven a path is: the mean change of its step from one report to the next.
    fn uneven(path: &[f32]) -> f32 {
        let steps: Vec<f32> = path.windows(2).map(|w| w[1] - w[0]).collect();
        let n = steps.len().saturating_sub(1).max(1) as f32;
        steps.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f32>() / n
    }

    /// A slow scroll as the reference phone's panel reported it (2026-12-21, a finger moving evenly): it creeps
    /// a pixel per report, then catches up in two jumps.
    const CREEP: [f32; 12] = [1.0, 1.0, 1.0, 1.0, 6.0, 10.0, 1.0, 1.0, 1.0, 1.0, 5.0, 9.0];

    #[test]
    fn a_slow_finger_the_panel_reports_in_fits_moves_evenly() {
        let steps: Vec<f32> = CREEP.iter().cycle().take(120).copied().collect();
        let (raw, out) = run(&steps, 2.0);
        // Once the first tenth of a second is seen: under a third as uneven, never more than the band behind,
        // never ahead of the report.
        let (r, o) = (uneven(&raw[20..]), uneven(&out[20..]));
        assert!(o < r / 3.0, "{o} of {r}");
        for (z, at) in raw.iter().zip(&out) {
            assert!(*at <= *z + 0.001 && z - at <= BAND * 2.0 + 0.001, "{at} for {z}");
        }
    }

    /// A real slow scroll down and back, as the reference phone's panel reported it (2026-12-21): the steps in
    /// pixels from one report to the next.
    #[rustfmt::skip]
    const RECORDED: [f32; 200] = [
        0.0, 1.0, 2.0, 6.0, 11.0, 8.0, 9.0, 6.0, 6.0, 1.0, 1.0, 1.0, 1.0, 5.0, 10.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        6.0, 10.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 2.0, 6.0,
        10.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 6.0, 11.0, 1.0, 1.0,
        1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 2.0, 6.0, 10.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        2.0, 1.0, 1.0, 1.0, 1.0, 5.0, 10.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 5.0, 10.0, 1.0, 1.0, 1.0, 1.0,
        7.0, 12.0, 1.0, 1.0, 5.0, 9.0, 1.0, 1.0, 5.0, 10.0, 1.0, 1.0, 6.0, 11.0, 1.0, 1.0, 7.0, 12.0, 1.0, 1.0, 7.0,
        13.0, 8.0, 8.0, 6.0, 7.0, 1.0, 1.0, 5.0, 9.0, 1.0, 1.0, 6.0, 10.0, 1.0, 1.0, 6.0, 10.0, 1.0, 1.0, 6.0, 10.0,
        1.0, 1.0, 1.0, 1.0, 7.0, 11.0, 1.0, 1.0, 6.0, 10.0, 1.0, 1.0, 1.0, 1.0, 5.0, 10.0, 1.0, 1.0, 5.0, 8.0, 1.0,
        1.0, 5.0, 9.0, 1.0, 1.0, 6.0, 10.0, 1.0, 1.0, 6.0, 11.0, 1.0, 1.0, 5.0, 9.0, 1.0, 1.0, 1.0, 1.0, 5.0, 9.0,
        1.0, 1.0, 5.0, 10.0, 1.0, 6.0, 10.0, 1.0, 1.0, 2.0, 7.0,
    ];

    #[test]
    fn a_recorded_slow_scroll_comes_out_less_than_half_as_uneven() {
        let (raw, out) = run(&RECORDED, 2.0);
        let (r, o) = (uneven(&raw), uneven(&out));
        assert!(o < r / 2.0, "{o} of {r}");
        let behind = raw.iter().zip(&out).map(|(z, at)| (z - at).abs()).fold(0.0f32, f32::max);
        assert!(behind <= BAND * 2.0 + 0.001, "{behind} px behind");
    }

    #[test]
    fn a_finger_reported_evenly_is_followed_as_reported() {
        // Slow and even (a good panel, or the bridge's own swipe): nothing strays from its line.
        let (raw, out) = run(&[1.0; 80], 2.0);
        assert!(raw.iter().zip(&out).all(|(z, at)| (z - at).abs() < 0.01));
        // Fast: as reported whatever its steps (25 to 40 px a report, uneven).
        let fast: Vec<f32> = (0..80).map(|i| 25.0 + (i * 7 % 16) as f32).collect();
        let (raw, out) = run(&fast, 2.0);
        assert!(raw.iter().zip(&out).all(|(z, at)| (z - at).abs() < 0.01));
        // The first reports after it went down: as reported (a tap, a flick).
        let (raw, out) = run(&[1.0, 1.0, 1.0, 17.0, 23.0, 23.0], 2.0);
        assert_eq!(raw, out);
    }

    #[test]
    fn a_finger_that_stops_or_speeds_up_is_met_without_a_jump() {
        // Slow in fits, then it stops: the position comes to the report and stays, never past it.
        let mut steps: Vec<f32> = CREEP.iter().cycle().take(60).copied().collect();
        steps.extend([0.0; 30]);
        let (raw, out) = run(&steps, 2.0);
        assert!((raw[90] - out[90]).abs() < 0.5, "{} for {}", out[90], raw[90]);
        assert!(raw.iter().zip(&out).all(|(z, at)| *at <= *z + 0.001));
        // Slow in fits, then off fast: no step much larger than the report's own (the distance behind closes
        // over several reports).
        let mut steps: Vec<f32> = CREEP.iter().cycle().take(60).copied().collect();
        steps.extend([30.0; 30]);
        let (raw, out) = run(&steps, 2.0);
        let most = out.windows(2).skip(60).map(|w| w[1] - w[0]).fold(0.0f32, f32::max);
        assert!(most < 36.0, "a step of {most}");
        assert!((raw[90] - out[90]).abs() < 1.0, "caught up: {} for {}", out[90], raw[90]);
    }

    #[test]
    fn the_limits_are_sizes_on_the_screen_not_pixels() {
        // The same finger on a screen with twice the pixels reports twice the steps: the same path, twice.
        let steps: Vec<f32> = CREEP.iter().cycle().take(100).copied().collect();
        let twice: Vec<f32> = steps.iter().map(|s| s * 2.0).collect();
        let (_, one) = run(&steps, 1.5);
        let (_, two) = run(&twice, 3.0);
        for (a, b) in one.iter().zip(&two) {
            assert!(((a - 500.0) * 2.0 - (b - 500.0)).abs() < 0.01, "{a} {b}");
        }
    }

    #[test]
    fn broken_reports_change_nothing_and_do_not_stay() {
        let mut s = Steady::default();
        s.set_unit(f32::NAN);
        s.set_unit(0.0);
        let pt = |id, y| Point { id, x: 0.0, y, pressure: 1.0 };
        s.start(100 * MS, &[pt(1, 0.0)]);
        // A finger never seen, a time that runs back, a position that is no number: as reported.
        let mut p = [pt(9, 5.0)];
        s.feed(108 * MS, &mut p);
        assert_eq!(p[0].y, 5.0);
        let mut p = [pt(1, 3.0)];
        s.feed(90 * MS, &mut p);
        assert_eq!(p[0].y, 3.0);
        let mut p = [pt(1, f32::NAN)];
        s.feed(120 * MS, &mut p);
        assert!(p[0].y.is_nan());
        // And the finger goes on from its last good report.
        for i in 0..40u64 {
            let mut p = [pt(1, i as f32)];
            s.feed((130 + 8 * i) * MS, &mut p);
            assert!(p[0].y.is_finite() && (p[0].y - i as f32).abs() <= BAND);
        }
        // More fingers than are followed: the rest as reported.
        let many: Vec<Point> = (0..40).map(|i| pt(i, 0.0)).collect();
        s.start(0, &many);
        assert_eq!(s.fingers.len(), FINGERS);
    }
}
