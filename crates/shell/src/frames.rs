//! Where frames are late (task X1): one line per run of frames (a gesture, an opening page), with what the mean
//! hides: the worst gap, the late frames, and how long a touch waited for its frame. Fixed memory: a run keeps
//! sums and maxima, never its frames.

/// One drawn frame, times in ns.
#[derive(Debug, Clone, Copy, Default)]
pub struct Frame {
    /// When the frame was sent to the display (the end of `present`).
    pub shown: u64,
    /// The toolkit's part, the renderer's (processor), and the wait in `present`.
    pub toolkit: u64,
    pub draw: u64,
    pub present: u64,
    /// GPU time of the last frame seen done, where the kernel says.
    pub gpu: Option<u64>,
    /// The newest touch event this frame holds (its kernel time), if one came since the frame before.
    pub touch: Option<u64>,
    /// Layers painted into their caches in this frame.
    pub painted: u32,
    /// The frame before this one: when it was sent and when it was on the glass, where the display tells.
    pub glass: Option<(u64, u64)>,
    /// How long the frame was held back before it started (the pacer's wait).
    pub held: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct Part {
    sum: u64,
    max: u64,
    n: u32,
}

impl Part {
    fn add(&mut self, v: u64) {
        self.sum = self.sum.saturating_add(v);
        self.max = self.max.max(v);
        self.n += 1;
    }

    /// "mean/max" in ms.
    fn show(&self) -> String {
        if self.n == 0 {
            return "-".into();
        }
        format!("{:.1}/{:.1}", self.sum as f64 / f64::from(self.n) / 1e6, self.max as f64 / 1e6)
    }
}

/// A run of frames drawn one after another.
#[derive(Debug, Default)]
pub struct Run {
    first: u64,
    last: u64,
    frames: u32,
    late: u32,
    gap: Part,
    held: Part,
    toolkit: Part,
    draw: Part,
    present: Part,
    gpu: Part,
    /// Touch event to its frame sent; the run's first touch apart (the start of a gesture).
    touch: Part,
    first_touch: Option<u64>,
    painted: u32,
    /// A frame sent to on the glass; a touch to the glass (the touch held by the frame before, kept here).
    glass: Part,
    touch_glass: Part,
    touch_before: Option<u64>,
}

/// Runs shorter than this say nothing (a clock tick, one sky step).
const WORTH: u32 = 8;

impl Run {
    /// A frame was drawn. `period`: the display's (ns; 0 unknown: a frame is late past 20 ms).
    pub fn frame(&mut self, f: Frame, period: u64) {
        if self.frames == 0 {
            self.first = f.shown;
        } else {
            let gap = f.shown.saturating_sub(self.last);
            self.gap.add(gap);
            let limit = if period > 0 { period + period / 2 } else { 20_000_000 };
            self.late += u32::from(gap > limit);
        }
        self.last = f.shown;
        self.frames += 1;
        self.held.add(f.held);
        self.toolkit.add(f.toolkit);
        self.draw.add(f.draw);
        self.present.add(f.present);
        if let Some(g) = f.gpu {
            self.gpu.add(g);
        }
        if let Some((sent, on)) = f.glass.filter(|_| self.frames > 1) {
            self.glass.add(on.saturating_sub(sent));
            if let Some(t) = self.touch_before {
                self.touch_glass.add(on.saturating_sub(t));
            }
        }
        self.touch_before = f.touch;
        if let Some(t) = f.touch {
            let wait = f.shown.saturating_sub(t);
            if self.touch.n == 0 && self.first_touch.is_none() {
                self.first_touch = Some(wait);
            } else {
                self.touch.add(wait);
            }
        }
        self.painted += f.painted;
    }

    /// The run ended (nothing moves): its line, when it was long enough to say something. Starts a new run.
    pub fn end(&mut self) -> Option<String> {
        let r = std::mem::take(self);
        (r.frames >= WORTH).then(|| {
            let ms = r.last.saturating_sub(r.first) as f64 / 1e6;
            let first = r.first_touch.map_or("-".into(), |t| format!("{:.1}", t as f64 / 1e6));
            format!(
                "frames   {} in {ms:.0} ms, {} late; ms mean/max: gap {}, held {}, toolkit {}, draw {}, present {}, gpu {}; \
                 touch to frame sent: first {first}, then {}; sent to glass {}, touch to glass {}; {} painted",
                r.frames,
                r.late,
                r.gap.show(),
                r.held.show(),
                r.toolkit.show(),
                r.draw.show(),
                r.present.show(),
                r.gpu.show(),
                r.touch.show(),
                r.glass.show(),
                r.touch_glass.show(),
                r.painted
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_counts_its_late_frames_and_the_wait_of_touches() {
        let mut r = Run::default();
        let p = 16_666_667u64;
        for i in 0..10u64 {
            // Frame 5 comes a period late; every frame holds a touch 5 ms old, the first one 30 ms.
            let shown = 1_000_000_000 + i * p + if i >= 5 { p } else { 0 };
            let touch = Some(shown - if i == 0 { 30_000_000 } else { 5_000_000 });
            r.frame(Frame { shown, toolkit: 1_000_000, draw: 2_000_000, touch, painted: 1, ..Frame::default() }, p);
        }
        let line = r.end().expect("ten frames are worth a line");
        assert!(line.contains("10 in 167 ms, 1 late"), "{line}");
        assert!(line.contains("gap 18.5/33.3"), "{line}");
        assert!(line.contains("first 30.0, then 5.0/5.0"), "{line}");
        assert!(line.contains("gpu -"), "{line}");
        // A short run says nothing, and the run before left nothing behind.
        r.frame(Frame::default(), p);
        assert!(r.end().is_none());
    }
}
