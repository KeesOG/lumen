//! Where a GPU program draws its frames (D17 order, owner choice 2026-12-13): every program asks for a framebuffer
//! object, draws, and presents; which path carries the frame is picked from what the phone answers:
//!
//! 1. **composer**: the vendor's composer HAL scans out buffers of its own allocator the GPU rendered into. Zero
//!    copy, paced by present fences (G1.2 B).
//! 2. **dma-buf**: the GPU renders into a dma-buf, the CPU copies it to fbdev (one frame behind, G1.2 A).
//! 3. **readback**: glReadPixels into fbdev (G1.1), where the kernel or driver refuses dma-bufs.
//!
//! On the host (`memory`) the readback path draws into memory. lumen-init's splash stays on fbdev itself: it runs
//! before the vendor's services and is static.
pub mod pace;

use display::{Display, Memory, Mode, PixelFormat};
use gles::{Context, GLuint, c};

/// Which path to use: the first that works (`Auto`) or only one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Want {
    Auto,
    Composer,
    DmaBuf,
    Readback,
    /// Readback into memory of this size (host, tests).
    Memory(u32, u32),
}

impl Want {
    pub fn parse(s: &str) -> Option<Want> {
        Some(match s {
            "auto" => Want::Auto,
            "composer" => Want::Composer,
            "dmabuf" => Want::DmaBuf,
            "readback" => Want::Readback,
            _ => return None,
        })
    }
}

struct Hal {
    comp: std::sync::Arc<composer::Composer>,
    buffers: composer::Buffers,
    presenter: composer::Presenter,
    bufs: Vec<composer::Buffer>,
    targets: Vec<gles::NativeTarget>,
    /// Per buffer: the fence that signals when the display let go of it (-1: free).
    release: Vec<i32>,
    shown: Option<usize>,
    gpu: GpuClock,
}

/// The GPU's time per frame, from when each frame's done-fence signalled (the kernel's timestamp, D121: the
/// glass tier is picked by measurement, and drivers without timer queries are the cheap GPUs that need it).
/// A frame's GPU time runs from when it was sent, or the frame before it ended if that was later, to its end.
#[derive(Default)]
pub struct GpuClock {
    /// Sent frames not yet seen done: (our copy of the done-fence, when sent).
    waiting: std::collections::VecDeque<(i32, u64)>,
    end: u64,
    last: Option<u64>,
}

impl GpuClock {
    /// A frame was sent at `at` (monotonic ns) with this done-fence (a copy that is now ours; -1: none).
    pub fn sent(&mut self, fence: i32, at: u64) {
        if fence < 0 {
            return;
        }
        if self.waiting.len() >= 3
            && let Some((old, _)) = self.waiting.pop_front()
        {
            lsys::close_fd(old);
        }
        self.waiting.push_back((fence, at));
    }

    /// Reads the done times of the frames that ended (`signalled`: a fence's signal time, None while it has not).
    pub fn poll(&mut self, signalled: impl Fn(i32) -> Option<u64>) {
        while let Some(&(fd, at)) = self.waiting.front() {
            let Some(done) = signalled(fd) else { break };
            self.waiting.pop_front();
            lsys::close_fd(fd);
            self.last = Some(done.saturating_sub(at.max(self.end)));
            self.end = self.end.max(done);
        }
    }

    /// The GPU time of the last frame seen done since the last call (ns).
    pub fn take(&mut self) -> Option<u64> {
        self.last.take()
    }
}

impl Drop for GpuClock {
    fn drop(&mut self) {
        for (fd, _) in self.waiting.drain(..) {
            lsys::close_fd(fd);
        }
    }
}

impl Hal {
    fn next(&self) -> usize {
        self.shown.map_or(0, |s| (s + 1) % self.bufs.len())
    }
}

/// The GPU's render target in a dma-buf the CPU can read.
struct DmaTarget {
    buf: dmabuf::Buffer,
    map: lsys::Mapping,
    pitch: usize,
    fbo: GLuint,
    fence: gles::GLsync,
}

enum Path {
    Composer(Box<Hal>),
    /// Two targets: the GPU renders frame N into one while the CPU copies frame N-1 out of the other.
    DmaBuf {
        disp: Box<dyn Display>,
        targets: Vec<DmaTarget>,
        n: usize,
    },
    Readback {
        disp: Box<dyn Display>,
        fbo: GLuint,
        cpu: Vec<u8>,
    },
}

/// The screen of one GPU program.
pub struct Screen {
    path: Path,
    pub mode: Mode,
    /// What carries the frames, for logs.
    pub what: String,
    /// Pixels per inch across as the display reports it (composer DPI attribute, fbdev physical size); None when
    /// it reports none (the caller picks a density).
    pub dpi: Option<f32>,
    /// Frames presented so far.
    frames: u64,
    /// Per target buffer: the frame number it last carried (0 = none yet).
    carried: Vec<u64>,
}

/// DRM_FORMAT_ABGR8888: bytes R, G, B, A in memory.
const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");

impl Screen {
    /// The first path that works, in D17 order (or only `want`). Every refusal is kept so the log says why.
    pub fn open(ctx: &Context, want: Want) -> Result<Screen, String> {
        let mut why = vec![];
        if let Want::Memory(w, h) = want {
            return Self::readback(ctx, Box::new(Memory::new(w, h)));
        }
        if matches!(want, Want::Auto | Want::Composer) {
            match Self::composer(ctx) {
                Ok(s) => return Ok(s),
                Err(e) if want == Want::Composer => return Err(format!("composer: {e}")),
                Err(e) => why.push(format!("composer: {e}")),
            }
        }
        let disp = display::open().map_err(|e| format!("{}; {e}", why.join("; ")))?;
        if matches!(want, Want::Auto | Want::DmaBuf) {
            match dma_targets(ctx, &disp.mode(), 2) {
                Ok((targets, what)) => {
                    let mode = disp.mode();
                    let dpi = disp.dpi();
                    let what = format!("{} + dma-buf ×2 ({what}), CPU copy", disp.name());
                    return Ok(Screen {
                        path: Path::DmaBuf { disp, targets, n: 0 },
                        mode,
                        what,
                        dpi,
                        frames: 0,
                        carried: vec![],
                    }
                    .note(&why));
                }
                Err(e) if want == Want::DmaBuf => return Err(format!("dma-buf: {e}")),
                Err(e) => why.push(format!("dma-buf: {e}")),
            }
        }
        Ok(Self::readback(ctx, disp)?.note(&why))
    }

    fn note(mut self, why: &[String]) -> Screen {
        if !why.is_empty() {
            self.what += &format!(" (not: {})", why.join("; "));
        }
        self
    }

    fn composer(ctx: &Context) -> Result<Screen, String> {
        let buffers = composer::Buffers::open()?;
        let comp = std::sync::Arc::new(composer::Composer::open()?);
        let m = comp.mode()?;
        comp.set_power(true)?;
        comp.set_vsync(true)?;
        let presenter =
            composer::Presenter::new(comp.clone(), m.width, m.height, u64::try_from(m.vsync_ns).unwrap_or(0))?;
        let (mut bufs, mut targets) = (vec![], vec![]);
        for _ in 0..3 {
            let b = buffers.alloc(m.width, m.height, composer::RGBA_8888, composer::USAGE_SCANOUT_RENDER)?;
            targets.push(ctx.native_buffer_target(b.handle, (b.width, b.height), b.stride, b.format, b.usage)?);
            bufs.push(b);
        }
        let mode = Mode {
            width: m.width,
            height: m.height,
            stride: bufs[0].stride as usize * 4,
            format: PixelFormat::RGBA,
            buffers: 3,
        };
        let what = format!(
            "composer {}x{} @ {:.2} ms, 3 buffers (stride {} px), zero copy; {}, {}",
            m.width,
            m.height,
            m.vsync_ns as f64 / 1e6,
            bufs[0].stride,
            comp.interface(),
            buffers.describe()
        );
        let hal = Hal {
            comp,
            buffers,
            presenter,
            bufs,
            targets,
            release: vec![-1; 3],
            shown: None,
            gpu: GpuClock::default(),
        };
        let dpi = display::plausible_dpi(m.dpi_x);
        Ok(Screen { path: Path::Composer(Box::new(hal)), mode, what, dpi, frames: 0, carried: vec![] })
    }

    fn readback(ctx: &Context, disp: Box<dyn Display>) -> Result<Screen, String> {
        let mode = disp.mode();
        let gl = &ctx.gl;
        let (mut tex, mut fbo) = (0, 0);
        // SAFETY: GL calls on the current context.
        unsafe {
            (gl.glGenTextures)(1, &mut tex);
            (gl.glBindTexture)(c::TEXTURE_2D, tex);
            (gl.glTexStorage2D)(c::TEXTURE_2D, 1, c::RGBA8, mode.width as i32, mode.height as i32);
            (gl.glGenFramebuffers)(1, &mut fbo);
            (gl.glBindFramebuffer)(c::FRAMEBUFFER, fbo);
            (gl.glFramebufferTexture2D)(c::FRAMEBUFFER, c::COLOR_ATTACHMENT0, c::TEXTURE_2D, tex, 0);
            if (gl.glCheckFramebufferStatus)(c::FRAMEBUFFER) != c::FRAMEBUFFER_COMPLETE {
                return Err("framebuffer incomplete".into());
            }
        }
        let what = format!("{} + readback (glReadPixels)", disp.name());
        let cpu = vec![0; mode.width as usize * mode.height as usize * 4];
        let dpi = disp.dpi();
        Ok(Screen { path: Path::Readback { disp, fbo, cpu }, mode, what, dpi, frames: 0, carried: vec![] })
    }

    /// True when the frame's bytes must be B, G, R, A (the shaders swap channels themselves; never the CPU).
    /// Which target buffer the next frame goes into.
    fn index(&self) -> usize {
        match &self.path {
            Path::Composer(h) => h.next(),
            Path::DmaBuf { n, .. } => *n % 2,
            Path::Readback { .. } => 0,
        }
    }

    /// How many frames old the content of the next target is, as EGL_EXT_buffer_age counts: 1 = the frame just
    /// presented, 2 = the one before, 0 = undefined (draw everything). For partial redraws.
    pub fn age(&self) -> u32 {
        let at = self.carried.get(self.index()).copied().unwrap_or(0);
        if at == 0 { 0 } else { (self.frames + 1 - at) as u32 }
    }

    pub fn bgr(&self) -> bool {
        self.mode.format.is_bgr()
    }

    /// The framebuffer to draw the next frame into (bound on return). On the composer path this waits until the
    /// display let go of that buffer.
    pub fn target(&mut self, ctx: &Context) -> GLuint {
        let fbo = match &mut self.path {
            Path::Composer(h) => {
                let i = h.next();
                lsys::fence_wait(h.release[i], 100);
                lsys::close_fd(std::mem::replace(&mut h.release[i], -1));
                h.targets[i].fbo
            }
            Path::DmaBuf { targets, n, .. } => targets[*n % 2].fbo,
            Path::Readback { fbo, .. } => *fbo,
        };
        // SAFETY: a framebuffer of this context.
        unsafe { (ctx.gl.glBindFramebuffer)(c::FRAMEBUFFER, fbo) };
        fbo
    }

    /// Show what was drawn into [`Screen::target`] (dma-buf: the frame before is shown, this one is in flight).
    pub fn present(&mut self, ctx: &Context) -> Result<(), String> {
        let i = self.index();
        self.frames += 1;
        if self.carried.len() <= i {
            self.carried.resize(i + 1, 0);
        }
        self.carried[i] = self.frames;
        let gl = &ctx.gl;
        match &mut self.path {
            Path::Composer(h) => {
                // The GPU's done-fence goes to the composer: no CPU wait for the draw.
                let fence = ctx.fence_fd();
                if fence < 0 {
                    // SAFETY: plain GL call.
                    unsafe { (gl.glFinish)() };
                }
                h.gpu.poll(lsys::fence_signalled_ns);
                h.gpu.sent(lsys::dup_fd(fence), lsys::monotonic_ns());
                let i = h.next();
                let release = h.presenter.present(&h.bufs[i], fence)?;
                match h.shown {
                    Some(prev) => lsys::close_fd(std::mem::replace(&mut h.release[prev], release)),
                    None => lsys::close_fd(release),
                }
                h.shown = Some(i);
            }
            Path::DmaBuf { disp, targets, n } => {
                let mode = self.mode;
                // SAFETY: GL sync objects of this context.
                let have = unsafe {
                    targets[*n % 2].fence = (gl.glFenceSync)(c::SYNC_GPU_COMMANDS_COMPLETE, 0);
                    (gl.glFlush)();
                    let prev = &mut targets[(*n + 1) % 2];
                    if prev.fence.is_null() {
                        false
                    } else {
                        (gl.glClientWaitSync)(prev.fence, c::SYNC_FLUSH_COMMANDS_BIT, u64::MAX);
                        (gl.glDeleteSync)(prev.fence);
                        prev.fence = std::ptr::null_mut();
                        true
                    }
                };
                if have {
                    let d = &mut targets[(*n + 1) % 2];
                    d.buf.begin_read().map_err(|e| format!("dma-buf sync: {e}"))?;
                    copy_rows(d.map.as_mut_slice(), d.pitch, disp.back(), &mode);
                    d.buf.end_read().map_err(|e| format!("dma-buf sync: {e}"))?;
                    disp.present().map_err(|e| format!("present: {e}"))?;
                }
                *n += 1;
            }
            Path::Readback { disp, cpu, .. } => {
                let (w, h) = (self.mode.width as i32, self.mode.height as i32);
                // SAFETY: `cpu` holds w*h*4 bytes.
                unsafe { (gl.glReadPixels)(0, 0, w, h, c::RGBA, c::UNSIGNED_BYTE, cpu.as_mut_ptr().cast()) };
                let mode = self.mode;
                copy_rows(cpu, w as usize * 4, disp.back(), &mode);
                disp.present().map_err(|e| format!("present: {e}"))?;
            }
        }
        Ok(())
    }

    /// The last frame shown, as RGBA rows `width * 4` bytes long (channels as drawn: swap if [`Screen::bgr`]).
    /// Turns the panel on or off (D70): the composer's power mode, or the display's blanking. Frames are not
    /// presented while it is off; after turning it on the caller presents a new one.
    pub fn set_power(&mut self, on: bool) -> Result<(), String> {
        match &mut self.path {
            Path::Composer(h) => {
                if !on {
                    h.comp.set_vsync(false)?;
                }
                h.comp.set_power(on)?;
                if on {
                    h.comp.set_vsync(true)?;
                }
                Ok(())
            }
            Path::DmaBuf { disp, .. } | Path::Readback { disp, .. } => disp.set_power(on).map_err(|e| e.to_string()),
        }
    }

    pub fn shot(&mut self) -> Result<Vec<u8>, String> {
        let (w, h) = (self.mode.width as usize, self.mode.height as usize);
        let (src, pitch) = match &mut self.path {
            Path::Composer(hal) => {
                let b = &hal.bufs[hal.shown.unwrap_or(0)];
                (hal.buffers.read(b)?, b.stride as usize * 4)
            }
            Path::DmaBuf { targets, n, .. } => {
                let d = &mut targets[(*n + 1) % 2];
                (d.map.as_mut_slice().to_vec(), d.pitch)
            }
            Path::Readback { cpu, .. } => (cpu.clone(), w * 4),
        };
        Ok((0..h).flat_map(|y| src[y * pitch..][..w * 4].iter().copied()).collect())
    }

    /// How long until the display's next vsync (ns), where the screen can tell (the composer path, from its vsync
    /// times); None elsewhere. A caller with no new picture waits this long in place of a frame to pace it.
    pub fn to_next_vsync(&self) -> Option<u64> {
        let Path::Composer(h) = &self.path else { return None };
        h.presenter.to_next_vsync()
    }

    /// How long after the composer's vsync time frames reach the glass (ns), where it was measured.
    pub fn phase_ns(&self) -> Option<u64> {
        let Path::Composer(h) = &self.path else { return None };
        h.presenter.phase_ns()
    }

    /// The display's refresh period (ns), where the screen can tell.
    pub fn period_ns(&self) -> Option<u64> {
        match &self.path {
            Path::Composer(h) => Some(h.presenter.period_ns()).filter(|p| *p > 0),
            _ => None,
        }
    }

    /// The GPU time of the last frame seen done (ns), once per frame; None where the kernel cannot say.
    pub fn gpu_ns(&mut self) -> Option<u64> {
        match &mut self.path {
            Path::Composer(h) => h.gpu.take(),
            _ => None,
        }
    }

    /// The frame sent before the last one, once per frame: (sent, on the glass), monotonic ns; None where the
    /// display does not tell (only the composer path does).
    pub fn glass_ns(&mut self) -> Option<(u64, u64)> {
        match &mut self.path {
            Path::Composer(h) => h.presenter.glass(),
            _ => None,
        }
    }

    /// Composer counters: (presents, without validate, composed by the composer, vsyncs); None on other paths.
    pub fn composer_counts(&self) -> Option<(u64, u64, u64, u64)> {
        match &self.path {
            Path::Composer(h) => {
                let p = &h.presenter;
                Some((p.presents, p.skipped_validate, p.client_frames, composer::vsync().0))
            }
            _ => None,
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if let Path::Composer(h) = &self.path {
            let _ = h.comp.set_vsync(false);
            h.release.iter().for_each(|&f| lsys::close_fd(f));
        }
    }
}

/// `src` rows (`pitch` bytes apart) into the display's back buffer: one memcpy when the pitches match.
fn copy_rows(src: &[u8], pitch: usize, back: &mut [u8], mode: &Mode) {
    let (row, h) = (mode.width as usize * 4, mode.height as usize);
    if pitch == mode.stride {
        let n = mode.stride * h;
        back[..n].copy_from_slice(&src[..n]);
    } else {
        for y in 0..h {
            back[y * mode.stride..][..row].copy_from_slice(&src[y * pitch..][..row]);
        }
    }
}

/// `count` render targets from the first allocator + pitch the GPU accepts. Pitch: the display's own first (one
/// memcpy per frame), then the row rounded up to 64 bytes.
fn dma_targets(ctx: &Context, mode: &Mode, count: usize) -> Result<(Vec<DmaTarget>, String), String> {
    let (w, h) = (mode.width, mode.height);
    let mut pitches = vec![mode.stride, (w as usize * 4).next_multiple_of(64)];
    pitches.dedup();
    let mut why = Vec::new();
    for a in dmabuf::candidates() {
        for &pitch in &pitches {
            let target = |buf: dmabuf::Buffer| -> Result<DmaTarget, String> {
                use std::os::fd::AsRawFd;
                let tex = ctx.dmabuf_texture(buf.file.as_raw_fd(), w, h, pitch as u32, DRM_FORMAT_ABGR8888)?;
                let gl = &ctx.gl;
                let mut fbo = 0;
                // SAFETY: GL calls on the current context; `tex` was just created.
                let ok = unsafe {
                    (gl.glGenFramebuffers)(1, &mut fbo);
                    (gl.glBindFramebuffer)(c::FRAMEBUFFER, fbo);
                    (gl.glFramebufferTexture2D)(c::FRAMEBUFFER, c::COLOR_ATTACHMENT0, c::TEXTURE_2D, tex, 0);
                    (gl.glCheckFramebufferStatus)(c::FRAMEBUFFER) == c::FRAMEBUFFER_COMPLETE
                };
                if !ok {
                    return Err("framebuffer incomplete".into());
                }
                let map = buf.map().map_err(|e| format!("mmap: {e}"))?;
                Ok(DmaTarget { map, pitch, fbo, fence: std::ptr::null_mut(), buf })
            };
            let first = match a.alloc(pitch * h as usize).map_err(|e| format!("alloc {e}")).and_then(target) {
                Ok(t) => t,
                Err(e) => {
                    why.push(format!("{} pitch {pitch}: {e}", a.describe()));
                    continue;
                }
            };
            let mut out = vec![first];
            while out.len() < count {
                let b = a.alloc(pitch * h as usize).map_err(|e| format!("{}: alloc {e}", a.describe()))?;
                out.push(target(b)?);
            }
            return Ok((out, format!("{} pitch {pitch}", a.describe())));
        }
    }
    if why.is_empty() {
        return Err("kernel offers no dma-buf allocator (no /dev/dma_heap, no usable /dev/ion heap)".into());
    }
    Err(why.join("; "))
}

#[cfg(test)]
mod gpu_clock_tests {
    use super::GpuClock;

    #[test]
    fn a_frame_counts_from_when_it_was_sent_or_the_one_before_ended() {
        let mut c = GpuClock::default();
        // Fake fences: fd numbers far out of use, their "signal times" from a table.
        let done = |fd: i32| match fd {
            9001 => Some(1_000 + 9_000),
            9002 => Some(1_000 + 9_000 + 12_000),
            _ => None,
        };
        c.sent(9001, 1_000);
        c.sent(9002, 4_000); // sent while the first still ran: counts from its end
        c.sent(9003, 30_000);
        c.poll(done);
        assert_eq!(c.take(), Some(12_000));
        assert_eq!(c.take(), None, "once per frame");
        c.poll(done);
        assert_eq!(c.take(), None, "the third has not ended");
        assert_eq!(c.waiting.len(), 1);
        c.waiting.clear(); // not real descriptors: not closed
    }
}
