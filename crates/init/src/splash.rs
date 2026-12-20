//! Boot splash (D75), drawn by the CPU straight into the display (no GPU needed this early): the night sky with
//! Lumen's light, which blooms at start and breathes, with a ripple, while the system starts. It stops on the light
//! at rest, which is the PIN screen's background: the PIN screen follows without a seam.

use display::Mode;
use glow::{Gamma, Pose};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Frames per second of the animation: smooth for a slow light, light on a CPU that is starting the system.
const FPS: u32 = 30;

/// Where the light sits: the PIN screen's place for it, so every early screen shares it.
pub fn light_at(m: &Mode) -> (f32, f32) {
    glow::light_at(m)
}

/// The splash running on its own thread; dropping it (or [`Splash::stop`]) ends it on the light at rest.
pub struct Splash {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Starts the splash: `bloom` at power-on, without it when the light is already on screen (after the PIN).
pub fn start(bloom: bool) -> Splash {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = thread::spawn(move || match run(bloom, &flag) {
        Ok(info) => crate::log(&format!("splash: {info}")),
        Err(e) => crate::log(&format!("splash: {e}")),
    });
    Splash { stop, thread: Some(thread) }
}

impl Splash {
    pub fn stop(self) {}
}

impl Drop for Splash {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // A splash still waiting for the screen's device hears it here.
        crate::devnodes::changed();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(bloom: bool, stop: &AtomicBool) -> std::io::Result<String> {
    let opened = Instant::now();
    // Every frame of the light is drawn on the processor (16 ms at the top frequency on the reference phone,
    // docs/SPEED.md): the cores are held there while it plays.
    let top = power::TopHold::new();
    if !top.held() {
        crate::log("splash: no processor floor can be held here: the governor alone sets the frequency");
    }
    let mut d = crate::devnodes::open_display(&|| stop.load(Ordering::SeqCst))?;
    let m = d.mode();
    let g = Gamma::new();
    let (cx, cy) = light_at(&m);
    let mut base = vec![0u8; m.stride * m.height as usize];
    glow::base(&m, &g, &mut base, cx, cy);
    // The animation's clock starts at the first frame shown, not before the setup above (opening the display and
    // drawing the sky take a while): the first frame is exactly the seed the boot logo shows (D73, D75).
    let mut start: Option<Instant> = None;
    let mut setup = Duration::ZERO;
    let frame = Duration::from_secs(1) / FPS;
    let (mut frames, mut slow) = (0u32, 0u32);
    loop {
        // Asked to stop, the light still finishes blooming: the bloom is the start of every boot.
        let t = start.map_or(0.0, |s| s.elapsed().as_secs_f32());
        let done = stop.load(Ordering::SeqCst) && (!bloom || t >= glow::BLOOM);
        let pose = if done { Pose::REST } else { Pose::splash(t, bloom) };
        let buf = d.back();
        // Each buffer gets the whole base once; after that only the light's box changes.
        if frames < m.buffers.max(1) || done {
            let n = buf.len().min(base.len());
            if let (Some(to), Some(from)) = (buf.get_mut(..n), base.get(..n)) {
                to.copy_from_slice(from);
            }
        }
        glow::light(&m, &g, &base, buf, cx, cy, &pose);
        d.present()?;
        let start = *start.get_or_insert_with(|| {
            setup = opened.elapsed();
            // When the screen first lights up is a fact of every boot worth having in the log.
            crate::log(&format!("splash: first frame shown on {} after {} ms", d.name(), setup.as_millis()));
            Instant::now()
        });
        frames += 1;
        if done {
            break;
        }
        // The next frame at its time on the frame clock; one that is late is drawn at once.
        let next = frame * frames;
        match next.checked_sub(start.elapsed()) {
            Some(wait) => thread::sleep(wait),
            None => slow += 1,
        }
    }
    let secs = start.map_or(0.0, |s| s.elapsed().as_secs_f32());
    Ok(format!(
        "{} {}x{} ({} buffers): first frame after {} ms, {frames} frames in {secs:.1} s, {slow} late",
        d.name(),
        m.width,
        m.height,
        m.buffers,
        setup.as_millis()
    ))
}

/// The still splash (the light at rest at its place).
pub fn draw(m: &Mode, buf: &mut [u8]) {
    let (cx, cy) = light_at(m);
    glow::still(m, buf, cx, cy);
}

/// The night sky with Lumen's light at rest centred at height `cy` (pixels).
pub fn draw_light(m: &Mode, buf: &mut [u8], cy: f32) {
    glow::still(m, buf, m.width as f32 * 0.5, cy);
}

#[cfg(test)]
mod tests {
    use display::Display;

    #[test]
    fn renders() {
        let mut mem = display::Memory::new(360, 780);
        let m = mem.mode();
        super::draw(&m, mem.back());
        let (cx, cy) = super::light_at(&m);
        let px = mem.pixels();
        let at = |x: usize, y: usize| &px[(y * 360 + x) * 4..(y * 360 + x) * 4 + 4];
        assert_eq!(at(cx as usize, cy as usize)[..3], [255, 255, 255]); // the core
        assert!(at(5, 770)[2] < 140); // night sky
    }
}
