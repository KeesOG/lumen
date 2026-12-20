//! Springs (D32): every animated value is a damped spring toward its target, solved exactly (not stepped), so
//! motion is the same at any frame rate and a frame that comes late lands where it should.

/// How a value moves to a new target: `response` is the period of the undamped spring in seconds (how quick),
/// `damping` its damping ratio (1: no overshoot, below 1: a little bounce). `response` 0 jumps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub response: f32,
    pub damping: f32,
}

impl Spring {
    /// No animation: values jump to their target (a finger dragging something).
    pub const NONE: Spring = Spring { response: 0.0, damping: 1.0 };
    /// The Beautiful mode default (D6): quick, with a hint of overshoot.
    pub const SMOOTH: Spring = Spring { response: 0.38, damping: 0.86 };
    /// The Minimal mode default (D23): short and plain.
    pub const QUICK: Spring = Spring { response: 0.16, damping: 1.0 };
}

impl From<style::Spring> for Spring {
    /// A spring token of the system style (D110).
    fn from(s: style::Spring) -> Spring {
        Spring { response: s.response, damping: s.damping }
    }
}

/// One animated value.
#[derive(Clone, Copy, Debug)]
pub struct Value {
    target: f64,
    /// Offset from the target and velocity at `t0` (seconds).
    x0: f64,
    v0: f64,
    t0: f64,
    spring: Spring,
}

/// Closer than this to rest (in the value's units, per second for velocity) counts as settled, and a settled value
/// is exactly its target (so what rests is placed exactly: a window at rest hides what is under it, D30). Small enough
/// that the last step cannot be seen: a thousandth of a pixel, of full opacity, or of a scale (under a pixel on a
/// full-screen window).
const REST: f64 = 0.001;

impl Value {
    pub fn new(v: f32) -> Value {
        Value { target: v as f64, x0: 0.0, v0: 0.0, t0: 0.0, spring: Spring::NONE }
    }

    pub fn target(&self) -> f32 {
        self.target as f32
    }

    /// Value and velocity at time `t` (seconds); once settled, the target exactly.
    pub fn at(&self, t: f64) -> (f32, f32) {
        let (x, v) = self.offset(t);
        if x.abs() < REST && v.abs() < REST * 10.0 {
            return (self.target as f32, 0.0);
        }
        ((self.target + x) as f32, v as f32)
    }

    fn offset(&self, t: f64) -> (f64, f64) {
        let (x0, v0) = (self.x0, self.v0);
        if x0 == 0.0 && v0 == 0.0 {
            return (0.0, 0.0);
        }
        if self.spring.response <= 0.0 {
            return (0.0, 0.0);
        }
        let t = (t - self.t0).max(0.0);
        let w = std::f64::consts::TAU / self.spring.response as f64;
        let z = self.spring.damping.max(0.0) as f64;
        if (z - 1.0).abs() < 1e-4 {
            // Critically damped.
            let e = (-w * t).exp();
            let b = v0 + w * x0;
            ((x0 + b * t) * e, (v0 - w * b * t) * e)
        } else if z < 1.0 {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * t).exp();
            let (s, c) = (wd * t).sin_cos();
            let x = e * (x0 * c + (v0 + z * w * x0) / wd * s);
            let v = e * (v0 * c - (z * w * v0 + w * w * x0) / wd * s);
            (x, v)
        } else {
            let q = (z * z - 1.0).sqrt();
            let (r1, r2) = (-w * (z - q), -w * (z + q));
            let c2 = (v0 - r1 * x0) / (r2 - r1);
            let c1 = x0 - c2;
            let (e1, e2) = ((r1 * t).exp(), (r2 * t).exp());
            (c1 * e1 + c2 * e2, r1 * c1 * e1 + r2 * c2 * e2)
        }
    }

    /// Whether it has come to rest at `t`.
    pub fn settled(&self, t: f64) -> bool {
        let (x, v) = self.offset(t);
        x.abs() < REST && v.abs() < REST * 10.0
    }

    /// Moves toward `target` with `spring` from wherever it is at `t`, keeping its velocity.
    pub fn retarget(&mut self, target: f32, spring: Spring, t: f64) {
        let (x, v) = self.offset(t);
        let now = self.target + x;
        self.target = target as f64;
        self.spring = spring;
        self.t0 = t;
        (self.x0, self.v0) = if spring.response <= 0.0 { (0.0, 0.0) } else { (now - self.target, v) };
    }

    /// Gives it a velocity at `t` (a released finger's), keeping its target and spring.
    pub fn kick(&mut self, velocity: f32, t: f64) {
        let (x, _) = self.offset(t);
        if self.spring.response > 0.0 {
            (self.x0, self.v0, self.t0) = (x, velocity as f64, t);
        }
    }

    /// Moves its target and where it is by `d` together: any motion in flight goes on, shifted.
    pub fn shift(&mut self, d: f32) {
        self.target += d as f64;
    }

    /// Jumps to `v` and stays there.
    pub fn set(&mut self, v: f32) {
        (self.target, self.x0, self.v0) = (v as f64, 0.0, 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moving(spring: Spring) -> Value {
        let mut v = Value::new(0.0);
        v.retarget(100.0, spring, 0.0);
        v
    }

    #[test]
    fn springs_start_where_they_were_and_end_at_the_target() {
        for spring in [Spring::SMOOTH, Spring::QUICK, Spring { response: 0.3, damping: 1.6 }] {
            let v = moving(spring);
            assert_eq!(v.at(0.0), (0.0, 0.0));
            assert!(!v.settled(0.05));
            let end = v.at(3.0).0;
            assert!((end - 100.0).abs() < 0.01, "{spring:?} ends at {end}");
            assert!(v.settled(3.0));
        }
    }

    #[test]
    fn velocity_is_the_derivative_of_position() {
        for spring in [Spring::SMOOTH, Spring::QUICK, Spring { response: 0.3, damping: 1.6 }] {
            let mut v = moving(spring);
            v.kick(-800.0, 0.0);
            for i in 1..40 {
                let t = i as f64 * 0.013;
                let h = 1e-5;
                let numeric = (v.at(t + h).0 - v.at(t - h).0) as f64 / (2.0 * h);
                let exact = v.at(t).1 as f64;
                assert!(
                    (numeric - exact).abs() < 0.05 * exact.abs().max(10.0),
                    "{spring:?} t {t}: {numeric} vs {exact}"
                );
            }
        }
    }

    #[test]
    fn critical_damping_never_overshoots_and_lower_damping_does() {
        let crit = moving(Spring::QUICK);
        let bouncy = moving(Spring { response: 0.4, damping: 0.5 });
        let mut over = false;
        for i in 0..300 {
            let t = i as f64 / 120.0;
            assert!(crit.at(t).0 <= 100.0 + 1e-3);
            over |= bouncy.at(t).0 > 100.5;
        }
        assert!(over);
    }

    #[test]
    fn retargeting_keeps_position_and_velocity() {
        let mut v = moving(Spring::SMOOTH);
        let (p, vel) = v.at(0.1);
        v.retarget(-50.0, Spring::SMOOTH, 0.1);
        let (p2, vel2) = v.at(0.1);
        assert!((p - p2).abs() < 1e-3 && (vel - vel2).abs() < 1e-2);
        assert!((v.at(4.0).0 + 50.0).abs() < 0.01);
        // NONE jumps.
        v.retarget(7.0, Spring::NONE, 0.2);
        assert_eq!(v.at(0.2), (7.0, 0.0));
    }

    #[test]
    fn frame_rate_does_not_change_the_path() {
        // Retargeting to the same target at different frame times leaves the curve as it was.
        let a = moving(Spring::SMOOTH);
        let mut b = moving(Spring::SMOOTH);
        for i in 1..20 {
            b.retarget(100.0, Spring::SMOOTH, i as f64 / 90.0);
        }
        for i in 0..60 {
            let t = 0.25 + i as f64 / 60.0;
            assert!((a.at(t).0 - b.at(t).0).abs() < 1e-3);
        }
    }
}
