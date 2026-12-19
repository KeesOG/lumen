//! A sample app (D65): its own pixels, drawn with the CPU. Balls fall, bounce off the floor, the walls and each
//! other; a tap on the box drops a new one. The system hands the app two buffers; the app draws a frame into one
//! and presents it, and draws the next when the system says the last is on screen (once per screen frame).

use lumenapp::{App, Event, Frame, Layout, Node, ROOT};
use std::time::Instant;

/// Tap tag of the box.
const DROP: u32 = 1;
const MAX_BALLS: usize = 24;

struct Ball {
    p: [f32; 2],
    v: [f32; 2],
    r: f32,
    color: [f32; 3],
}

struct World {
    w: f32,
    h: f32,
    /// Pixels per unit: speeds and sizes are in units, like the rest of the system.
    unit: f32,
    balls: Vec<Ball>,
    seed: u32,
    /// The backdrop, one row of bytes per pixel row (copied under each frame).
    rows: Vec<Vec<u8>>,
}

const COLORS: [[f32; 3]; 5] =
    [[0.98, 0.45, 0.55], [0.40, 0.80, 0.98], [0.55, 0.90, 0.60], [0.70, 0.55, 0.98], [0.99, 0.78, 0.40]];

impl World {
    fn new(w: u32, h: u32, unit: f32) -> World {
        let rows = (0..h)
            .map(|y| {
                let t = y as f32 / h.max(1) as f32;
                let c = [0.07 + 0.05 * t, 0.07 + 0.03 * t, 0.16 + 0.08 * t].map(|v| (v * 255.0) as u8);
                (0..w).flat_map(|_| [c[0], c[1], c[2], 255]).collect()
            })
            .collect();
        let mut world = World { w: w as f32, h: h as f32, unit, balls: vec![], seed: 0x9e37_79b9, rows };
        for i in 0..6 {
            world.drop_ball(w as f32 * (0.15 + 0.14 * i as f32));
        }
        world
    }

    fn random(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1u32 << 24) as f32
    }

    fn drop_ball(&mut self, x: f32) {
        if self.balls.len() >= MAX_BALLS {
            self.balls.remove(0);
        }
        let r = (14.0 + 12.0 * self.random()) * self.unit;
        let v = [(self.random() - 0.5) * 300.0 * self.unit, 0.0];
        let color = COLORS[self.balls.len() % COLORS.len()];
        self.balls.push(Ball { p: [x.clamp(r, self.w - r), r + 2.0], v, r, color });
    }

    fn step(&mut self, dt: f32) {
        let g = 1800.0 * self.unit;
        let (w, h) = (self.w, self.h);
        for b in &mut self.balls {
            b.v[1] += g * dt;
            b.p[0] += b.v[0] * dt;
            b.p[1] += b.v[1] * dt;
            if b.p[1] + b.r > h {
                b.p[1] = h - b.r;
                b.v[1] = -b.v[1] * 0.82;
                b.v[0] *= 0.99;
            }
            if b.p[0] - b.r < 0.0 {
                b.p[0] = b.r;
                b.v[0] = b.v[0].abs() * 0.9;
            }
            if b.p[0] + b.r > w {
                b.p[0] = w - b.r;
                b.v[0] = -b.v[0].abs() * 0.9;
            }
        }
        // Balls push each other apart and swap their speed along the line between them (equal density: mass r^2).
        for i in 0..self.balls.len() {
            let (head, tail) = self.balls.split_at_mut(i + 1);
            let a = &mut head[i];
            for b in tail {
                let d = [b.p[0] - a.p[0], b.p[1] - a.p[1]];
                let dist = (d[0] * d[0] + d[1] * d[1]).sqrt();
                let touch = a.r + b.r;
                if dist >= touch || dist < 1e-3 {
                    continue;
                }
                let n = [d[0] / dist, d[1] / dist];
                let (ma, mb) = (a.r * a.r, b.r * b.r);
                let push = (touch - dist) / (ma + mb);
                a.p[0] -= n[0] * push * mb;
                a.p[1] -= n[1] * push * mb;
                b.p[0] += n[0] * push * ma;
                b.p[1] += n[1] * push * ma;
                let rel = (b.v[0] - a.v[0]) * n[0] + (b.v[1] - a.v[1]) * n[1];
                if rel < 0.0 {
                    let j = -1.8 * rel / (ma + mb);
                    a.v[0] -= n[0] * j * mb;
                    a.v[1] -= n[1] * j * mb;
                    b.v[0] += n[0] * j * ma;
                    b.v[1] += n[1] * j * ma;
                }
            }
        }
    }

    fn draw(&self, f: Frame<'_>) {
        let stride = f.stride as usize;
        for (row, back) in f.pixels.chunks_exact_mut(stride).zip(&self.rows) {
            if let Some(px) = row.get_mut(..back.len()) {
                px.copy_from_slice(back);
            }
        }
        for b in &self.balls {
            let (x0, x1) =
                ((b.p[0] - b.r - 1.0).max(0.0) as usize, ((b.p[0] + b.r + 1.0) as usize).min(f.width as usize));
            let (y0, y1) =
                ((b.p[1] - b.r - 1.0).max(0.0) as usize, ((b.p[1] + b.r + 1.0) as usize).min(f.height as usize));
            for y in y0..y1 {
                let Some(row) = f.pixels.get_mut(y * stride..(y + 1) * stride) else { continue };
                let dy = y as f32 + 0.5 - b.p[1];
                for x in x0..x1 {
                    let dx = x as f32 + 0.5 - b.p[0];
                    let d = (dx * dx + dy * dy).sqrt();
                    // Coverage of the pixel by the disc (a one-pixel soft edge), lit from the top left.
                    let a = (b.r + 0.5 - d).clamp(0.0, 1.0);
                    if a <= 0.0 {
                        continue;
                    }
                    let light = 1.0 + 0.35 * (-(dx + dy) / (b.r * 1.414)).clamp(-1.0, 1.0);
                    let Some(px) = row.get_mut(x * 4..x * 4 + 3) else { continue };
                    for (c, k) in px.iter_mut().zip(b.color) {
                        let ink = (k * light).min(1.0) * 255.0;
                        *c = (f32::from(*c) * (1.0 - a) + ink * a) as u8;
                    }
                }
            }
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("bounce: {e}");
        std::process::exit(1);
    }
}

fn run() -> std::io::Result<()> {
    let mut app = App::connect("bounce")?;
    let (room_w, room_h) = app.size();
    // The window already shows the app's name: a hint, then the surface (nodes 1, 2, 3; the shell's --watch
    // script taps node 3).
    let col = app.node(ROOT)?;
    app.layout(
        col,
        Layout {
            cross: 3,
            width_kind: 2,
            width: 1.0,
            height_kind: 2,
            height: 1.0,
            spacing: 14.0,
            ..Default::default()
        },
    )?;
    let hint = app.text(col, "Drawn by the app itself. Tap to drop a ball.", 15.0)?;
    app.look(hint, 0.75, 1.0)?;
    let unit = app.unit();
    let side_w = room_w.max(1.0);
    // Under the hint (about 20 units) and the spacing (14).
    let side_h = (room_h - 40.0).clamp(1.0, side_w * 1.3);
    let (w, h) = ((side_w * unit) as u32, (side_h * unit) as u32);
    let surf: Node = app.node(col)?;
    app.surface(surf, w, h)?;
    app.on_tap(surf, DROP)?;
    app.commit()?;
    let mut world = World::new(w, h, unit);
    let mut last = Instant::now();
    loop {
        match app.wait()? {
            Event::Surface(n) | Event::Frame(n) if n == surf => {
                let now = Instant::now();
                let dt = now.duration_since(last).as_secs_f32().min(1.0 / 30.0);
                last = now;
                // Two half steps: fast balls do not sink into each other.
                world.step(dt * 0.5);
                world.step(dt * 0.5);
                if let Some(f) = app.frame(surf) {
                    world.draw(f);
                    app.present(surf)?;
                }
            }
            Event::Tapped(DROP) => {
                let x = world.w * (0.2 + 0.6 * world.random());
                world.drop_ball(x);
            }
            Event::Close => return Ok(()),
            _ => {}
        }
    }
}
