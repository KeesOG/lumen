//! D43 / audit P1: what the renderer's per-frame bookkeeping (`History::clip` = `Scene::record` + `damage`) costs
//! as the scene grows, with no GPU work: a background, a clipped scrolling list of rows (most below the screen),
//! fading groups of 10 cards, and one animated card. Two kinds of frame: one card moves; the whole list scrolls.
//! Prints p50 / p99 per frame in microseconds. Host: `cargo run --release -p scenebench`; phone: `cargo xtask run
//! scenebench`.

use render::{History, LayerId, Mode, Paint, Rect, Scene};
use std::time::Instant;

const W: f32 = 720.0;
const H: f32 = 1560.0;

fn card() -> Paint {
    Paint::Card { color: [0.2, 0.2, 0.3, 1.0], radius: 24.0, elevation: 4.0 }
}

struct Built {
    scene: Scene,
    rows: Vec<LayerId>,
    mover: LayerId,
}

/// `n` layers in all: 10% in groups of 10 (a group layer + 9 cards), one moving card, the rest rows of a list.
fn build(n: usize) -> Built {
    let mut scene = Scene::new(Mode::Beautiful);
    scene.add([0.0, 0.0], [W, H], Paint::Card { color: [0.05, 0.05, 0.1, 1.0], radius: 0.0, elevation: 0.0 });
    let grouped = n / 10 / 10 * 10;
    for g in 0..grouped / 10 {
        let at = [40.0 + (g % 4) as f32 * 160.0, 100.0 + (g / 4 % 6) as f32 * 120.0];
        let gid = scene.add(at, [150.0, 110.0], Paint::Group);
        for i in 0..9 {
            let id = scene.add([at[0] + (i % 3) as f32 * 50.0, at[1] + (i / 3) as f32 * 36.0], [44.0, 30.0], card());
            if let Some(l) = scene.place(id) {
                l.group = Some(gid);
            }
        }
    }
    let mover = scene.add([300.0, 1300.0], [120.0, 120.0], card());
    let view = Rect::new(0.0, 800.0, W, 700.0);
    let mut rows = vec![];
    for i in 0..n.saturating_sub(grouped + 2) {
        let id = scene.add([20.0, 800.0 + i as f32 * 90.0], [680.0, 80.0], card());
        if let Some(l) = scene.place(id) {
            l.clip = Some(view);
        }
        rows.push(id);
    }
    Built { scene, rows, mover }
}

fn pct(mut v: Vec<f64>, p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p) as usize]
}

fn run(n: usize, frames: usize, scroll: bool) -> (f64, f64, usize) {
    let mut b = build(n);
    let screen = Rect::new(0.0, 0.0, W, H);
    let mut h = History::default();
    h.clip(&b.scene, screen, 1);
    let mut times = Vec::with_capacity(frames);
    let mut rects = 0;
    for f in 0..frames {
        let t = Instant::now();
        if scroll {
            for &id in &b.rows {
                if let Some(l) = b.scene.place(id) {
                    l.at[1] -= 3.0;
                }
            }
        } else if let Some(l) = b.scene.place(b.mover) {
            l.at[0] = 300.0 + (f % 40) as f32;
        }
        rects += h.clip(&b.scene, screen, 2).map_or(1, |r| r.len());
        times.push(t.elapsed().as_secs_f64() * 1e6);
    }
    (pct(times.clone(), 0.5), pct(times, 0.99), rects / frames)
}

fn main() {
    println!("layers  frame    p50 µs    p99 µs  rects");
    for n in [100, 1000, 5000] {
        let frames = if n >= 5000 { 40 } else { 200 };
        for scroll in [false, true] {
            let (p50, p99, r) = run(n, frames, scroll);
            let kind = if scroll { "scroll" } else { "1 card" };
            println!("{n:>6}  {kind}  {p50:>8.0}  {p99:>8.0}  {r:>5}");
        }
    }
}
