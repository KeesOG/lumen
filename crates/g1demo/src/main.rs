//! G1 demo: an animated home screen drawn with GLES and shown through `screen` (D17): composer (zero copy, G1.2 B)
//! → fbdev with a dma-buf target (G1.2 A) → fbdev with readback (G1.1), the first the phone accepts. Times the
//! draw and the present of every frame.
//!
//! `g1demo [--frames N] [--target auto|composer|dmabuf|readback] [--size WxH] [--scene clear] [--no-boost]
//! [--shot out.png]`

use display::Mode;
use gles::{Context, GLuint, c};
use lsys::{ms, now_ns};
use render::Renderer;
use screen::{Screen, Want};
use std::ffi::c_void;

const VS_BG: &str = "#version 300 es
void main() { vec2 p = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0; gl_Position = vec4(p, 0.0, 1.0); }";

const FS_BG: &str = "#version 300 es
precision mediump float;
uniform vec2 u_size; uniform float u_t; uniform float u_bgr;
out vec4 o;
void main() {
  vec2 uv = gl_FragCoord.xy / u_size;                 // y = 0 is the top row (rows are read back top first)
  float ar = u_size.y / u_size.x;
  vec3 c = mix(vec3(0.035, 0.04, 0.09), vec3(0.09, 0.05, 0.16), uv.y);
  vec2 g1 = vec2(0.28 + 0.08 * sin(u_t * 0.6), 0.22 + 0.04 * cos(u_t * 0.4));
  vec2 g2 = vec2(0.78 + 0.05 * cos(u_t * 0.5), 0.70 + 0.06 * sin(u_t * 0.35));
  vec2 d1 = (uv - g1) * vec2(1.0, ar), d2 = (uv - g2) * vec2(1.0, ar);
  c += vec3(0.45, 0.25, 0.95) * exp(-dot(d1, d1) * 9.0) * 0.35;
  c += vec3(0.10, 0.65, 0.75) * exp(-dot(d2, d2) * 7.0) * 0.28;
  o = vec4(c, 1.0);
  if (u_bgr > 0.5) o = o.bgra;
}";

const FS_BLIT: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform vec2 u_size;
out vec4 o;
void main() { o = texture(u_tex, gl_FragCoord.xy / u_size); }";

/// One instance per card: rect (x, y, w, h in pixels), colour (premultiplied later), radius + elevation.
const VS_CARD: &str = "#version 300 es
in vec4 a_rect; in vec4 a_color; in vec2 a_re;
uniform vec2 u_size;
out vec2 v_p; out vec2 v_half; flat out vec4 v_color; flat out vec2 v_re;
void main() {
  float m = a_re.y * 2.5 + 2.0;
  vec2 k = vec2(gl_VertexID & 1, gl_VertexID >> 1);
  vec2 p = mix(a_rect.xy - m, a_rect.xy + a_rect.zw + m, k);
  v_half = a_rect.zw * 0.5;
  v_p = p - (a_rect.xy + v_half);
  v_color = a_color; v_re = a_re;
  gl_Position = vec4(p / u_size * 2.0 - 1.0, 0.0, 1.0);
}";

const FS_CARD: &str = "#version 300 es
precision mediump float;
uniform float u_bgr;
in vec2 v_p; in vec2 v_half; flat in vec4 v_color; flat in vec2 v_re;
out vec4 o;
float sd(vec2 p, vec2 b, float r) { vec2 q = abs(p) - b + r; return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r; }
void main() {
  float r = v_re.x, e = v_re.y;
  float d = sd(v_p, v_half, r);
  float cov = clamp(0.5 - d, 0.0, 1.0) * v_color.a;
  float ds = sd(v_p - vec2(0.0, e * 0.6), v_half, r);
  float sh = (1.0 - smoothstep(-e * 0.5, e * 1.8, ds)) * 0.5 * step(0.01, e);
  float gloss = 0.10 * (1.0 - (v_p.y + v_half.y) / (2.0 * v_half.y));
  float rim = 0.18 * (1.0 - smoothstep(0.0, 1.5, abs(d + 1.0)));
  vec3 col = v_color.rgb + gloss + rim;
  o = vec4(col * cov, cov) + vec4(0.0, 0.0, 0.0, sh) * (1.0 - cov);
  if (u_bgr > 0.5) o = o.bgra;
}";

struct Args {
    want: Want,
    /// `--scene clear`: only a clear, to measure the display path without the demo's fill cost; `bg`: only the
    /// background; `cards`: a cleared background and the cards (what each part of the demo costs the GPU);
    /// `cached`: the background drawn once into a texture, then copied each frame under the cards.
    clear_only: bool,
    cached: bool,
    /// `--scene g2`: the same home screen through the renderer (D30): cached layers, cards moved by placement.
    g2: bool,
    /// `--mode minimal`: D23 Minimal for `--scene g2`.
    minimal: bool,
    /// `--still`: in `--scene g2` only the first tile floats (an idle screen with one thing moving).
    still: bool,
    /// `--partial`: `--scene g2` redraws only what the target buffer is missing (its age, the frames' damage).
    partial: bool,
    /// `--finish`: wait for the GPU after drawing, so "draw" is the GPU's time too.
    finish: bool,
    /// `--app`: `--scene g2` with an opaque full-screen app window over the home screen.
    app: bool,
    /// `--repaint`: `--scene g2` repaints every tile (a new colour) every 30 frames.
    repaint: bool,
    no_bg: bool,
    no_cards: bool,
    /// Raise the CPU floor while drawing (D28); `--no-boost` to compare.
    boost: bool,
    frames: u32,
    shot: Option<String>,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        want: Want::Auto,
        clear_only: false,
        cached: false,
        g2: false,
        minimal: false,
        still: false,
        partial: false,
        finish: false,
        app: false,
        repaint: false,
        no_bg: false,
        no_cards: false,
        boost: true,
        frames: 300,
        shot: None,
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < v.len() {
        let next = v.get(i + 1).cloned().unwrap_or_default();
        match v[i].as_str() {
            "--frames" => a.frames = next.parse().unwrap_or(300),
            "--mode" => a.minimal = next == "minimal",
            "--scene" => {
                a.clear_only = next == "clear";
                a.no_cards = next == "bg";
                a.no_bg = next == "cards";
                a.cached = next == "cached";
                a.g2 = next == "g2";
            }
            "--no-boost" | "--still" | "--partial" | "--finish" | "--app" | "--repaint" => {
                match v[i].as_str() {
                    "--no-boost" => a.boost = false,
                    "--still" => a.still = true,
                    "--partial" => a.partial = true,
                    "--app" => a.app = true,
                    "--repaint" => a.repaint = true,
                    _ => a.finish = true,
                }
                i += 1;
                continue;
            }
            "--target" => {
                a.want = Want::parse(&next).ok_or(format!("--target {next}: auto|composer|dmabuf|readback"))?
            }
            "--display" if next == "memory" => a.want = Want::Memory(720, 1560),
            "--size" => {
                let (w, h) = next.split_once('x').ok_or("--size WxH")?;
                a.want = Want::Memory(w.parse().map_err(|_| "--size WxH")?, h.parse().map_err(|_| "--size WxH")?);
            }
            "--shot" => a.shot = Some(next),
            _ => {
                i += 1;
                continue;
            }
        }
        i += 2;
    }
    Ok(a)
}

/// Home-screen cards laid out from the screen size (any resolution), floating with a per-card phase.
fn cards(mode: &Mode, t: f32, out: &mut Vec<f32>) {
    out.clear();
    let (w, h) = (mode.width as f32, mode.height as f32);
    let u = w / 360.0; // layout unit: 1/360 of the width
    let pad = 16.0 * u;
    let accent = [[0.55, 0.40, 0.98], [0.20, 0.70, 0.85], [0.95, 0.45, 0.55], [0.35, 0.80, 0.55]];
    // Widget card at the top.
    let wy = 72.0 * u + 4.0 * u * (t * 1.3).sin();
    out.extend_from_slice(&[pad, wy, w - 2.0 * pad, 150.0 * u, 0.16, 0.16, 0.24, 0.92, 22.0 * u, 10.0 * u]);
    // App tiles: 4 columns, as many rows as fit.
    let cols = 4;
    let gap = 14.0 * u;
    let tile = (w - 2.0 * pad - gap * (cols as f32 - 1.0)) / cols as f32;
    let top = wy + 150.0 * u + 28.0 * u;
    let rows = ((h - top - 120.0 * u) / (tile + gap)).max(0.0) as usize;
    for i in 0..rows * cols {
        let (col, row) = (i % cols, i / cols);
        let ph = i as f32 * 0.55;
        let lift = (t * 2.0 + ph).sin().max(0.0);
        let x = pad + col as f32 * (tile + gap);
        let y = top + row as f32 * (tile + gap) - 6.0 * u * lift;
        let a = accent[i % accent.len()];
        out.extend_from_slice(&[x, y, tile, tile, a[0], a[1], a[2], 0.95, tile * 0.28, (3.0 + 9.0 * lift) * u]);
    }
    // Dock.
    let dh = 84.0 * u;
    out.extend_from_slice(&[pad, h - dh - pad, w - 2.0 * pad, dh, 0.20, 0.20, 0.30, 0.80, 28.0 * u, 14.0 * u]);
}

/// The home screen as a renderer scene: a backdrop (the demo's colours and glows) and one layer per card, laid out
/// as [`cards`] places them at t = 0. Each card's shadow is its own layer under it: the float and the lift
/// (elevation) are placement and opacity only, never a repaint.
/// Per card: its shadow layer, its own layer, and the text layers on it (with their offset from the card).
type G2 = (render::gl::Gles, render::Scene, Vec<(render::LayerId, render::LayerId, Vec<(render::LayerId, [f32; 2])>)>);

const INTER: &[u8] = include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../../../data/fonts/inter/Inter-SemiBold.ttf");
const APPS: [&str; 16] = [
    "Phone", "Messages", "Camera", "Photos", "Music", "Maps", "Mail", "Clock", "Notes", "Weather", "Files", "Settings",
    "Calendar", "Browser", "Store", "Health",
];
fn g2_scene(ctx: &Context, mode: &Mode, minimal: bool, inst: &mut Vec<f32>) -> Result<G2, String> {
    use render::{Glow, Paint, Scene};
    let m = if minimal { render::Mode::Minimal } else { render::Mode::Beautiful };
    let mut s = Scene::new(m);
    let (w, h) = (mode.width as f32, mode.height as f32);
    let glows = vec![
        Glow { at: [0.28, 0.22], color: [0.45, 0.25, 0.95], strength: 0.35, falloff: 9.0 },
        Glow { at: [0.78, 0.70], color: [0.10, 0.65, 0.75], strength: 0.28, falloff: 7.0 },
    ];
    s.add([0.0, 0.0], [w, h], Paint::Backdrop { top: [0.035, 0.04, 0.09], bottom: [0.09, 0.05, 0.16], glows });
    cards(mode, 0.0, inst);
    let u = w / 360.0;
    // Shadows first (under every card), painted at the largest elevation a card reaches (tiles lift to 12u).
    let n = inst.len() / 10;
    let shadows: Vec<_> = inst
        .chunks(10)
        .enumerate()
        .map(|(k, c)| {
            let blur = if k == 0 || k == n - 1 { c[9] } else { 12.0 * u };
            s.add([c[0], c[1]], [c[2], c[3]], Paint::Shadow { radius: c[8], blur })
        })
        .collect();
    let cards: Vec<_> = inst
        .chunks(10)
        .zip(shadows)
        .enumerate()
        .map(|(k, (c, sh))| {
            // Tiles opaque (they hide what is under them: occlusion), widget and dock stay glass.
            let alpha = if k == 0 || k == n - 1 { c[7] } else { 1.0 };
            let paint = Paint::Card { color: [c[4], c[5], c[6], alpha], radius: c[8], elevation: 0.0 };
            (sh, s.add([c[0], c[1]], [c[2], c[3]], paint))
        })
        .collect();
    // Text over the cards (D31): the clock and date on the widget, a name on each tile.
    let regular = render::FontRef::new(text::Font::new(INTER.to_vec())?);
    let semibold = render::FontRef::new(text::Font::new(INTER_SEMIBOLD.to_vec())?);
    let label = |t: &str, font: &render::FontRef, size: f32, alpha: f32, align| Paint::Text {
        text: t.into(),
        font: font.clone(),
        size,
        color: [1.0, 1.0, 1.0, alpha],
        align,
    };
    let mut ids = vec![];
    for (k, ((sh, id), c)) in cards.into_iter().zip(inst.chunks(10)).enumerate() {
        let mut on: Vec<(render::LayerId, [f32; 2])> = vec![];
        let mut put = |s: &mut Scene, off: [f32; 2], size: [f32; 2], p: Paint| {
            on.push((s.add([c[0] + off[0], c[1] + off[1]], size, p), off));
        };
        let inner = c[2] - 40.0 * u;
        if k == 0 {
            let start = render::Align::Start;
            put(&mut s, [20.0 * u, 22.0 * u], [inner, 70.0 * u], label("12:45", &semibold, 60.0 * u, 1.0, start));
            let date = label("Sunday, 13 December", &regular, 15.0 * u, 0.7, start);
            put(&mut s, [20.0 * u, 100.0 * u], [inner, 24.0 * u], date);
        } else if k < n - 1 {
            let name = label(APPS[(k - 1) % APPS.len()], &semibold, 11.0 * u, 0.95, render::Align::Start);
            put(&mut s, [8.0 * u, c[3] - 24.0 * u], [c[2] - 10.0 * u, 18.0 * u], name);
        }
        ids.push((sh, id, on));
    }
    Ok((render::gl::Gles::new(ctx)?, s, ids))
}

struct Stats(Vec<f64>);
impl Stats {
    fn line(&mut self, name: &str) -> String {
        let v = &mut self.0;
        if v.is_empty() {
            return format!("{name:>9}: -");
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p = |q: f64| v[((v.len() - 1) as f64 * q) as usize];
        format!("{name:>9}: p50 {:6.2}  p95 {:6.2}  max {:6.2} ms", p(0.5), p(0.95), v[v.len() - 1])
    }
}

fn main() {
    if let Err(e) = args().and_then(run) {
        eprintln!("g1demo: {e}");
        std::process::exit(1);
    }
}

fn run(a: Args) -> Result<(), String> {
    let ctx = Context::headless()?;
    println!("gpu      {}", ctx.driver);
    let mut screen = Screen::open(&ctx, a.want)?;
    let mode = screen.mode;
    println!("screen   {}", screen.what);
    let bgr = if screen.bgr() {
        1.0
    } else if mode.format.is_rgb() {
        0.0
    } else {
        return Err(format!("unsupported channel order {:?}", mode.format));
    };
    let (w, h) = (mode.width as i32, mode.height as i32);
    let gl = ctx.gl;
    let bg = ctx.program(VS_BG, FS_BG, &[])?;
    let card = ctx.program(VS_CARD, FS_CARD, &["a_rect", "a_color", "a_re"])?;
    let blit = ctx.program(VS_BG, FS_BLIT, &[])?;
    let (blit_size, blit_tex) = (
        // SAFETY: GL calls on the current context.
        unsafe { (gl.glGetUniformLocation)(blit, c"u_size".as_ptr()) },
        // SAFETY: as above.
        unsafe { (gl.glGetUniformLocation)(blit, c"u_tex".as_ptr()) },
    );
    let _ = blit_tex; // sampler 0 is the default
    let mut cache_tex = 0;
    let mut inst = Vec::with_capacity(1024);
    let (mut vao, mut vbo) = (0, 0);
    // SAFETY: GL calls on the current context with valid object names and buffer sizes.
    unsafe {
        (gl.glGenVertexArrays)(1, &mut vao);
        (gl.glBindVertexArray)(vao);
        (gl.glGenBuffers)(1, &mut vbo);
        (gl.glBindBuffer)(c::ARRAY_BUFFER, vbo);
        (gl.glBufferData)(c::ARRAY_BUFFER, 64 * 1024, std::ptr::null(), c::DYNAMIC_DRAW);
        let stride = 10 * 4;
        for (i, (n, off)) in [(4, 0), (4, 16), (2, 32)].into_iter().enumerate() {
            (gl.glEnableVertexAttribArray)(i as u32);
            (gl.glVertexAttribPointer)(i as u32, n, c::FLOAT, 0, stride, off as *const c_void);
            (gl.glVertexAttribDivisor)(i as u32, 1);
        }
        (gl.glViewport)(0, 0, w, h);
        if a.cached {
            let mut fbo = 0;
            (gl.glGenTextures)(1, &mut cache_tex);
            (gl.glBindTexture)(c::TEXTURE_2D, cache_tex);
            (gl.glTexStorage2D)(c::TEXTURE_2D, 1, c::RGBA8, w, h);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MIN_FILTER, c::NEAREST);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MAG_FILTER, c::NEAREST);
            (gl.glGenFramebuffers)(1, &mut fbo);
            (gl.glBindFramebuffer)(c::FRAMEBUFFER, fbo);
            (gl.glFramebufferTexture2D)(c::FRAMEBUFFER, c::COLOR_ATTACHMENT0, c::TEXTURE_2D, cache_tex, 0);
            if (gl.glCheckFramebufferStatus)(c::FRAMEBUFFER) != c::FRAMEBUFFER_COMPLETE {
                return Err("cache framebuffer incomplete".into());
            }
            (gl.glUseProgram)(bg);
            (gl.glUniform2f)((gl.glGetUniformLocation)(bg, c"u_size".as_ptr()), w as f32, h as f32);
            (gl.glUniform1f)((gl.glGetUniformLocation)(bg, c"u_t".as_ptr()), 0.0);
            (gl.glUniform1f)((gl.glGetUniformLocation)(bg, c"u_bgr".as_ptr()), bgr);
            (gl.glDrawArrays)(c::TRIANGLE_STRIP, 0, 3);
            (gl.glFinish)();
        }
    }
    // SAFETY: a GL call on the current context with a program of it and a valid C string.
    let uni = |p: GLuint, n: &std::ffi::CStr| unsafe { (gl.glGetUniformLocation)(p, n.as_ptr()) };
    let (bg_size, bg_t, bg_bgr) = (uni(bg, c"u_size"), uni(bg, c"u_t"), uni(bg, c"u_bgr"));
    let (card_size, card_bgr) = (uni(card, c"u_size"), uni(card, c"u_bgr"));

    let mut floor = if a.boost {
        match power::Floor::detect() {
            Ok(f) => Some(f),
            Err(e) => {
                println!("power    no CPU floor: {e}");
                None
            }
        }
    } else {
        None
    };
    if let Some(f) = &floor {
        println!("power    {}", f.describe());
    }
    if let Some(g) = power::gpu_state() {
        println!("gpu clk  {} of {} MHz{}", g.real_khz / 1000, g.opp_khz / 1000, if g.low() { " (low)" } else { "" });
    }
    if a.g2 {
        // The CPU side of the home screen's text alone: layout + rasterizing every glyph (cold, then cached sizes).
        let u = mode.width as f32 / 360.0;
        let (reg, semi) = (text::Font::new(INTER.to_vec())?, text::Font::new(INTER_SEMIBOLD.to_vec())?);
        let t0 = now_ns();
        let mut glyphs = 0;
        let mut run = |f: &text::Font, s: &str, size: f32| {
            for g in text::layout(f, s, size, f32::INFINITY).glyphs() {
                glyphs += 1;
                std::hint::black_box(text::rasterize(f, g.id, size, g.x.fract()));
            }
        };
        run(&semi, "12:45", 60.0 * u);
        run(&reg, "Sunday, 13 December", 15.0 * u);
        for n in APPS {
            run(&semi, n, 11.0 * u);
        }
        println!("text     {glyphs} glyphs laid out + rasterized on the CPU in {:.2} ms", (now_ns() - t0) as f64 / 1e6);
    }
    let mut g2 = if a.g2 { Some(g2_scene(&ctx, &mode, a.minimal, &mut inst)?) } else { None };
    if let (Some((_, scene, _)), true) = (&mut g2, a.app) {
        let app = render::Paint::Card { color: [0.95, 0.95, 0.97, 1.0], radius: 0.0, elevation: 0.0 };
        scene.add([0.0, 0.0], [mode.width as f32, mode.height as f32], app);
    }
    let mut painted = 0;
    let mut history = render::History::default();
    let mut paint_ms: Vec<f64> = vec![];
    let (mut partial_frames, mut drawn_area, mut quads, mut hidden) = (0u32, 0f64, 0u32, 0u32);
    let (mut draw, mut present, mut frame) = (Stats(vec![]), Stats(vec![]), Stats(vec![]));
    let start = now_ns();
    let mut last = start;
    for n_frame in 0..a.frames {
        let t = ms(now_ns() - start) as f32 / 1000.0;
        cards(&mode, t, &mut inst);
        if let Some(f) = &mut floor {
            f.busy(std::time::Instant::now()).map_err(|e| format!("power: {e}"))?;
        }
        let t0 = now_ns();
        let fbo = screen.target(&ctx);
        if let Some((r, scene, ids)) = &mut g2 {
            let n = ids.len();
            if a.repaint && n_frame % 30 == 15 {
                let shade = (n_frame / 30 % 2) as f32 * 0.1;
                for (k, (_, id, _)) in ids.iter().enumerate().filter(|(k, _)| *k > 0 && *k < n - 1) {
                    let c = &inst[k * 10..k * 10 + 10];
                    let p =
                        render::Paint::Card { color: [c[4], c[5] - shade, c[6], 1.0], radius: c[8], elevation: 0.0 };
                    scene.set_paint(*id, p);
                }
            }
            for (k, (sh, id, on)) in ids.iter().enumerate().take(if a.still { 1 } else { usize::MAX }) {
                let (x, y, e) = (inst[k * 10], inst[k * 10 + 1], inst[k * 10 + 9]);
                if let Some(l) = scene.place(*id) {
                    l.at = [x, y];
                }
                for (t, off) in on {
                    if let Some(l) = scene.place(*t) {
                        l.at = [x + off[0], y + off[1]];
                    }
                }
                let full = if k == 0 || k == n - 1 { e } else { 12.0 * w as f32 / 360.0 };
                if let Some(l) = scene.place(*sh) {
                    l.at = [x, y + e * 0.6];
                    l.opacity = (e / full).min(1.0);
                }
            }
            let full = render::Rect::new(0.0, 0.0, w as f32, h as f32);
            let clip = if a.partial { history.clip(scene, full, screen.age()) } else { None };
            if let Some(c) = &clip {
                partial_frames += 1;
                drawn_area += c.iter().map(|r| r.area() as f64).sum::<f64>() / full.area() as f64;
            } else {
                drawn_area += 1.0;
            }
            let f0 = now_ns();
            let st = r.frame(scene, fbo, [w as u32, h as u32], bgr > 0.5, clip.as_deref())?;
            if st.painted > 0 {
                paint_ms.push((now_ns() - f0) as f64 / 1e6);
            }
            painted += st.painted;
            quads += st.pieces;
            hidden += st.hidden;
        } else {
            // SAFETY: GL calls on the current context; `inst` stays alive during the upload.
            unsafe {
                if a.clear_only {
                    (gl.glClearColor)(0.1, 0.1, 0.2 + 0.1 * t.sin(), 1.0);
                    (gl.glClear)(c::COLOR_BUFFER_BIT);
                    inst.clear();
                } else {
                    if a.no_bg {
                        (gl.glClearColor)(0.05, 0.05, 0.12, 1.0);
                        (gl.glClear)(c::COLOR_BUFFER_BIT);
                    } else if a.cached {
                        (gl.glUseProgram)(blit);
                        (gl.glUniform2f)(blit_size, w as f32, h as f32);
                        (gl.glBindTexture)(c::TEXTURE_2D, cache_tex);
                        (gl.glDisable)(c::BLEND);
                        (gl.glDrawArrays)(c::TRIANGLE_STRIP, 0, 3);
                    } else {
                        (gl.glUseProgram)(bg);
                        (gl.glUniform2f)(bg_size, w as f32, h as f32);
                        (gl.glUniform1f)(bg_t, t);
                        (gl.glUniform1f)(bg_bgr, bgr);
                        (gl.glDisable)(c::BLEND);
                        (gl.glDrawArrays)(c::TRIANGLE_STRIP, 0, 3);
                    }
                    if a.no_cards {
                        inst.clear();
                    }
                    (gl.glUseProgram)(card);
                    (gl.glUniform2f)(card_size, w as f32, h as f32);
                    (gl.glUniform1f)(card_bgr, bgr);
                    (gl.glEnable)(c::BLEND);
                    (gl.glBlendFunc)(c::ONE, c::ONE_MINUS_SRC_ALPHA);
                    (gl.glBindBuffer)(c::ARRAY_BUFFER, vbo);
                    (gl.glBufferSubData)(c::ARRAY_BUFFER, 0, (inst.len() * 4) as isize, inst.as_ptr().cast());
                    (gl.glDrawArraysInstanced)(c::TRIANGLE_STRIP, 0, 4, (inst.len() / 10) as i32);
                }
            }
        }
        if a.finish {
            // SAFETY: plain GL call.
            unsafe { (gl.glFinish)() };
        }
        let t1 = now_ns();
        screen.present(&ctx)?;
        let t2 = now_ns();
        if n_frame >= 10 {
            // Skip warm-up frames (shader compile, first allocations).
            draw.0.push(ms(t1 - t0));
            present.0.push(ms(t2 - t1));
            frame.0.push(ms(t2 - last));
        }
        last = t2;
    }
    let secs = ms(last - start) / 1000.0;
    if let Some((p, direct, client, vs)) = screen.composer_counts() {
        println!("composer {p} presents, {direct} without validate, {client} composed by the composer, vsyncs {vs}");
    }
    println!("{}", draw.line("draw"));
    println!("{}", present.line("present"));
    println!("{}", frame.line("frame"));
    if !paint_ms.is_empty() {
        println!("paint    frames that painted layers took (CPU, incl. text raster) {paint_ms:.2?} ms");
    }
    if g2.is_some() {
        println!(
            "render   {painted} layer paints over {} frames (D30 cached layers); {partial_frames} partial frames, \
             {:.1} % of the screen drawn on average, {:.0} quads and {:.0} hidden layers a frame",
            a.frames,
            100.0 * drawn_area / a.frames as f64,
            quads as f64 / a.frames as f64,
            hidden as f64 / a.frames as f64
        );
    }
    println!("fps      {:.1} over {} frames ({} instances)", a.frames as f64 / secs, a.frames, inst.len() / 10);

    if let Some(path) = a.shot {
        let mut rgba = screen.shot()?;
        if bgr > 0.5 {
            rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
        }
        std::fs::write(&path, pngw::encode(mode.width, mode.height, &rgba)).map_err(|e| e.to_string())?;
        println!("shot     {path}");
    }
    Ok(())
}
