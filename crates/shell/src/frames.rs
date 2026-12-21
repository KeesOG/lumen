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
    /// The frame the longest gap came before (a pause inside a run: nothing to show for a while).
    gap_at: u32,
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
    /// When the frame before the last reached the glass, and how long the glass showed each frame.
    glass_before: Option<u64>,
    glass_gap: Part,
    /// The last frames (gap, held, processor, present wait, GPU; ns), and those up to the run's first late one.
    recent: [[u64; 5]; KEPT],
    first_late: Option<(u32, [[u64; 5]; KEPT])>,
    /// Passes in which something changed but not on screen, so none was drawn ([`Run::still`]); and whether the
    /// last pass was one.
    still: u32,
    after_still: bool,
    /// The frame before the last came after such a pass: the glass's times, which are those of the frame
    /// before, say so one frame later.
    before_after_still: bool,
}

/// Frames kept up to the first late one: it and those before it (a frame is late for what came before it).
const KEPT: usize = 4;

/// Runs shorter than this say nothing (a clock tick, one sky step).
const WORTH: u32 = 8;

impl Run {
    /// A pass changed nothing on screen and drew no frame: the frame after it is not late (none was due).
    pub fn still(&mut self) {
        if self.frames > 0 {
            self.still += 1;
            self.after_still = true;
        }
    }

    /// A frame was drawn. `period`: the display's (ns; 0 unknown: a frame is late past 20 ms).
    pub fn frame(&mut self, f: Frame, period: u64) {
        let mut gap = 0;
        let mut late = false;
        if self.frames == 0 {
            self.first = f.shown;
        } else {
            gap = f.shown.saturating_sub(self.last);
            if gap > self.gap.max {
                self.gap_at = self.frames;
            }
            self.gap.add(gap);
            let limit = if period > 0 { period + period / 2 } else { 20_000_000 };
            late = gap > limit && !self.after_still;
            self.late += u32::from(late);
        }
        let gap_late = late;
        // Where the display tells when frames reached the glass, that decides: a frame is late when the glass
        // showed the one before it for more than a period (two frames sent within one period, as after a pause,
        // leave a long gap between sends and none on the glass).
        if let Some((_, on)) = f.glass.filter(|_| self.frames > 0) {
            let shown_for = self.glass_before.map(|b| on.saturating_sub(b));
            if let Some(g) = shown_for {
                self.glass_gap.add(g);
            }
            late = shown_for.is_some_and(|g| g > period.saturating_add(period / 2)) && !self.before_after_still;
            self.late = self.late.saturating_sub(u32::from(gap_late)).saturating_add(u32::from(late));
            self.glass_before = Some(on);
        }
        self.before_after_still = std::mem::take(&mut self.after_still);
        self.recent.rotate_left(1);
        if let Some(slot) = self.recent.last_mut() {
            *slot = [gap, f.held, f.toolkit.saturating_add(f.draw), f.present, f.gpu.unwrap_or(0)];
        }
        if late && self.first_late.is_none() {
            self.first_late = Some((self.frames, self.recent));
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
            // The first late frame and the three before it: gap, held, processor, present wait, GPU (ms).
            let late = r.first_late.map_or(String::new(), |(at, frames)| {
                let each: Vec<String> = frames
                    .iter()
                    .map(|f| f.map(|v| format!("{:.1}", v as f64 / 1e6)).join(" "))
                    .collect();
                format!("; frames up to the first late one (number {at}; gap held cpu present gpu): {}", each.join(" | "))
            });
            // A pause inside the run (frames drawn before and after it, none meanwhile): where it was.
            let pause = if r.gap.max > 40_000_000 { format!(" (before frame {})", r.gap_at) } else { String::new() };
            // Passes that drew nothing because the picture stayed as it was.
            let still = if r.still > 0 { format!(", {} still", r.still) } else { String::new() };
            format!(
                "frames   {} in {ms:.0} ms, {} late{still}; ms mean/max: gap {}{pause}, held {}, toolkit {}, draw {}, present {}, gpu {}; \
                 touch to frame sent: first {first}, then {}; sent to glass {}, on the glass for {}, touch to glass {}; \
                 {} painted{late}",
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
                r.glass_gap.show(),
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
        assert!(line.contains("number 5; gap held cpu present gpu): 16.7 0.0 3.0 0.0 0.0 | "), "{line}");
        assert!(line.ends_with("| 33.3 0.0 3.0 0.0 0.0"), "{line}");
        // The same run, but the pass before frame 5 changed nothing on screen: no frame was due, none is late.
        let mut r = Run::default();
        for i in 0..10u64 {
            if i == 5 {
                r.still();
            }
            let shown = 1_000_000_000 + i * p + if i >= 5 { p } else { 0 };
            r.frame(Frame { shown, ..Frame::default() }, p);
        }
        let line = r.end().expect("a line");
        assert!(line.contains("10 in 167 ms, 0 late, 1 still;"), "{line}");
        // With the glass's own times: frames 1 and 2 sent within one period and frame 3 held up behind them are
        // on the glass a period apart each, none late; frame 7 is on the glass two periods after frame 6.
        let mut sent = 1_000_000_000u64;
        let mut glass = vec![];
        for i in 0..10u64 {
            sent += match i {
                2 => 5_000_000,
                3 => 2 * p - 5_000_000,
                _ => p,
            };
            let on = 1_000_000_000 + (i + 2) * p + if i >= 7 { p } else { 0 };
            // Each frame reports the one before it.
            r.frame(Frame { shown: sent, glass: glass.last().copied(), ..Frame::default() }, p);
            glass.push((sent, on));
        }
        let line = r.end().expect("ten frames");
        assert!(line.contains("10 in 150 ms, 1 late"), "{line}");
        assert!(line.contains("on the glass for 18.8/33.3"), "{line}");
        assert!(line.contains("number 8;"), "the frame that reports frame 7's time on the glass: {line}");
        // The same, but the pass before frame 7 changed nothing on screen: its two periods on the glass, told by
        // frame 8, are not a late frame.
        let (mut sent, mut glass) = (1_000_000_000u64, vec![]);
        for i in 0..10u64 {
            sent += p;
            if i == 7 {
                r.still();
            }
            let on = 1_000_000_000 + (i + 2) * p + if i >= 7 { p } else { 0 };
            r.frame(Frame { shown: sent, glass: glass.last().copied(), ..Frame::default() }, p);
            glass.push((sent, on));
        }
        let line = r.end().expect("ten frames");
        assert!(line.contains("0 late, 1 still;"), "{line}");
        // A short run says nothing, and the run before left nothing behind.
        r.frame(Frame::default(), p);
        assert!(r.end().is_none());
    }
}
