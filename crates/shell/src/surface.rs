//! An app's own surfaces (D65, D66): pixels the app draws with the CPU into two buffers per node, shown by the shell
//! as that node's texture. The app presents a buffer; the next screen frame shows it; after that frame the shell
//! releases the other buffer, which is the app's cue to draw its next frame (one frame per screen frame, never more).
//!
//! Buffers are dma-bufs the shell's GPU reads as they are (D66) where an allocator and the driver's import allow,
//! else sealed shared memory whose frames are copied into a texture (D65). Neither can shrink or grow under us. A
//! dma-buf goes back to the app only with a fence: the GPU may still be reading it for frames already sent.

use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::rc::Rc;

/// Pixels a surface may have each way, and in all (a 4K frame: 32 MiB per buffer).
pub const MAX_SIDE: u32 = 4096;
pub const MAX_PIXELS: u64 = 8_388_608;
/// Surfaces one app may have at a time.
pub const MAX_SURFACES: usize = 4;

/// A dma-buf imported into the shell's GL context (made by the caller, which owns the context).
pub struct Imported {
    pub dma: dmabuf::Buffer,
    pub image: gles::Image,
    /// Bytes from one row to the next.
    pub pitch: u32,
    /// Where the image goes when the buffer is gone.
    pub graveyard: Graveyard,
}

/// GL images of buffers no frame uses any more, for the owner of the GL context to let go after its next frame. It
/// outlives any one app's surfaces (their buffers may drop after the app is gone): the shell keeps it.
#[derive(Clone, Default)]
pub struct Graveyard(Rc<RefCell<Vec<gles::Image>>>);

impl Graveyard {
    /// The images to let go now.
    pub fn take(&self) -> Vec<gles::Image> {
        std::mem::take(&mut *self.0.borrow_mut())
    }
}

/// One buffer, as the shell holds it.
pub struct Buffer {
    kind: Kind,
}

enum Kind {
    /// Sealed shared memory, mapped here: frames are copied to a texture.
    Shared(lsys::Mapping),
    /// A dma-buf the GPU reads as it is (the image is taken out when the buffer drops).
    Gpu { dma: dmabuf::Buffer, image: Option<gles::Image>, width: u32, graveyard: Graveyard },
}

impl Buffer {
    /// The dma-buf, if this is one: its CPU cache syncs go around the app's writes.
    fn dma(&self) -> Option<&dmabuf::Buffer> {
        match &self.kind {
            Kind::Gpu { dma, .. } => Some(dma),
            Kind::Shared(_) => None,
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        if let Kind::Gpu { image, graveyard, .. } = &mut self.kind
            && let Some(i) = image.take()
        {
            graveyard.0.borrow_mut().push(i);
        }
    }
}

impl std::fmt::Debug for Buffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            Kind::Shared(m) => write!(f, "Buffer(shared, {} bytes)", m.len()),
            Kind::Gpu { dma, width, .. } => write!(f, "Buffer(dma-buf, {} bytes, {width} px wide)", dma.len),
        }
    }
}

// SAFETY: shared memory: the mapping is `len` bytes of sealed memory (it cannot shrink), mapped until the Buffer
// drops. A dma-buf: no bytes; its texture is the shell's GL context's and is only let go (through the graveyard,
// by the context's owner) after the Buffer drops.
unsafe impl render::PixelMemory for Buffer {
    fn bytes(&self) -> (*const u8, usize) {
        match &self.kind {
            Kind::Shared(m) => (m.as_ptr().cast_const(), m.len()),
            Kind::Gpu { .. } => (std::ptr::NonNull::<u8>::dangling().as_ptr().cast_const(), 0),
        }
    }
    fn texture(&self) -> Option<(u32, u32)> {
        match &self.kind {
            // The image's texture is as wide as the image (its pitch is only how the memory is laid out).
            Kind::Gpu { image: Some(i), width, .. } => Some((i.tex, *width)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holder {
    /// The app's to draw into.
    App,
    /// Presented, not on screen yet.
    Queued,
    /// What the screen shows (read again whenever the layer repaints).
    Shown,
}

struct Surface {
    width: u32,
    height: u32,
    bufs: [Rc<Buffer>; 2],
    holder: [Holder; 2],
}

/// A running app's surfaces, by node.
#[derive(Default)]
pub struct Surfaces {
    map: HashMap<u32, Surface>,
    frame: u64,
}

/// What [`Surfaces::make`] hands the app.
pub struct Made {
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub first: OwnedFd,
    pub second: OwnedFd,
}

/// A buffer given back to the app: node, buffer, and whether the GPU read it as it is (it needs a fence).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release {
    pub id: u32,
    pub buffer: u8,
    pub gpu: bool,
}

/// Checks a Surface request's size: `None` for 0 x 0 (no surface).
pub fn size(width: u32, height: u32) -> Result<Option<(u32, u32)>, String> {
    match (width, height) {
        (0, 0) => Ok(None),
        (w, h)
            if (1..=MAX_SIDE).contains(&w)
                && (1..=MAX_SIDE).contains(&h)
                && u64::from(w) * u64::from(h) <= MAX_PIXELS =>
        {
            Ok(Some((w, h)))
        }
        (w, h) => Err(format!("surface {w} x {h} is out of range")),
    }
}

impl Surfaces {
    /// Makes node `id`'s buffers for a size [`size`] allowed (`None`: drops them). `import` makes a dma-buf the GPU
    /// reads as it is, for a width and height, or None (then both are shared memory).
    pub fn make(
        &mut self,
        id: u32,
        size: Option<(u32, u32)>,
        import: &mut dyn FnMut(u32, u32) -> Option<Imported>,
    ) -> Result<Option<Made>, String> {
        self.map.remove(&id);
        let Some((width, height)) = size else { return Ok(None) };
        if self.map.len() >= MAX_SURFACES {
            return Err(format!("more than {MAX_SURFACES} surfaces"));
        }
        let gpu = |i: Imported| -> std::io::Result<(OwnedFd, Rc<Buffer>, u32)> {
            let fd = OwnedFd::from(i.dma.file.try_clone()?);
            i.dma.begin_write()?;
            let kind = Kind::Gpu { dma: i.dma, image: Some(i.image), width, graveyard: i.graveyard };
            Ok((fd, Rc::new(Buffer { kind }), i.pitch))
        };
        let both = match (import(width, height), import(width, height)) {
            (Some(a), Some(b)) => match (gpu(a), gpu(b)) {
                (Ok(a), Ok(b)) if a.2 == b.2 => Some((a, b)),
                _ => None, // (dropped buffers bury their images)
            },
            _ => None,
        };
        let ((first, a, pitch), (second, b, _)) = match both {
            Some(x) => x,
            None => {
                let len = u64::from(width) * u64::from(height) * 4;
                let one = || -> std::io::Result<(OwnedFd, Rc<Buffer>, u32)> {
                    let fd = lsys::sealed_memory("lumen-surface", len)?;
                    let m = lsys::Mapping::shared(fd.as_raw_fd(), len as usize)?;
                    Ok((fd, Rc::new(Buffer { kind: Kind::Shared(m) }), width * 4))
                };
                one().and_then(|x| Ok((x, one()?))).map_err(|e| format!("surface: {e}"))?
            }
        };
        self.map.insert(id, Surface { width, height, bufs: [a, b], holder: [Holder::App; 2] });
        Ok(Some(Made { width, height, pitch, first, second }))
    }

    /// Whether node `id`'s buffers are read by the GPU as they are (D66).
    pub fn zero_copy(&self, id: u32) -> bool {
        self.map.get(&id).is_some_and(|s| s.bufs[0].dma().is_some())
    }

    /// Node `id`'s first buffer as it is before the app draws (transparent): shown from the start, so the layer
    /// exists (and is painted ahead with its window) before the first frame comes.
    pub fn blank(&mut self, id: u32) -> Option<render::Pixels> {
        let s = self.map.get(&id)?;
        self.frame += 1;
        let memory: Rc<dyn render::PixelMemory> = s.bufs[0].clone();
        Some(render::Pixels { width: s.width, height: s.height, frame: self.frame, memory })
    }

    /// Drops the surfaces of nodes `alive` says are gone.
    pub fn keep(&mut self, alive: impl Fn(u32) -> bool) {
        self.map.retain(|id, _| alive(*id));
    }

    /// The app presents `buffer` of node `id`: the pixels to show from the next screen frame.
    pub fn present(&mut self, id: u32, buffer: u8) -> Result<render::Pixels, String> {
        let s = self.map.get_mut(&id).ok_or_else(|| format!("node {id} has no surface"))?;
        let b = usize::from(buffer);
        if s.holder.get(b) != Some(&Holder::App) {
            return Err(format!("presented buffer {buffer} of node {id}, which it does not hold"));
        }
        // What the CPU wrote reaches memory before the GPU reads it.
        if let Some(d) = s.bufs[b].dma() {
            d.end_write().map_err(|e| format!("surface sync: {e}"))?;
        }
        // A frame still queued is passed over: the newer one shows; it is released after the next screen frame.
        for h in &mut s.holder {
            if *h == Holder::Queued {
                *h = Holder::App;
            }
        }
        s.holder[b] = Holder::Queued;
        self.frame += 1;
        let memory: Rc<dyn render::PixelMemory> = s.bufs[b].clone();
        Ok(render::Pixels { width: s.width, height: s.height, frame: self.frame, memory })
    }

    /// A screen frame was drawn: the queued buffers of surfaces `shown` says it showed are on screen now. Returns
    /// the buffers to release: for each surface that showed a new frame, its other buffer (in node order).
    pub fn drawn(&mut self, shown: impl Fn(u32) -> bool) -> Vec<Release> {
        let mut out = vec![];
        for (id, s) in self.map.iter_mut().filter(|(id, _)| shown(**id)) {
            let Some(b) = s.holder.iter().position(|h| *h == Holder::Queued) else { continue };
            let other = 1 - b;
            s.holder[b] = Holder::Shown;
            s.holder[other] = Holder::App;
            let dma = s.bufs[other].dma();
            if let Some(d) = dma {
                // Before the app writes again (a failure leaves only stale cache lines: a torn frame of its own).
                let _ = d.begin_write();
            }
            let gpu = dma.is_some();
            out.push(Release { id: *id, buffer: other as u8, gpu });
        }
        out.sort_unstable();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: u32, _: u32) -> Option<Imported> {
        None
    }

    fn r(id: u32, buffer: u8) -> Release {
        Release { id, buffer, gpu: false }
    }

    #[test]
    fn sizes_are_bounded() {
        assert_eq!(size(0, 0), Ok(None));
        assert_eq!(size(1080, 1920), Ok(Some((1080, 1920))));
        assert!(size(0, 10).is_err());
        assert!(size(4097, 1).is_err());
        assert!(size(4096, 4096).is_err(), "over the pixel budget");
        assert!(size(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn one_frame_per_screen_frame_and_no_buffer_presented_twice() {
        let mut s = Surfaces::default();
        let m = s.make(7, Some((4, 2)), &mut none).unwrap().unwrap();
        assert_eq!((m.width, m.height, m.pitch), (4, 2, 16));
        assert!(!s.zero_copy(7), "no import: shared memory");
        assert!(s.present(8, 0).is_err(), "no surface");
        assert!(s.present(7, 2).is_err(), "no buffer 2");
        let p = s.present(7, 0).unwrap();
        assert_eq!(p.frame_bytes(), Some(32));
        assert!(s.present(7, 0).is_err(), "buffer 0 is the system's now");
        // The first frame shows 0 and hands back 1 (already the app's): the cue to draw.
        assert_eq!(s.drawn(|_| true), vec![r(7, 1)]);
        assert_eq!(s.drawn(|_| true), vec![], "nothing new, no cue");
        s.present(7, 1).unwrap();
        assert!(s.present(7, 0).is_err(), "0 is on screen");
        assert_eq!(s.drawn(|_| true), vec![r(7, 0)]);
        // Two presents before a screen frame: the newer shows, the older is the app's again after it.
        s.present(7, 0).unwrap();
        assert_eq!(s.drawn(|_| true), vec![r(7, 1)]);
        s.present(7, 1).unwrap();
        assert_eq!(s.drawn(|_| false), vec![], "held: not shown, not released");
        assert_eq!(s.drawn(|_| true), vec![r(7, 0)]);
        s.present(7, 0).unwrap();
        s.make(7, None, &mut none).unwrap();
        assert_eq!(s.drawn(|_| true), vec![], "dropped");
    }

    #[test]
    fn an_app_gets_a_bounded_number_of_surfaces() {
        let mut s = Surfaces::default();
        for id in 1..=MAX_SURFACES as u32 {
            s.make(id, Some((2, 2)), &mut none).unwrap();
        }
        assert!(s.make(99, Some((2, 2)), &mut none).is_err());
        s.make(1, Some((3, 3)), &mut none).unwrap();
        s.keep(|id| id != 2);
        s.make(99, Some((2, 2)), &mut none).unwrap();
    }
}
