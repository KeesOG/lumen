//! Touch resampling to the frame time (D27): the panel reports at its own rate (60-240 Hz), not in step with
//! vsync, so a frame drawn from the latest raw sample jitters. Each frame instead asks for the finger position at
//! `frame_time - LATENCY`, interpolated between the two samples around it, or extrapolated a little (at most
//! MAX_PREDICTION) when the newest sample is older than that.

use crate::decode::Point;

/// How far behind the frame time positions are taken: enough that a sample after it usually exists.
pub const LATENCY_NS: u64 = 5_000_000;
/// The longest extrapolation past the newest sample; further out, guesses overshoot.
pub const MAX_PREDICTION_NS: u64 = 8_000_000;

#[derive(Default)]
pub struct Resampler {
    /// The two newest touch frames: (time, points).
    prev: Option<(u64, Vec<Point>)>,
    last: Option<(u64, Vec<Point>)>,
}

impl Resampler {
    pub fn push(&mut self, time_ns: u64, points: Vec<Point>) {
        self.prev = self.last.take();
        self.last = Some((time_ns, points));
    }

    /// Fingers down at `frame_ns - LATENCY_NS`. Fingers that just went down or have one sample keep it as is.
    pub fn sample(&self, frame_ns: u64) -> Vec<Point> {
        let Some((t1, p1)) = &self.last else { return Vec::new() };
        let Some((t0, p0)) = &self.prev else { return p1.clone() };
        let (t0, t1) = (*t0, *t1);
        if t1 <= t0 {
            return p1.clone();
        }
        let target = frame_ns.saturating_sub(LATENCY_NS).min(t1 + MAX_PREDICTION_NS);
        let a = (target as f64 - t0 as f64) / (t1 - t0) as f64;
        p1.iter()
            .map(|q| match p0.iter().find(|o| o.id == q.id) {
                // Only between t0 and later: never pull a finger back before its older sample.
                Some(o) if a >= 0.0 => {
                    let a = a as f32;
                    Point { x: o.x + (q.x - o.x) * a, y: o.y + (q.y - o.y) * a, ..*q }
                }
                _ => *q,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32) -> Vec<Point> {
        vec![Point { id: 1, x, y: 0.0, pressure: 1.0 }]
    }

    #[test]
    fn interpolates_and_caps_prediction() {
        let ms = 1_000_000;
        let mut r = Resampler::default();
        r.push(100 * ms, pt(0.0));
        r.push(108 * ms, pt(80.0));
        // Frame at 109 ms → target 104 ms: halfway.
        assert_eq!(r.sample(109 * ms)[0].x, 40.0);
        // Frame at 113 ms → target 108 ms: the newest sample.
        assert_eq!(r.sample(113 * ms)[0].x, 80.0);
        // Frame far later: extrapolation stops at 108 + 8 ms → 160.
        assert_eq!(r.sample(200 * ms)[0].x, 160.0);
        // A new finger (no older sample) stays where it is.
        r.push(116 * ms, vec![Point { id: 2, x: 5.0, y: 5.0, pressure: 1.0 }]);
        assert_eq!(r.sample(130 * ms)[0].x, 5.0);
    }
}
