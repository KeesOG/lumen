//! The simulator (D12): the shell's home screen app, the toolkit and the GLES renderer exactly as on the phone,
//! drawn into a headless (Mesa) frame of the phone's size and shown in a desktop window. The left mouse button is a
//! finger: press, drag, release. Dev-only: the window glue (winit, softbuffer) never ships.
//!
//! `sim [--minimal] [--size WxH] [--dpi D] [--scale S]`: the phone's screen size in pixels (720x1560), its
//! density (none: 360 units across) and how big the window shows it (default: what fits the monitor, at most 0.5).

use gles::Context;
use render::gl::Gles;
use render::{Mode, Renderer};
use screen::{Screen, Want};
use shell::home::Home;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};
use ui::Ui;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

struct Args {
    minimal: bool,
    size: (u32, u32),
    dpi: Option<f32>,
    /// None: as big as fits the monitor (85% of its height), at most half size.
    scale: Option<f64>,
}

fn args() -> Result<Args, String> {
    let mut a = Args { minimal: false, size: (720, 1560), dpi: None, scale: None };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < v.len() {
        let next = || v.get(i + 1).cloned().ok_or(format!("{} needs a value", v[i]));
        match v[i].as_str() {
            "--minimal" => a.minimal = true,
            "--size" => {
                let s = next()?;
                let (w, h) = s.split_once('x').ok_or("--size WxH")?;
                a.size = (w.parse().map_err(|_| "--size WxH")?, h.parse().map_err(|_| "--size WxH")?);
                i += 1;
            }
            "--dpi" => {
                a.dpi = Some(next()?.parse().map_err(|_| "--dpi D")?);
                i += 1;
            }
            "--scale" => {
                a.scale = Some(next()?.parse().map_err(|_| "--scale S")?);
                i += 1;
            }
            o => return Err(format!("unknown argument {o}")),
        }
        i += 1;
    }
    Ok(a)
}

/// The phone side: the same objects the shell runs on the phone, on a frame in memory.
struct Phone {
    ctx: Context,
    screen: Screen,
    r: Gles,
    ui: Ui<Home>,
    minute: String,
    /// The last frame drawn (RGBA, the phone's size), and whether the window has shown it.
    frame: Vec<u8>,
    fresh: bool,
}

impl Phone {
    fn new(a: &Args) -> Result<Phone, String> {
        let ctx = Context::headless()?;
        let screen = Screen::open(&ctx, Want::Memory(a.size.0, a.size.1))?;
        let (w, h) = (a.size.0 as f32, a.size.1 as f32);
        let unit = a.dpi.map_or(w / 360.0, |d| d / shell::UNITS_PER_INCH);
        let r = Gles::new(&ctx)?;
        let look = if a.minimal { Mode::Minimal } else { Mode::Beautiful };
        let ui = shell::new_ui(w, h, unit, look)?;
        Ok(Phone { ctx, screen, r, ui, minute: String::new(), frame: vec![], fresh: false })
    }

    /// Runs the toolkit's frame at `now` and draws it if something changed; whether it still moves.
    fn step(&mut self) -> Result<bool, String> {
        let _ = shell::tick_clock(&mut self.ui, &mut self.minute);
        let changed = self.ui.frame(lsys::monotonic_ns());
        if changed || self.frame.is_empty() {
            let m = self.screen.mode;
            let fbo = self.screen.target(&self.ctx);
            self.r.frame(&self.ui.scene, fbo, [m.width, m.height], self.screen.bgr(), None)?;
            self.ui.waiting(self.r.waiting());
            self.screen.present(&self.ctx)?;
            self.frame = self.screen.shot()?;
            if self.screen.bgr() {
                self.frame.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
            }
            self.fresh = true;
        }
        Ok(changed)
    }
}

struct Sim {
    phone: Phone,
    scale: Option<f64>,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    cursor: PhysicalPosition<f64>,
    down: bool,
    error: Option<String>,
}

impl Sim {
    /// Where the phone's frame shows in the window: the largest rect of its shape, centred (x, y, w, h). A tiling
    /// window manager picks the window's size; the phone keeps its own shape inside it.
    fn fit(&self) -> Option<(usize, usize, usize, usize)> {
        let s = self.window.as_ref()?.inner_size();
        let m = self.phone.screen.mode;
        let k = (s.width as f64 / m.width as f64).min(s.height as f64 / m.height as f64);
        let (w, h) = ((m.width as f64 * k) as usize, (m.height as f64 * k) as usize);
        (w > 0 && h > 0).then(|| ((s.width as usize - w) / 2, (s.height as usize - h) / 2, w, h))
    }

    /// The cursor in the phone's pixels (outside its frame: at the nearest edge).
    fn finger(&self) -> Option<(f32, f32)> {
        let (fx, fy, fw, fh) = self.fit()?;
        let m = self.phone.screen.mode;
        let x = ((self.cursor.x - fx as f64) / fw as f64).clamp(0.0, 1.0) * m.width as f64;
        let y = ((self.cursor.y - fy as f64) / fh as f64).clamp(0.0, 1.0) * m.height as f64;
        Some((x as f32, y as f32))
    }

    fn touch(&mut self) {
        let points = match (self.down, self.finger()) {
            (true, Some((x, y))) => vec![input::Point { id: 1, x, y, pressure: 1.0 }],
            _ => vec![],
        };
        self.phone.ui.touch(lsys::monotonic_ns(), &points);
    }

    /// Shows the last frame fitted into the window (each window pixel the mean of the phone pixels under it), dark
    /// around it.
    fn show(&mut self) -> Result<(), String> {
        let (Some(w), Some(surface)) = (&self.window, &mut self.surface) else { return Ok(()) };
        let s = w.inner_size();
        let (Some(sw), Some(sh)) = (NonZeroU32::new(s.width), NonZeroU32::new(s.height)) else { return Ok(()) };
        surface.resize(sw, sh).map_err(|e| e.to_string())?;
        let mut buf = surface.buffer_mut().map_err(|e| e.to_string())?;
        let m = self.phone.screen.mode;
        let (fw, fh) = (m.width as usize, m.height as usize);
        let f = &self.phone.frame;
        let (ox, oy, dw, dh) = match (self.window.as_ref(), f.len() == fw * fh * 4) {
            (Some(_), true) => {
                let k = (s.width as f64 / fw as f64).min(s.height as f64 / fh as f64);
                let (w, h) = ((fw as f64 * k) as usize, (fh as f64 * k) as usize);
                ((s.width as usize - w) / 2, (s.height as usize - h) / 2, w, h)
            }
            _ => (0, 0, 0, 0),
        };
        buf.fill(0x0a0a10);
        let stride = s.width as usize;
        if dw > 0 && dh > 0 {
            for y in 0..dh {
                let (y0, y1) = (y * fh / dh, ((y + 1) * fh / dh).max(y * fh / dh + 1).min(fh));
                for x in 0..dw {
                    let (x0, x1) = (x * fw / dw, ((x + 1) * fw / dw).max(x * fw / dw + 1).min(fw));
                    let mut acc = [0u32; 3];
                    for sy in y0..y1 {
                        for sx in x0..x1 {
                            let i = (sy * fw + sx) * 4;
                            acc[0] += f[i] as u32;
                            acc[1] += f[i + 1] as u32;
                            acc[2] += f[i + 2] as u32;
                        }
                    }
                    let n = ((y1 - y0) * (x1 - x0)) as u32;
                    buf[(oy + y) * stride + ox + x] = ((acc[0] / n) << 16) | ((acc[1] / n) << 8) | (acc[2] / n);
                }
            }
        }
        buf.present().map_err(|e| e.to_string())?;
        self.phone.fresh = false;
        Ok(())
    }

    fn fail(&mut self, el: &ActiveEventLoop, e: String) {
        self.error = Some(e);
        el.exit();
    }
}

impl ApplicationHandler for Sim {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let m = self.phone.screen.mode;
        let fits = el.primary_monitor().or_else(|| el.available_monitors().next()).map_or(0.5, |mon| {
            let h = mon.size().to_logical::<f64>(mon.scale_factor()).height;
            (h * 0.85 / m.height as f64).min(0.5)
        });
        let scale = self.scale.unwrap_or(fits);
        let size = LogicalSize::new(m.width as f64 * scale, m.height as f64 * scale);
        let attrs =
            Window::default_attributes().with_title("Lumen simulator").with_inner_size(size).with_resizable(false);
        let made = el.create_window(attrs).map_err(|e| e.to_string()).and_then(|w| {
            let w = Rc::new(w);
            let ctx = softbuffer::Context::new(w.clone()).map_err(|e| e.to_string())?;
            let surface = softbuffer::Surface::new(&ctx, w.clone()).map_err(|e| e.to_string())?;
            Ok((w, surface))
        });
        match made {
            Ok((w, surface)) => {
                self.window = Some(w);
                self.surface = Some(surface);
            }
            Err(e) => self.fail(el, format!("window: {e}")),
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::KeyboardInput { event, .. } if event.logical_key == Key::Named(NamedKey::Escape) => el.exit(),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                if self.down {
                    self.touch();
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.down = state == ElementState::Pressed;
                self.touch();
            }
            WindowEvent::CursorLeft { .. } if self.down => {
                self.down = false;
                self.touch();
            }
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.show() {
                    self.fail(el, e);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match self.phone.step() {
            Ok(moving) => {
                if self.phone.fresh
                    && let Some(w) = &self.window
                {
                    w.request_redraw();
                }
                // Moving: the next frame one display period on; still: until input (or the clock's next minute).
                let next = if moving { Duration::from_micros(16_667) } else { Duration::from_secs(1) };
                el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + next));
            }
            Err(e) => self.fail(el, e),
        }
    }
}

fn run() -> Result<(), String> {
    let a = args()?;
    let phone = Phone::new(&a)?;
    let m = phone.screen.mode;
    println!("sim      {}x{} at {:.2} px per unit; left button = finger, Esc quits", m.width, m.height, phone.ui.unit);
    let el = EventLoop::new().map_err(|e| e.to_string())?;
    let mut sim = Sim {
        phone,
        scale: a.scale,
        window: None,
        surface: None,
        cursor: PhysicalPosition::new(0.0, 0.0),
        down: false,
        error: None,
    };
    el.run_app(&mut sim).map_err(|e| e.to_string())?;
    sim.error.map_or(Ok(()), Err)
}

fn main() {
    if let Err(e) = run() {
        eprintln!("sim: {e}");
        std::process::exit(1);
    }
}
