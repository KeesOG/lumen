//! When to start a frame (task X1): as late as what it costs allows, so it shows the finger where it is, not
//! where it was. A frame started on a vsync and finished in a few milliseconds waits out the rest of the period
//! before it is sent, and what it shows is a period older than it had to be. The pacer starts it later: late
//! enough that the processor's part ends just before the vsync it is sent on, and that the GPU's part ends
//! before the vsync it is shown on. Both parts are measured (the largest of the last frames), never assumed; a
//! frame that came late moves every start earlier at once, and on-time frames move it back slowly.

/// The largest of the last values.
#[derive(Debug, Default, Clone, Copy)]
struct Recent {
    v: [u64; Recent::N],
    at: usize,
}

impl Recent {
    const N: usize = 12;

    fn add(&mut self, x: u64) {
        if let Some(slot) = self.v.get_mut(self.at % Recent::N) {
            *slot = x;
        }
        self.at = self.at.wrapping_add(1);
    }

    fn max(&self) -> u64 {
        self.v.iter().copied().max().unwrap_or(0)
    }
}

/// The processor's part is to end this long before the vsync its frame is sent on.
const SEND_MARGIN_NS: u64 = 2_000_000;
/// The GPU's part is to end this long before the vsync its frame is shown on (the display takes the frame a
/// little before the vsync, and a GPU's time varies).
const SHOW_MARGIN_NS: u64 = 4_000_000;
/// A late frame starts every frame this much earlier…
const LATE_STEP_NS: u64 = 2_000_000;
/// …and each frame on time gives this much of it back (a late frame is paid back over ~7 s of frames).
const BACK_STEP_NS: u64 = 5_000;

#[derive(Debug, Default)]
pub struct Pacer {
    cpu: Recent,
    gpu: Recent,
    gpu_known: bool,
    /// Extra room after late frames.
    room: u64,
    /// Frames still to be measured before any is held ([`Pacer::gesture`]).
    blind: u32,
}

/// Frames at a gesture's start that are measured and not held: the GPU time of a frame is known a frame or two
/// after it, so after these the largest seen is of this gesture's own frames.
const GESTURE_FRAMES: u32 = 4;

impl Pacer {
    /// A frame was drawn: its processor time from its start to the end of the renderer's calls, and the GPU time
    /// of the newest frame seen done (where the kernel tells).
    pub fn frame(&mut self, cpu_ns: u64, gpu_ns: Option<u64>) {
        self.blind = self.blind.saturating_sub(1);
        self.cpu.add(cpu_ns);
        if let Some(g) = gpu_ns {
            self.gpu.add(g);
            self.gpu_known = true;
        }
    }

    /// A frame reached the glass: `late` when it missed the vsync it was sent for.
    pub fn shown(&mut self, late: bool, period_ns: u64) {
        self.room = if late {
            self.room.saturating_add(LATE_STEP_NS).min(period_ns)
        } else {
            self.room.saturating_sub(BACK_STEP_NS)
        };
    }

    /// What the starts are worked out from, for the frame log: the processor's and the GPU's largest recent
    /// times and the room kept after late frames (ms).
    pub fn describe(&self) -> String {
        let ms = |ns: u64| ns.min(1_000_000_000) as f64 / 1e6;
        let gpu = if self.gpu_known { format!("{:.1}", ms(self.gpu.max())) } else { "?".into() };
        format!("cpu {:.1}, gpu {gpu}, room {:.1}", ms(self.cpu.max()), ms(self.room))
    }

    /// Nothing is known about the frames to come (the start, the screen turned on): the next frames start at
    /// once until there are measurements again. Not needed after a mere pause: the first frame after one is
    /// never held (nothing was drawn before it), and if it is a heavy one it counts for those after it.
    pub fn reset(&mut self) {
        (self.cpu, self.gpu, self.gpu_known) = (Recent::default(), Recent::default(), false);
        // As if a frame of a whole period had been seen: no wait until `Recent::N` real ones replaced it.
        self.cpu.add(u64::MAX / 4);
    }

    /// A finger starts to move something: the frames to come are of another kind than those before (a glass
    /// panel pulled down costs the GPU 11 ms where the home at rest cost 5), so what was measured says nothing
    /// about them. The first frames of the gesture start at once and are measured; then frames are held again.
    pub fn gesture(&mut self) {
        (self.cpu, self.gpu, self.gpu_known) = (Recent::default(), Recent::default(), false);
        self.blind = GESTURE_FRAMES;
    }

    /// How long to wait before starting the next frame, `to_vsync_ns` before the vsync it will be sent on (the
    /// frame before it is on the glass then). 0: start now.
    pub fn wait_ns(&self, to_vsync_ns: u64, period_ns: u64) -> u64 {
        if period_ns == 0 || self.blind > 0 {
            return 0;
        }
        // A quarter more than the largest seen: the next frame may be the largest yet.
        let cpu = self.cpu.max().saturating_add(self.cpu.max() / 4);
        // A GPU nobody measures is taken to need most of a period.
        let gpu = if self.gpu_known { self.gpu.max() } else { period_ns / 4 * 3 };
        // Sent on the vsync, with the processor's part done before it…
        let for_send = to_vsync_ns.saturating_sub(cpu.saturating_add(SEND_MARGIN_NS).saturating_add(self.room));
        // …and shown on the one after, with the GPU's part done before that.
        let both = cpu.saturating_add(gpu).saturating_add(SHOW_MARGIN_NS).saturating_add(self.room);
        let for_show = to_vsync_ns.saturating_add(period_ns).saturating_sub(both);
        for_send.min(for_show)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const P: u64 = 16_666_667;

    #[test]
    fn a_light_frame_starts_just_before_its_vsync() {
        let mut p = Pacer::default();
        for _ in 0..20 {
            p.frame(2 * MS, Some(5 * MS));
        }
        // 2 ms of processor (taken as 2.5) and 2 ms spare before the vsync: started 4.5 ms before it.
        assert_eq!(p.wait_ns(16 * MS, P), 16 * MS - 4 * MS - MS / 2);
        // Already closer to the vsync than that: at once.
        assert_eq!(p.wait_ns(3 * MS, P), 0);
    }

    #[test]
    fn a_heavy_gpu_frame_starts_earlier_and_a_full_one_at_once() {
        let mut p = Pacer::default();
        for _ in 0..20 {
            p.frame(4 * MS, Some(15 * MS));
        }
        // The GPU needs 15 ms before the vsync after the next (4 ms spare), the processor 5 before that:
        // 16 + 16.7 - (5 + 15 + 4) = 8.7 ms from now (for the send alone it could be 9).
        assert_eq!(p.wait_ns(16 * MS, P), 16 * MS + P - 24 * MS);
        for _ in 0..20 {
            p.frame(8 * MS, Some(20 * MS));
        }
        assert_eq!(p.wait_ns(16 * MS, P), 0, "more than fits: no wait at all");
    }

    #[test]
    fn one_heavy_frame_counts_for_the_frames_after_it() {
        let mut p = Pacer::default();
        for _ in 0..20 {
            p.frame(MS, Some(2 * MS));
        }
        let light = p.wait_ns(16 * MS, P);
        p.frame(10 * MS, Some(2 * MS));
        assert!(p.wait_ns(16 * MS, P) < light - 8 * MS, "the page that painted may paint again");
        for _ in 0..Recent::N {
            p.frame(MS, Some(2 * MS));
        }
        assert_eq!(p.wait_ns(16 * MS, P), light);
    }

    #[test]
    fn a_late_frame_makes_room_and_frames_on_time_take_it_back_slowly() {
        let mut p = Pacer::default();
        for _ in 0..20 {
            p.frame(2 * MS, Some(5 * MS));
        }
        let before = p.wait_ns(16 * MS, P);
        p.shown(true, P);
        assert_eq!(p.wait_ns(16 * MS, P), before - 2 * MS);
        for _ in 0..200 {
            p.shown(false, P);
        }
        assert_eq!(p.wait_ns(16 * MS, P), before - MS);
        // Late for ever: the room stops at a period (no wait is left long before).
        for _ in 0..100 {
            p.shown(true, P);
        }
        assert_eq!(p.wait_ns(16 * MS, P), 0);
    }

    #[test]
    fn a_gesture_starts_unheld_and_is_held_by_its_own_frames() {
        let mut p = Pacer::default();
        for _ in 0..20 {
            p.frame(MS, Some(3 * MS));
        }
        let light = p.wait_ns(16 * MS, P);
        assert!(light > 10 * MS);
        p.gesture();
        for _ in 0..GESTURE_FRAMES {
            assert_eq!(p.wait_ns(16 * MS, P), 0, "not held while its first frames are measured");
            p.frame(3 * MS, Some(12 * MS));
        }
        // By this gesture's frames, not the light ones before it: 3.75 ms of processor and 2 spare before the
        // vsync (the GPU's 12 ms fit the period after it).
        assert_eq!(p.wait_ns(16 * MS, P), 16 * MS - 5 * MS - 3 * MS / 4);
    }

    #[test]
    fn nothing_measured_means_no_wait() {
        let mut p = Pacer::default();
        p.reset();
        assert_eq!(p.wait_ns(16 * MS, P), 0);
        for _ in 0..Recent::N - 2 {
            p.frame(MS, None);
        }
        assert_eq!(p.wait_ns(16 * MS, P), 0, "still within the frames after a pause");
        p.frame(MS, None);
        p.frame(MS, None);
        // An unmeasured GPU is given three quarters of a period.
        assert!(p.wait_ns(16 * MS, P) > 0);
        assert_eq!(p.wait_ns(0, 0), 0);
    }
}
