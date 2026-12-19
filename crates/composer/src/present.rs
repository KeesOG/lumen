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
    pub presents: u64,
    /// Frames presented without a validate round trip.
    pub skipped_validate: u64,
    /// Frames the composer composed itself (CLIENT).
    pub client_frames: u64,
}

impl Presenter {
    pub fn new(comp: Arc<Composer>, w: u32, h: u32) -> Result<Presenter, String> {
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
            presents: 0,
            skipped_validate: 0,
            client_frames: 0,
        })
    }

    /// Show `buf` once `acquire` (a GPU fence, taken; -1: ready now) signals. Waits for the frame before to be on
    /// the glass (one frame in flight: the display paces the caller). Returns when the buffer shown before is free:
    /// its release fence (ours; -1: free now).
    ///
    /// The first frame after a pause (the frame before long on the glass) is waited for itself: otherwise the next
    /// frame would start at once, mid-period, and its GPU work would queue straight behind this one's, two frames
    /// of work in less than two periods. Waiting puts the next frame's start on a vsync, as in a steady stream.
    pub fn present(&mut self, buf: &Buffer, acquire: i32) -> Result<i32, String> {
        let paused = lsys::fence_wait(self.on_glass, 0);
        lsys::fence_wait(self.on_glass, 50);
        lsys::close_fd(std::mem::replace(&mut self.on_glass, -1));
        let r = self.submit(buf, acquire);
        lsys::close_fd(acquire);
        let (present, release) = r?;
        if paused {
            lsys::fence_wait(present, 50);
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
