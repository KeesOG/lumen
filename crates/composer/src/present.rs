//! Showing buffers: one full-screen DEVICE layer that the display engine scans out directly. Per frame one batch
//! (the layer's buffer, its damage, PRESENT_OR_VALIDATE); a second one only when the composer validated instead,
//! and if it moved the layer to CLIENT composition, the same buffer goes in as the client target.
use crate::Buffer;
use crate::client::{Composer, Output};
use crate::commands::{BLEND_NONE, Batch, COMPOSITION_CLIENT, COMPOSITION_DEVICE, Reply, SlotBuffer};
use std::ffi::c_void;
use std::sync::Arc;

/// Buffer slots per layer and for the client target (triple buffering).
const SLOTS: usize = 3;

/// Which slot holds which buffer: a buffer's handle crosses binder once, then the slot is named.
#[derive(Default)]
struct Slots(Vec<*const c_void>);

impl Slots {
    /// The buffer's slot, and whether it is new there (its handle must be sent).
    fn of(&mut self, h: *const c_void) -> (u32, bool) {
        if let Some(i) = self.0.iter().position(|&x| x == h) {
            return (i as u32, false);
        }
        if self.0.len() == SLOTS {
            self.0.clear();
        }
        self.0.push(h);
        (self.0.len() as u32 - 1, true)
    }
}

pub struct Presenter {
    comp: Arc<Composer>,
    layer: u64,
    full: [i32; 4],
    layer_slots: Slots,
    target_slots: Slots,
    /// The last frame's present fence: signals when it is on the glass.
    on_glass: i32,
    /// When [`Presenter::present`] last saw `on_glass` signal by waiting for it itself (monotonic ns).
    waited_at: Option<u64>,
    /// The display's refresh period (ns), as the composer reports it.
    period_ns: u64,
    /// When the frame in `on_glass` was sent, and the last frame seen on the glass: (sent, on the glass), ns.
    sent_at: u64,
    glass: Option<(u64, u64)>,
    pub presents: u64,
    /// Frames presented without a validate round trip.
    pub skipped_validate: u64,
    /// Frames the composer composed itself (CLIENT).
    pub client_frames: u64,
}

impl Presenter {
    /// `period_ns`: the display's refresh period, as the composer reports it.
    pub fn new(comp: Arc<Composer>, w: u32, h: u32, period_ns: u64) -> Result<Presenter, String> {
        comp.set_client_target_slots(SLOTS as u32)?;
        let layer = comp.create_layer(SLOTS as u32)?;
        let full = [0, 0, w as i32, h as i32];
        let mut b = Batch::default();
        b.layer(layer);
        b.composition(COMPOSITION_DEVICE);
        b.blend(BLEND_NONE);
        b.frame(full);
        b.crop([0.0, 0.0, w as f32, h as f32]);
        b.visible(&[full]);
        b.alpha(1.0);
        b.z(0);
        b.transform(0);
        b.dataspace(0);
        comp.execute(&b)?;
        Ok(Presenter {
            comp,
            layer,
            full,
            layer_slots: Slots::default(),
            target_slots: Slots::default(),
            on_glass: -1,
            waited_at: None,
            period_ns,
            sent_at: 0,
            glass: None,
            presents: 0,
            skipped_validate: 0,
            client_frames: 0,
        })
    }

    /// The display's refresh period (ns), as the composer reports it (0: unknown).
    pub fn period_ns(&self) -> u64 {
        self.period_ns
    }

    /// The frame before the last one sent, once per frame: when it was sent and when it was on the glass (the
    /// kernel's time of its present fence; monotonic ns). None where that was not seen.
    pub fn glass(&mut self) -> Option<(u64, u64)> {
        self.glass.take()
    }

    /// Nanoseconds to the next vsync; None before the composer reported one.
    pub fn to_next_vsync(&self) -> Option<u64> {
        to_next_vsync(crate::vsync(), lsys::monotonic_ns(), self.period_ns)
    }

    /// Show `buf` once `acquire` (a GPU fence, taken; -1: ready now) signals. Waits for the frame before to be on
    /// the glass (one frame in flight: the display paces the caller). Returns when the buffer shown before is free:
    /// its release fence (ours; -1: free now).
    ///
    /// After the first frame after a pause (the frame before long on the glass) the caller waits for the next
    /// vsync: otherwise the next frame would start at once, mid-period, its input a fraction of a period after this
    /// one's (an uneven step), and its GPU work straight behind this one's. Waiting puts the next frame's start on a
    /// vsync, as in a steady stream, and that frame waits for this one on the glass as every frame does. (Waiting
    /// for this frame itself to be on the glass, as before, took 1.5–2 periods: a whole frame lost at every touch.)
    /// With no vsync seen yet it waits for the frame itself.
    /// A frame before that this waited for itself is on the glass by then: that is a pause only when the caller
    /// has been away longer than a period since (else every frame after one pause would wait for itself, and the
    /// stream would run at half the display's rate where the glass shows a frame two periods after it is sent).
    pub fn present(&mut self, buf: &Buffer, acquire: i32) -> Result<i32, String> {
        let shown = lsys::fence_wait(self.on_glass, 0);
        let paused = shown && is_pause(self.waited_at, lsys::monotonic_ns(), self.period_ns);
        lsys::fence_wait(self.on_glass, 50);
        if let Some(at) = lsys::fence_signalled_ns(self.on_glass) {
            self.glass = Some((self.sent_at, at));
        }
        lsys::close_fd(std::mem::replace(&mut self.on_glass, -1));
        self.sent_at = lsys::monotonic_ns();
        let r = self.submit(buf, acquire);
        lsys::close_fd(acquire);
        let (present, release) = r?;
        self.waited_at = None;
        if paused {
            match self.to_next_vsync() {
                // poll, not a sleep call: what the callers' system call filters let through (rounded up: the
                // next frame starts within a millisecond after the vsync, never before it).
                Some(ns) => {
                    let _ = lsys::poll(&mut [], ns.div_ceil(1_000_000).min(100) as i32);
                }
                None => {
                    lsys::fence_wait(present, 50);
                }
            }
            self.waited_at = Some(lsys::monotonic_ns());
        }
        self.on_glass = present;
        self.presents += 1;
        // No release fence (a client-composed frame): the buffer before is free once this one is on the glass.
        Ok(if release < 0 { lsys::dup_fd(present) } else { release })
    }

    /// (present fence, release fence of our layer's previous buffer).
    fn submit(&mut self, buf: &Buffer, acquire: i32) -> Result<(i32, i32), String> {
        let native = buf.native();
        let (slot, new) = self.layer_slots.of(buf.handle);
        let mut b = Batch::default();
        b.layer(self.layer);
        b.layer_buffer(slot, if new { SlotBuffer::Send(&native) } else { SlotBuffer::Cached }, acquire);
        b.damage(&[self.full]);
        b.present_or_validate();
        let mut out = self.comp.execute(&b)?;
        if out.replies.contains(&Reply::PresentOrValidate(1)) {
            self.skipped_validate += 1;
            return Ok(self.fences(&mut out));
        }
        // Validated: accept its changes and present. A layer moved to CLIENT is shown from the client target.
        let client = out.replies.iter().any(|r| match r {
            Reply::Changed(v) => v.iter().any(|&(l, t)| l == self.layer && t == COMPOSITION_CLIENT),
            _ => false,
        });
        let mut b = Batch::default();
        if client {
            self.client_frames += 1;
            let (slot, new) = self.target_slots.of(buf.handle);
            b.client_target(slot, if new { SlotBuffer::Send(&native) } else { SlotBuffer::Cached }, acquire, 0);
        }
        b.accept();
        b.present();
        let mut out = self.comp.execute(&b)?;
        Ok(self.fences(&mut out))
    }

    fn fences(&self, out: &mut Output) -> (i32, i32) {
        let mut present = None;
        let mut release = None;
        for r in &out.replies {
            match r {
                Reply::PresentFence(i) => present = Some(*i),
                Reply::ReleaseFences(v) => release = v.iter().find(|(l, _)| *l == self.layer).map(|&(_, i)| i),
                _ => {}
            }
        }
        (present.map_or(-1, |i| out.fence(i)), release.map_or(-1, |i| out.fence(i)))
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        lsys::close_fd(self.on_glass);
    }
}

/// Nanoseconds from `now` to the next vsync, from the composer's (vsyncs seen, last vsync time) and the period;
/// None before the first vsync. The last vsync's time comes from the composer: only a time in the past counts.
fn to_next_vsync((seen, last): (u64, i64), now: u64, period_ns: u64) -> Option<u64> {
    let last = u64::try_from(last).ok().filter(|&l| l > 0 && l <= now)?;
    if seen == 0 || period_ns == 0 {
        return None;
    }
    Some(period_ns - (now - last) % period_ns)
}

/// Whether a frame before that is already on the glass marks a pause: always, unless [`Presenter::present`] waited
/// for it itself at `waited_at` and the caller came back within a period (`now`, `period_ns`; all ns).
fn is_pause(waited_at: Option<u64>, now: u64, period_ns: u64) -> bool {
    waited_at.is_none_or(|t| now.saturating_sub(t) > period_ns)
}

#[cfg(test)]
mod pause_tests {
    use super::{is_pause, to_next_vsync};

    #[test]
    fn the_wait_after_a_pause_ends_at_the_next_vsync() {
        let p = 16_666_667;
        assert_eq!(to_next_vsync((5, 1_000), 1_000 + 4_000_000, p), Some(p - 4_000_000));
        assert_eq!(to_next_vsync((5, 1_000), 1_000 + 3 * p + 1, p), Some(p - 1), "vsyncs not reported still count");
        assert_eq!(to_next_vsync((0, 0), 5_000, p), None, "no vsync seen yet");
        assert_eq!(to_next_vsync((5, 9_000), 5_000, p), None, "a time from the future is not taken");
        assert_eq!(to_next_vsync((5, -3), 5_000, p), None);
        assert_eq!(to_next_vsync((5, 1_000), 5_000, 0), None);
    }

    #[test]
    fn a_frame_the_presenter_waited_for_is_no_pause_when_the_next_comes_within_a_period() {
        let p = 16_666_667;
        assert!(is_pause(None, 1_000, p), "on the glass without our wait: the caller was away");
        assert!(!is_pause(Some(1_000), 1_000 + 3_000_000, p), "the next frame of a stream: no wait for itself");
        assert!(is_pause(Some(1_000), 1_000 + 2 * p, p), "away longer than a period: a pause again");
    }
}
