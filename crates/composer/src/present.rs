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
    /// How long after the composer's vsync time a frame is on the glass (ns, under a period): measured from
    /// each present fence. The two need not be in step (on the reference phone they are not).
    phase_ns: Option<u64>,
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
            phase_ns: None,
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

    /// Nanoseconds to the next vsync on the glass: the composer's next vsync time, moved by how far the glass
    /// was seen to run behind it (where present fences told; else the composer's time as it is). None before the
    /// composer reported a vsync.
    pub fn to_next_vsync(&self) -> Option<u64> {
        let to = to_next_vsync(crate::vsync(), lsys::monotonic_ns(), self.period_ns)?;
        Some(on_glass(to, self.phase_ns, self.period_ns))
    }

    /// How long after the composer's vsync time frames reach the glass (ns), where it was measured.
    pub fn phase_ns(&self) -> Option<u64> {
        self.phase_ns
    }

    /// Show `buf` once `acquire` (a GPU fence, taken; -1: ready now) signals. Waits for the frame before to be on
    /// the glass (one frame in flight: the display paces the caller). Returns when the buffer shown before is free:
    /// its release fence (ours; -1: free now).
    ///
    /// The first frame after a pause (the frame before long on the glass) waits for nothing and returns at once:
    /// the next frame is drawn while this one is on its way, and waits here for it to be on the glass, so it is
    /// handed to the GPU at the start of a period as every frame of a stream is. (Waiting for the next vsync
    /// first, as before, handed the second frame over 5 to 6 ms into its period: one whose GPU part takes 11 ms
    /// then missed its vsync, at the start of every pull of the glass panel on the cheapest phone. Waiting for
    /// the first frame itself, before that, took 1.5 to 2 periods.)
    pub fn present(&mut self, buf: &Buffer, acquire: i32) -> Result<i32, String> {
        lsys::fence_wait(self.on_glass, 50);
        if let Some(at) = lsys::fence_signalled_ns(self.on_glass) {
            self.glass = Some((self.sent_at, at));
            self.phase_ns = phase(crate::vsync(), at, self.period_ns).or(self.phase_ns);
        }
        lsys::close_fd(std::mem::replace(&mut self.on_glass, -1));
        self.sent_at = lsys::monotonic_ns();
        let r = self.submit(buf, acquire);
        lsys::close_fd(acquire);
        let (present, release) = r?;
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

/// How long after a composer vsync the glass showed a frame: `glass` (a present fence's time) against the
/// composer's (vsyncs seen, last vsync time), under a period. None before the first vsync.
fn phase((seen, last): (u64, i64), glass: u64, period_ns: u64) -> Option<u64> {
    let last = u64::try_from(last).ok().filter(|&l| l > 0)?;
    if seen == 0 || period_ns == 0 {
        return None;
    }
    // The fence may be older than the newest vsync: the distance either way, as a place in the period.
    Some(if glass >= last { (glass - last) % period_ns } else { (period_ns - (last - glass) % period_ns) % period_ns })
}

/// `to_vsync` (to the composer's next vsync) as the time to the next vsync on the glass, which runs `phase_ns`
/// behind the composer's: more than 0, at most a period.
fn on_glass(to_vsync: u64, phase_ns: Option<u64>, period_ns: u64) -> u64 {
    let Some(phase) = phase_ns.filter(|_| period_ns > 0) else { return to_vsync };
    match to_vsync.saturating_add(phase) % period_ns {
        0 => period_ns,
        t => t,
    }
}

#[cfg(test)]
mod pause_tests {
    use super::{on_glass, phase, to_next_vsync};

    #[test]
    fn the_glass_runs_a_measured_step_behind_the_composers_vsync() {
        let p = 16_666_667;
        // A frame on the glass 6 ms after a vsync, whichever of the two times is newer.
        assert_eq!(phase((9, 100_000_000), 100_000_000 + 6_000_000, p), Some(6_000_000));
        assert_eq!(phase((9, 100_000_000 + 2 * p as i64), 100_000_000 + 6_000_000, p), Some(6_000_000));
        assert_eq!(phase((9, 100_000_000), 100_000_000 + 5 * p, p), Some(0));
        assert_eq!(phase((0, 0), 5, p), None);
        assert_eq!(phase((9, 100), 5, 0), None);
        // 4 ms to the composer's vsync, the glass 6 ms behind it: 10 ms; 12 ms to it: the glass's comes first.
        assert_eq!(on_glass(4_000_000, Some(6_000_000), p), 10_000_000);
        assert_eq!(on_glass(12_000_000, Some(6_000_000), p), 18_000_000 - p);
        assert_eq!(on_glass(p - 6_000_000, Some(6_000_000), p), p, "never 0: the next one");
        assert_eq!(on_glass(4_000_000, None, p), 4_000_000, "not measured: the composer's time");
    }

    #[test]
    fn the_next_vsync_is_counted_on_from_the_last_one_seen() {
        let p = 16_666_667;
        assert_eq!(to_next_vsync((5, 1_000), 1_000 + 4_000_000, p), Some(p - 4_000_000));
        assert_eq!(to_next_vsync((5, 1_000), 1_000 + 3 * p + 1, p), Some(p - 1), "vsyncs not reported still count");
        assert_eq!(to_next_vsync((0, 0), 5_000, p), None, "no vsync seen yet");
        assert_eq!(to_next_vsync((5, 9_000), 5_000, p), None, "a time from the future is not taken");
        assert_eq!(to_next_vsync((5, -3), 5_000, p), None);
        assert_eq!(to_next_vsync((5, 1_000), 5_000, 0), None);
    }
}
