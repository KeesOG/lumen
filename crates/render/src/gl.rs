//! The GLES 3.0 backend (D30). Every layer has a cached texture holding its paint (premultiplied, its margin
//! included) at scale 1; a frame repaints only stale caches, then draws one textured quad per visible layer.
//!
//! Pixel coordinates are used as GL window coordinates as they are (y down in Lumen's terms): the screen paths
//! read rows top first, so row 0 of every framebuffer is the top row, and cached textures follow the same rule.

use crate::{FrameStats, LayerId, Mode, Paint, Rect, Renderer, Scene};
use gles::{Context, GLint, GLuint, Gl, c};
use std::collections::HashMap;

const VS_FULL: &str = "#version 300 es
void main() { vec2 p = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0; gl_Position = vec4(p, 0.0, 1.0); }";

const FS_BACKDROP: &str = "#version 300 es
precision mediump float;
uniform vec2 u_size; uniform vec2 u_org; uniform vec3 u_top; uniform vec3 u_bottom;
uniform vec4 u_gp[4]; uniform vec3 u_gc[4];
out vec4 o;
void main() {
  vec2 uv = (gl_FragCoord.xy - u_org) / u_size;
  float ar = u_size.y / u_size.x;
  vec3 c = mix(u_top, u_bottom, uv.y);
  for (int i = 0; i < 4; i++) {
    vec2 d = (uv - u_gp[i].xy) * vec2(1.0, ar);
    c += u_gc[i] * exp(-dot(d, d) * u_gp[i].w) * u_gp[i].z;
  }
  o = vec4(c, 1.0);
}";

const FS_SKY: &str = "#version 300 es
precision mediump float;
uniform vec2 u_size; uniform vec2 u_org; uniform vec3 u_top; uniform vec3 u_bottom;
uniform vec4 u_gp[4]; uniform vec3 u_gc[4]; uniform vec4 u_band; uniform vec3 u_bc[2];
out vec4 o;
void main() {
  highp vec2 fc = gl_FragCoord.xy;
  vec2 uv = (fc - u_org) / u_size;
  float ar = u_size.y / u_size.x;
  vec3 c = mix(u_top, u_bottom, uv.y);
  for (int i = 0; i < 4; i++) {
    vec2 d = (uv - u_gp[i].xy) * vec2(1.0, ar);
    c += u_gc[i] * exp(-dot(d, d) * u_gp[i].w) * u_gp[i].z;
  }
  if (u_band.w > 0.0) {
    float x = uv.x;
    float y0 = u_band.x - 0.30 * (x - 0.5) + 0.045 * sin(x * 3.1 + u_band.y) + 0.022 * sin(x * 7.3 - u_band.z);
    float d = (uv.y - y0) * ar;
    float glow = exp(-d * d * 300.0) * 0.55 + exp(-d * d * 25.0) * 0.45;
    float along = 0.7 + 0.3 * sin(x * 4.7 + u_band.y * 1.7 - u_band.z);
    c += mix(u_bc[0], u_bc[1], x) * glow * along * u_band.w;
  }
  // Half an 8-bit step of noise: slow gradients show no bands.
  highp float n = fract(52.9829189 * fract(dot(fc, vec2(0.06711056, 0.00583715))));
  o = vec4(c + (n - 0.5) / 255.0, 1.0);
}";

const FS_CARD: &str = "#version 300 es
precision mediump float;
uniform vec2 u_org; uniform vec2 u_half; uniform float u_margin; uniform vec4 u_color; uniform vec3 u_re;
out vec4 o;
float sd(vec2 p, vec2 b, float r) { vec2 q = abs(p) - b + r; return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r; }
void main() {
  float r = u_re.x, e = u_re.y, fx = u_re.z;
  vec2 p = gl_FragCoord.xy - u_org - (u_half + u_margin);
  float gloss = 0.10 * (1.0 - (p.y + u_half.y) / (2.0 * u_half.y));
  // Inside, away from the rounded edge and its rim: the face alone (most pixels of a big card; tiles of pixels take
  // the same branch).
  vec2 q = abs(p) - u_half + max(r, 3.0);
  if (max(q.x, q.y) < 0.0 && e < 0.01) {
    // Light is added into the room a colour has left (a screen blend): a dark card gets its sheen, a light one
    // is not washed out to white.
    vec3 col = u_color.rgb + gloss * fx * (1.0 - u_color.rgb);
    o = vec4(col * u_color.a, u_color.a);
    return;
  }
  float d = sd(p, u_half, r);
  float cov = clamp(0.5 - d, 0.0, 1.0) * u_color.a;
  float sh = 0.0;
  if (e >= 0.01) {
    float ds = sd(p - vec2(0.0, e * 0.6), u_half, r);
    sh = (1.0 - smoothstep(-e * 0.5, e * 1.8, ds)) * 0.5;
  }
  float rim = 0.18 * (1.0 - smoothstep(0.0, 1.5, abs(d + 1.0)));
  vec3 col = u_color.rgb + (gloss + rim) * fx * (1.0 - u_color.rgb);
  o = vec4(col * cov, cov) + vec4(0.0, 0.0, 0.0, sh) * (1.0 - cov);
}";

/// A card's flat inside, painted apart from its edge: the face colour with its gloss, worked out per vertex (gloss is
/// linear in y) so each pixel only writes it. On the GE8320 this halves the cost of painting a big card.
const VS_FLAT: &str = "#version 300 es
uniform vec2 u_half; uniform float u_margin; uniform vec4 u_color; uniform float u_fx; uniform float u_height;
out vec4 v_col;
void main() {
  vec2 p = vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0;
  float y = (p.y + 1.0) * 0.5 * u_height - u_margin;
  float gloss = 0.10 * (1.0 - y / (2.0 * u_half.y));
  v_col = vec4((u_color.rgb + gloss * u_fx * (1.0 - u_color.rgb)) * u_color.a, u_color.a);
  gl_Position = vec4(p, 0.0, 1.0);
}";

const FS_FLAT: &str = "#version 300 es
precision mediump float;
in vec4 v_col;
out vec4 o;
void main() { o = v_col; }";

const FS_SHADOW: &str = "#version 300 es
precision mediump float;
uniform vec2 u_org; uniform vec2 u_half; uniform float u_margin; uniform vec2 u_rb; uniform float u_scale;
out vec4 o;
float sd(vec2 p, vec2 b, float r) { vec2 q = abs(p) - b + r; return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r; }
void main() {
  float r = u_rb.x, e = u_rb.y;
  float ds = sd((gl_FragCoord.xy - u_org) * u_scale - (u_half + u_margin), u_half, r);
  o = vec4(0.0, 0.0, 0.0, (1.0 - smoothstep(-e * 0.5, e * 1.8, ds)) * 0.5);
}";

const FS_TEXT: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform vec4 u_color;
in vec2 v_uv;
out vec4 o;
void main() { o = vec4(u_color.rgb * u_color.a, u_color.a) * texture(u_tex, v_uv).r; }";

const VS_COMPOSE: &str = "#version 300 es
uniform vec2 u_size;
in vec2 a_pos; in vec2 a_uv;
out vec2 v_uv;
void main() {
  v_uv = a_uv;
  gl_Position = vec4(a_pos / u_size * 2.0 - 1.0, 0.0, 1.0);
}";

const FS_COMPOSE: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform float u_opacity; uniform float u_bgr;
in vec2 v_uv;
out vec4 o;
void main() {
  vec4 t = texture(u_tex, v_uv) * u_opacity;
  o = u_bgr > 0.5 ? t.bgra : t;
}";

struct Cached {
    tex: GLuint,
    fbo: GLuint,
    /// Where the paint sits in `tex`, and its slot size in pixels.
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    /// The texture's size.
    tw: i32,
    th: i32,
    /// The shared page holding it, or None for a texture of its own.
    page: Option<usize>,
    /// Not ours: the texture of a layer's pixel memory (D66), composed straight from it; never painted or freed.
    borrowed: bool,
    version: u64,
    mode: Mode,
    /// The paint's size (layer box + margins) in pixels: the part of the texture that holds it.
    used: [f32; 2],
}

/// Small layers share page textures: on a tile-based GPU every framebuffer drawn into is a render pass with a
/// fixed cost (~1.4 ms each on the GE8320, docs/tasks/G2.md G2.6), so repainting many small layers in one page is one
/// pass instead of many. Slots sit 2 px apart, so filtering never reads a neighbour.
struct Page {
    tex: GLuint,
    fbo: GLuint,
    /// Shelf packing: the free spot on the current shelf, and that shelf's height.
    x: i32,
    y: i32,
    shelf: i32,
    /// Slots given back (x, y, w, h), reused by layers of the same size.
    free: Vec<[i32; 4]>,
}

const PAGE: i32 = 1024;
/// Layers up to this size (both sides) go into pages; bigger ones get their own texture.
const SHARED_MAX: i32 = 512;

impl Page {
    fn place(&mut self, w: i32, h: i32) -> Option<(i32, i32)> {
        if let Some(i) = self.free.iter().position(|f| f[2] == w && f[3] == h) {
            let f = self.free.swap_remove(i);
            return Some((f[0], f[1]));
        }
        if self.x + w + 2 > PAGE {
            (self.x, self.y, self.shelf) = (1, self.y + self.shelf, 0);
        }
        if self.y + h + 2 > PAGE {
            return None;
        }
        let at = (self.x, self.y);
        self.x += w + 2;
        self.shelf = self.shelf.max(h + 2);
        Some(at)
    }
}

struct Backdrop {
    prog: GLuint,
    size: GLint,
    org: GLint,
    top: GLint,
    bottom: GLint,
    gp: [GLint; 4],
    gc: [GLint; 4],
}

struct SkyProg {
    prog: GLuint,
    size: GLint,
    org: GLint,
    top: GLint,
    bottom: GLint,
    gp: [GLint; 4],
    gc: [GLint; 4],
    band: GLint,
    bc: [GLint; 2],
}

struct Card {
    prog: GLuint,
    org: GLint,
    half: GLint,
    margin: GLint,
    color: GLint,
    re: GLint,
}

struct Flat {
    prog: GLuint,
    half: GLint,
    margin: GLint,
    color: GLint,
    fx: GLint,
    height: GLint,
}

struct Shadow {
    prog: GLuint,
    org: GLint,
    half: GLint,
    margin: GLint,
    rb: GLint,
    scale: GLint,
}

struct TextProg {
    prog: GLuint,
    size: GLint,
    color: GLint,
}

/// Rasterized glyphs (D31) in one coverage texture, packed in shelves; emptied and refilled when full.
struct Atlas {
    tex: GLuint,
    size: i32,
    /// Shelf packing: the free spot on the current shelf, and that shelf's height.
    x: i32,
    y: i32,
    shelf: i32,
    /// (font, glyph, size bits, quarter-pixel x) -> where it sits, with its offsets; None for an empty glyph.
    map: HashMap<(usize, u16, u32, u8), Option<Slot>>,
    /// The texture's contents on the CPU: glyphs land here, and the changed rows go up in one upload per frame
    /// (an upload into a texture a pending draw reads makes tile-based drivers copy or wait).
    cpu: Vec<u8>,
    dirty: Option<(i32, i32)>,
}

#[derive(Clone, Copy)]
struct Slot {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    left: i32,
    top: i32,
}

const ATLAS: i32 = 1024;

impl Atlas {
    fn clear(&mut self) {
        (self.x, self.y, self.shelf) = (0, 0, 0);
        self.map.clear();
    }

    /// Room for a w x h glyph (1 px apart), or None when full.
    fn place(&mut self, w: i32, h: i32) -> Option<(i32, i32)> {
        if w + 1 > self.size || h + 1 > self.size {
            return None;
        }
        if self.x + w + 1 > self.size {
            (self.x, self.y, self.shelf) = (0, self.y + self.shelf, 0);
        }
        if self.y + h + 1 > self.size {
            return None;
        }
        let at = (self.x, self.y);
        self.x += w + 1;
        self.shelf = self.shelf.max(h + 1);
        Some(at)
    }
}

struct Compose {
    prog: GLuint,
    size: GLint,
    opacity: GLint,
    bgr: GLint,
    /// The pieces of a frame as triangles: (x, y, u, v) per vertex, one draw per layer.
    vao: GLuint,
    vbo: GLuint,
    verts: Vec<f32>,
}

/// The GLES 3.0 renderer. Belongs to the thread of its GL context.
pub struct Gles {
    gl: Gl,
    vao: GLuint,
    backdrop: Backdrop,
    sky: SkyProg,
    card: Card,
    flat: Flat,
    shadow: Shadow,
    text: TextProg,
    atlas: Atlas,
    compose: Compose,
    cache: HashMap<LayerId, Cached>,
    pages: Vec<Page>,
    /// Groups the last frame could not make ready yet (D36).
    waiting: Vec<LayerId>,
    /// Frames in a row that had layers to paint ahead and no room for any ([`PATIENCE`]).
    starved: u32,
    /// Processor time the frame to come has used before the renderer ([`Renderer::used`]), ms.
    used: f32,
}

/// What a frame can do and still be on time (D36), in screens of fresh painting: layers that don't show yet are
/// painted ahead only while the frame's work stays under this, so no frame pays for a whole window at once.
/// Measured on the cheapest phone (PowerVR GE8320 at 188 MHz, docs/BENCH.md "K1 step 2"): painting one screen of
/// cards takes 8 ms there, and a frame of 10.9 ms GPU work is shown on time, one of 12.7 ms is not: 11.6 ms.
const CAPACITY: f32 = 1.45;
/// What composing one screen of layers costs, in screens of painting (3 ms of the 8 on that phone).
const COMPOSE: f32 = 0.375;
/// What each painted layer costs beside its area, in screens of painting (0.36 ms: 22 small layers took 10.4 ms).
const EACH: f32 = 0.045;
/// Frames a layer painted ahead waits for a frame with room before it is painted all the same (so it always gets
/// there, under something that never stops moving): half a second at 60 Hz, the style's longest spring.
const PATIENCE: u32 = 30;
/// Processor time a frame may have used before its painting is decided and still have all of [`CAPACITY`], ms:
/// what a moving frame takes on that phone (toolkit 0.2–0.4 ms, the renderer's own start under 2). Time beyond
/// it comes off what is painted ahead at [`SCREEN_MS`]: the frame in which the toolkit builds a new page (4 ms
/// there) painted twelve of its hidden layers as well and was late, every time (docs/SPEED.md).
const FREE_MS: f32 = 2.0;
/// What painting one screen takes on that phone, ms ([`CAPACITY`]): turns processor time into screens.
const SCREEN_MS: f32 = 8.0;
/// What the renderer's own calls cost the processor on that phone, for each layer it paints and each it
/// composes, ms (a frame of 12 painted and 18 composed takes it 5.5 ms; moving frames of 10 to 20 composed 1
/// to 2). That GPU draws only when the frame is handed over, so this time comes before all of its work.
const PAINT_CPU_MS: f32 = 0.3;
const COMPOSE_CPU_MS: f32 = 0.1;

impl Gles {
    pub fn new(ctx: &Context) -> Result<Gles, String> {
        let gl = ctx.gl;
        let uni = |p: GLuint, n: &str| {
            // Our own names; one with a NUL would be no uniform (-1, which GL ignores on set).
            let Ok(n) = std::ffi::CString::new(n) else { return -1 };
            // SAFETY: GL call on the current context with a valid program and C string.
            unsafe { (gl.glGetUniformLocation)(p, n.as_ptr()) }
        };
        let p = ctx.program(VS_FULL, FS_BACKDROP, &[])?;
        let backdrop = Backdrop {
            prog: p,
            size: uni(p, "u_size"),
            org: uni(p, "u_org"),
            top: uni(p, "u_top"),
            bottom: uni(p, "u_bottom"),
            gp: std::array::from_fn(|i| uni(p, &format!("u_gp[{i}]"))),
            gc: std::array::from_fn(|i| uni(p, &format!("u_gc[{i}]"))),
        };
        let p = ctx.program(VS_FULL, FS_SKY, &[])?;
        let sky = SkyProg {
            prog: p,
            size: uni(p, "u_size"),
            org: uni(p, "u_org"),
            top: uni(p, "u_top"),
            bottom: uni(p, "u_bottom"),
            gp: std::array::from_fn(|i| uni(p, &format!("u_gp[{i}]"))),
            gc: std::array::from_fn(|i| uni(p, &format!("u_gc[{i}]"))),
            band: uni(p, "u_band"),
            bc: std::array::from_fn(|i| uni(p, &format!("u_bc[{i}]"))),
        };
        let p = ctx.program(VS_FULL, FS_CARD, &[])?;
        let card = Card {
            prog: p,
            org: uni(p, "u_org"),
            half: uni(p, "u_half"),
            margin: uni(p, "u_margin"),
            color: uni(p, "u_color"),
            re: uni(p, "u_re"),
        };
        let p = ctx.program(VS_FLAT, FS_FLAT, &[])?;
        let flat = Flat {
            prog: p,
            half: uni(p, "u_half"),
            margin: uni(p, "u_margin"),
            color: uni(p, "u_color"),
            fx: uni(p, "u_fx"),
            height: uni(p, "u_height"),
        };
        let p = ctx.program(VS_FULL, FS_SHADOW, &[])?;
        let shadow = Shadow {
            prog: p,
            org: uni(p, "u_org"),
            half: uni(p, "u_half"),
            margin: uni(p, "u_margin"),
            rb: uni(p, "u_rb"),
            scale: uni(p, "u_scale"),
        };
        let p = ctx.program(VS_COMPOSE, FS_TEXT, &["a_pos", "a_uv"])?;
        let text = TextProg { prog: p, size: uni(p, "u_size"), color: uni(p, "u_color") };
        let mut atex = 0;
        // SAFETY: GL calls on the current context.
        unsafe {
            (gl.glGenTextures)(1, &mut atex);
            (gl.glBindTexture)(c::TEXTURE_2D, atex);
            (gl.glTexStorage2D)(c::TEXTURE_2D, 1, c::R8, ATLAS, ATLAS);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MIN_FILTER, c::NEAREST);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MAG_FILTER, c::NEAREST);
        }
        let atlas = Atlas {
            tex: atex,
            size: ATLAS,
            x: 0,
            y: 0,
            shelf: 0,
            map: HashMap::new(),
            cpu: vec![0; (ATLAS * ATLAS) as usize],
            dirty: None,
        };
        let p = ctx.program(VS_COMPOSE, FS_COMPOSE, &["a_pos", "a_uv"])?;
        let (mut vao, mut cvao, mut vbo) = (0, 0, 0);
        // SAFETY: GL calls on the current context; the attribute layout matches `Compose::verts`.
        unsafe {
            (gl.glGenVertexArrays)(1, &mut vao);
            (gl.glGenVertexArrays)(1, &mut cvao);
            (gl.glGenBuffers)(1, &mut vbo);
            (gl.glBindVertexArray)(cvao);
            (gl.glBindBuffer)(c::ARRAY_BUFFER, vbo);
            (gl.glEnableVertexAttribArray)(0);
            (gl.glVertexAttribPointer)(0, 2, c::FLOAT, 0, 16, std::ptr::null());
            (gl.glEnableVertexAttribArray)(1);
            (gl.glVertexAttribPointer)(1, 2, c::FLOAT, 0, 16, 8 as *const _);
            (gl.glBindVertexArray)(0);
        }
        let compose = Compose {
            prog: p,
            size: uni(p, "u_size"),
            opacity: uni(p, "u_opacity"),
            bgr: uni(p, "u_bgr"),
            vao: cvao,
            vbo,
            verts: vec![],
        };
        Ok(Gles {
            gl,
            vao,
            backdrop,
            sky,
            card,
            flat,
            shadow,
            text,
            atlas,
            compose,
            cache: HashMap::new(),
            pages: vec![],
            waiting: vec![],
            starved: 0,
            used: 0.0,
        })
    }

    /// Cached textures held now.
    pub fn cached(&self) -> usize {
        self.cache.len()
    }

    /// The texture size a layer's paint needs (margin included), as drawn and as allocated.
    /// Layer pixels per cached texel. A shadow is smooth: its falloff (from -blur/2 to 1.8 blur) keeps at least 8
    /// texels at up to 4 pixels per texel, a sixteenth of the pixels to paint and to keep.
    fn texel(l: &crate::Layer) -> f32 {
        match l.paint() {
            Paint::Shadow { blur, .. } => (blur * 2.3 / 8.0).floor().clamp(1.0, 4.0),
            // The sky is soft everywhere (its sharpest feature, the band's core, has a deviation of ~7 texels at
            // 4 px each): a sixteenth of the pixels to paint each time it moves (D74).
            Paint::Sky(_) => 4.0,
            _ => 1.0,
        }
    }

    /// The texels a layer's paint uses (its margin included) and the slot it needs.
    fn extent_px(l: &crate::Layer, mode: Mode) -> ([f32; 2], i32, i32) {
        let m = l.paint().margin(mode);
        let s = Self::texel(l);
        let used = [(l.size[0] + 2.0 * m) / s, (l.size[1] + 2.0 * m) / s];
        (used, used[0].ceil().max(1.0) as i32, used[1].ceil().max(1.0) as i32)
    }

    /// Whether `id`'s cache does not hold its current paint.
    fn stale(&self, id: LayerId, l: &crate::Layer, mode: Mode) -> bool {
        let (used, _, _) = Self::extent_px(l, mode);
        !self.cache.get(&id).is_some_and(|cc| cc.version == l.version() && cc.mode == mode && cc.used == used)
    }

    /// A texture with its framebuffer, w x h, transparent.
    fn target(&self, w: i32, h: i32) -> Result<(GLuint, GLuint), String> {
        let gl = &self.gl;
        let (mut tex, mut fbo) = (0, 0);
        // SAFETY: GL calls on the current context with valid names and sizes.
        unsafe {
            (gl.glGenTextures)(1, &mut tex);
            (gl.glBindTexture)(c::TEXTURE_2D, tex);
            (gl.glTexStorage2D)(c::TEXTURE_2D, 1, c::RGBA8, w, h);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MIN_FILTER, c::LINEAR);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MAG_FILTER, c::LINEAR);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_WRAP_S, c::CLAMP_TO_EDGE);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_WRAP_T, c::CLAMP_TO_EDGE);
            (gl.glGenFramebuffers)(1, &mut fbo);
            (gl.glBindFramebuffer)(c::FRAMEBUFFER, fbo);
            (gl.glFramebufferTexture2D)(c::FRAMEBUFFER, c::COLOR_ATTACHMENT0, c::TEXTURE_2D, tex, 0);
            if (gl.glCheckFramebufferStatus)(c::FRAMEBUFFER) != c::FRAMEBUFFER_COMPLETE {
                (gl.glDeleteFramebuffers)(1, &fbo);
                (gl.glDeleteTextures)(1, &tex);
                return Err(format!("layer cache {w}x{h}: framebuffer incomplete"));
            }
        }
        // Not cleared here: every slot is cleared (with its border) when painted, and only slots are ever sampled. A
        // clear now would be a render pass of its own (~1.4 ms on the GE8320).
        Ok((tex, fbo))
    }

    /// Gives a cache's storage back: its page slot, or its own texture.
    fn release(&mut self, cc: &Cached) {
        if cc.borrowed {
            return;
        }
        match cc.page {
            Some(p) => {
                if let Some(page) = self.pages.get_mut(p) {
                    page.free.push([cc.x, cc.y, cc.w, cc.h]);
                }
            }
            None => free(&self.gl, cc.tex, cc.fbo),
        }
    }

    /// Makes room for `id`'s paint (a page slot for small layers); its contents are stale until painted.
    fn place(&mut self, id: LayerId, l: &crate::Layer, mode: Mode) -> Result<(), String> {
        let (used, w, h) = Self::extent_px(l, mode);
        // Pixels the GPU reads as they are (D66): the frame's own texture is the layer's cache.
        let own = match l.paint() {
            Paint::Pixels(p) => p.memory.texture().map(|(tex, texels)| (tex, texels, p.height)),
            _ => None,
        };
        if let Some((tex, texels, rows)) = own {
            if let Some(old) = self.cache.remove(&id) {
                self.release(&old);
            }
            let (tw, th) = (texels.min(i32::MAX as u32) as i32, rows.min(i32::MAX as u32) as i32);
            let cc =
                Cached { tex, fbo: 0, x: 0, y: 0, w, h, tw, th, page: None, borrowed: true, version: 0, mode, used };
            self.cache.insert(id, cc);
            return Ok(());
        }
        if self.cache.get(&id).is_some_and(|cc| cc.w == w && cc.h == h && !cc.borrowed) {
            return Ok(());
        }
        if let Some(old) = self.cache.remove(&id) {
            self.release(&old);
        }
        // Short layers share pages however wide (a label across the screen); a page is one render pass for them all.
        let cc = if w <= PAGE - 2 && h <= SHARED_MAX {
            let found = self.pages.iter_mut().enumerate().find_map(|(i, p)| p.place(w, h).map(|xy| (i, xy)));
            let (i, (x, y)) = match found {
                Some(at) => at,
                None => {
                    let (tex, fbo) = self.target(PAGE, PAGE)?;
                    let mut p = Page { tex, fbo, x: 1, y: 1, shelf: 0, free: vec![] };
                    let Some(xy) = p.place(w, h) else {
                        free(&self.gl, tex, fbo);
                        return Err(format!("a {w}x{h} layer does not fit an empty page"));
                    };
                    self.pages.push(p);
                    (self.pages.len() - 1, xy)
                }
            };
            let Some(p) = self.pages.get(i) else { return Err("page lost".into()) };
            let (tex, fbo) = (p.tex, p.fbo);
            Cached { tex, fbo, x, y, w, h, tw: PAGE, th: PAGE, page: Some(i), borrowed: false, version: 0, mode, used }
        } else {
            let (tex, fbo) = self.target(w, h)?;
            Cached { tex, fbo, x: 0, y: 0, w, h, tw: w, th: h, page: None, borrowed: false, version: 0, mode, used }
        };
        self.cache.insert(id, cc);
        Ok(())
    }

    /// Paints `id` into its place (made by `place`), unless `bound` is already its framebuffer.
    fn paint(
        &mut self,
        id: LayerId,
        l: &crate::Layer,
        mode: Mode,
        glyphs: &mut HashMap<LayerId, Vec<Quad>>,
        bound: &mut GLuint,
    ) {
        let (used, w, h) = Self::extent_px(l, mode);
        let m = l.paint().margin(mode);
        let gl = self.gl;
        let Some(cc) = self.cache.get_mut(&id) else { return }; // `place` ran first in the same frame.
        cc.version = l.version();
        cc.mode = mode;
        cc.used = used;
        if cc.borrowed {
            return; // Already its pixels (D66).
        }
        let (x, y, tw, th, tex) = (cc.x, cc.y, cc.tw, cc.th, cc.tex);
        let org = (x as f32, y as f32);
        // SAFETY: GL calls on the current context; the slot lies inside the bound texture.
        unsafe {
            if *bound != cc.fbo {
                (gl.glBindFramebuffer)(c::FRAMEBUFFER, cc.fbo);
                *bound = cc.fbo;
            }
            // The slot and its 1 px border clear; drawing stays in the slot.
            let (x0, y0) = ((x - 1).max(0), (y - 1).max(0));
            (gl.glEnable)(c::SCISSOR_TEST);
            (gl.glScissor)(x0, y0, (x + w + 1).min(tw) - x0, (y + h + 1).min(th) - y0);
            (gl.glClearColor)(0.0, 0.0, 0.0, 0.0);
            (gl.glClear)(c::COLOR_BUFFER_BIT);
            (gl.glDisable)(c::SCISSOR_TEST);
            // A sky goes on past its edges (its shader continues it): painted over the border too, a scaled-up
            // cache blends sky with sky at the screen's edge, never with the transparent border.
            if matches!(l.paint(), Paint::Sky(_)) {
                (gl.glEnable)(c::SCISSOR_TEST);
                (gl.glViewport)(x - 1, y - 1, w + 2, h + 2);
            } else {
                (gl.glViewport)(x, y, w, h);
            }
            (gl.glDisable)(c::BLEND);
            (gl.glBindVertexArray)(self.vao);
        }
        let fx = if mode == Mode::Beautiful { 1.0 } else { 0.0 };
        // SAFETY: GL calls on the current context; the uniforms belong to the bound programs.
        unsafe {
            match l.paint() {
                Paint::Backdrop { top, bottom, glows } => {
                    let b = &self.backdrop;
                    (gl.glUseProgram)(b.prog);
                    (gl.glUniform2f)(b.size, used[0], used[1]);
                    (gl.glUniform2f)(b.org, org.0, org.1);
                    (gl.glUniform3f)(b.top, top[0], top[1], top[2]);
                    (gl.glUniform3f)(b.bottom, bottom[0], bottom[1], bottom[2]);
                    for (i, (gp, gc)) in b.gp.iter().zip(&b.gc).enumerate() {
                        let g = glows.get(i).filter(|_| mode == Mode::Beautiful);
                        let (at, col, s, f) =
                            g.map_or(([0.0; 2], [0.0; 3], 0.0, 1.0), |g| (g.at, g.color, g.strength, g.falloff));
                        (gl.glUniform4f)(*gp, at[0], at[1], s, f);
                        (gl.glUniform3f)(*gc, col[0], col[1], col[2]);
                    }
                }
                Paint::Sky(sky) => {
                    let k = &self.sky;
                    let on = mode == Mode::Beautiful;
                    (gl.glUseProgram)(k.prog);
                    (gl.glUniform2f)(k.size, used[0], used[1]);
                    (gl.glUniform2f)(k.org, org.0, org.1);
                    (gl.glUniform3f)(k.top, sky.top[0], sky.top[1], sky.top[2]);
                    (gl.glUniform3f)(k.bottom, sky.bottom[0], sky.bottom[1], sky.bottom[2]);
                    for ((gp, gc), g) in k.gp.iter().zip(&k.gc).zip(&sky.glows) {
                        let s = if on { g.strength } else { 0.0 };
                        (gl.glUniform4f)(*gp, g.at[0], g.at[1], s, g.falloff);
                        (gl.glUniform3f)(*gc, g.color[0], g.color[1], g.color[2]);
                    }
                    let b = &sky.band;
                    (gl.glUniform4f)(k.band, b.y, b.phase[0], b.phase[1], if on { b.strength } else { 0.0 });
                    for (bc, col) in k.bc.iter().zip(&b.colors) {
                        (gl.glUniform3f)(*bc, col[0], col[1], col[2]);
                    }
                }
                Paint::Card { color, radius, elevation } => {
                    let k = &self.card;
                    let e = if mode == Mode::Beautiful { *elevation } else { 0.0 };
                    // A corner is rounded by at most half the shorter side (a pill, a circle: the style's `Full`).
                    let radius = &radius.min(l.size[0].min(l.size[1]) * 0.5);
                    (gl.glUseProgram)(k.prog);
                    (gl.glUniform2f)(k.org, org.0, org.1);
                    (gl.glUniform2f)(k.half, l.size[0] * 0.5, l.size[1] * 0.5);
                    (gl.glUniform1f)(k.margin, m);
                    (gl.glUniform4f)(k.color, color[0], color[1], color[2], color[3]);
                    (gl.glUniform3f)(k.re, *radius, e, fx);
                    // Without a shadow of its own, a card's inside (past the rounded edge and the rim) is flat: the
                    // card shader paints only the ring of four bands around it, a flat fill the rest.
                    let inset = (m + radius.max(3.0)).ceil() as i32;
                    let (iw, ih) = (w - 2 * inset, h - 2 * inset);
                    if e < 0.01 && iw > 0 && ih > 0 {
                        (gl.glEnable)(c::SCISSOR_TEST);
                        let bands = [
                            (x, y, w, inset),
                            (x, y + h - inset, w, inset),
                            (x, y + inset, inset, ih),
                            (x + w - inset, y + inset, inset, ih),
                        ];
                        for (bx, by, bw, bh) in bands {
                            (gl.glScissor)(bx, by, bw, bh);
                            (gl.glDrawArrays)(c::TRIANGLE_STRIP, 0, 3);
                        }
                        let f = &self.flat;
                        (gl.glUseProgram)(f.prog);
                        (gl.glUniform2f)(f.half, l.size[0] * 0.5, l.size[1] * 0.5);
                        (gl.glUniform1f)(f.margin, m);
                        (gl.glUniform4f)(f.color, color[0], color[1], color[2], color[3]);
                        (gl.glUniform1f)(f.fx, fx);
                        (gl.glUniform1f)(f.height, h as f32);
                        (gl.glScissor)(x + inset, y + inset, iw, ih);
                        (gl.glDrawArrays)(c::TRIANGLE_STRIP, 0, 3);
                        (gl.glDisable)(c::SCISSOR_TEST);
                        return;
                    }
                }
                Paint::Shadow { radius, blur } => {
                    let k = &self.shadow;
                    let radius = &radius.min(l.size[0].min(l.size[1]) * 0.5);
                    (gl.glUseProgram)(k.prog);
                    (gl.glUniform2f)(k.org, org.0, org.1);
                    (gl.glUniform2f)(k.half, l.size[0] * 0.5, l.size[1] * 0.5);
                    (gl.glUniform1f)(k.margin, m);
                    (gl.glUniform2f)(k.rb, *radius, *blur);
                    (gl.glUniform1f)(k.scale, Self::texel(l));
                }
                Paint::Text { color, .. } => {
                    let quads = glyphs.remove(&id).unwrap_or_default();
                    self.draw_text(&quads, *color, [w, h]);
                    return;
                }
                // Painted from its members by `paint_group`.
                Paint::Group => return,
                Paint::Pixels(p) => {
                    // Checked: the memory holds the whole frame; rows are `p.width` pixels long.
                    if p.frame_bytes().is_some() {
                        let (pw, ph) = ((p.width as i32).min(w), (p.height as i32).min(h));
                        (gl.glBindTexture)(c::TEXTURE_2D, tex);
                        (gl.glPixelStorei)(c::UNPACK_ALIGNMENT, 4);
                        // Rows are the frame's width apart; set only when the slot cuts them (it costs nothing
                        // either way, measured on the GE8320, but the default is the plain path).
                        let cut = pw != p.width as i32;
                        if cut {
                            (gl.glPixelStorei)(c::UNPACK_ROW_LENGTH, p.width as i32);
                        }
                        let at = p.memory.bytes().0.cast();
                        (gl.glTexSubImage2D)(c::TEXTURE_2D, 0, x, y, pw, ph, c::RGBA, c::UNSIGNED_BYTE, at);
                        if cut {
                            (gl.glPixelStorei)(c::UNPACK_ROW_LENGTH, 0);
                        }
                    }
                    return;
                }
            }
            (gl.glDrawArrays)(c::TRIANGLE_STRIP, 0, 3);
            (gl.glDisable)(c::SCISSOR_TEST);
        }
    }

    /// Paints group `id` (placed) from its members' caches: each composed into the group's slot where it lies in
    /// the group's box, with its own opacity and clip (D35). `version` is what the cache then holds.
    fn paint_group(
        &mut self,
        id: LayerId,
        g: &crate::Layer,
        members: &[(LayerId, &crate::Layer)],
        version: u64,
        mode: Mode,
    ) {
        let gl = self.gl;
        let (used, _, _) = Self::extent_px(g, mode);
        let Some(cc) = self.cache.get_mut(&id) else { return }; // `place` ran first in the same frame.
        (cc.version, cc.mode, cc.used) = (version, mode, used);
        let (x, y, w, h, tw, th, fbo) = (cc.x, cc.y, cc.w, cc.h, cc.tw, cc.th, cc.fbo);
        let boxed = Rect::new(g.at[0], g.at[1], g.size[0], g.size[1]);
        let (dx, dy) = (x as f32 - g.at[0], y as f32 - g.at[1]);
        let k = &mut self.compose;
        k.verts.clear();
        let mut draws = vec![];
        for (m, ml) in members {
            let Some(mc) = self.cache.get(m) else { continue };
            let e = ml.extent(mode);
            let p = ml.shown(mode).intersect(&boxed);
            if p.is_empty() || e.is_empty() {
                continue;
            }
            let (su, sv) = (mc.used[0] / e.w / mc.tw as f32, mc.used[1] / e.h / mc.th as f32);
            let (ou, ov) = (mc.x as f32 / mc.tw as f32, mc.y as f32 / mc.th as f32);
            let (u0, v0) = (ou + (p.x - e.x) * su, ov + (p.y - e.y) * sv);
            let (u1, v1) = (u0 + p.w * su, v0 + p.h * sv);
            let (x0, y0, x1, y1) = (p.x + dx, p.y + dy, p.x + p.w + dx, p.y + p.h + dy);
            let first = k.verts.len() / 4;
            #[rustfmt::skip]
            k.verts.extend_from_slice(&[
                x0, y0, u0, v0,  x1, y0, u1, v0,  x0, y1, u0, v1,
                x1, y0, u1, v0,  x1, y1, u1, v1,  x0, y1, u0, v1,
            ]);
            draws.push((mc.tex, ml.opacity, first as i32));
        }
        // SAFETY: GL calls on the current context; the slot lies inside the bound texture and the vertex data
        // outlives the upload.
        unsafe {
            (gl.glBindFramebuffer)(c::FRAMEBUFFER, fbo);
            let (x0, y0) = ((x - 1).max(0), (y - 1).max(0));
            (gl.glEnable)(c::SCISSOR_TEST);
            (gl.glScissor)(x0, y0, (x + w + 1).min(tw) - x0, (y + h + 1).min(th) - y0);
            (gl.glClearColor)(0.0, 0.0, 0.0, 0.0);
            (gl.glClear)(c::COLOR_BUFFER_BIT);
            (gl.glScissor)(x, y, w, h);
            (gl.glViewport)(0, 0, tw, th);
            (gl.glBindVertexArray)(k.vao);
            (gl.glBindBuffer)(c::ARRAY_BUFFER, k.vbo);
            let bytes = (k.verts.len() * 4) as isize;
            (gl.glBufferData)(c::ARRAY_BUFFER, bytes, k.verts.as_ptr().cast(), c::STREAM_DRAW);
            (gl.glUseProgram)(k.prog);
            (gl.glUniform2f)(k.size, tw as f32, th as f32);
            (gl.glUniform1f)(k.bgr, 0.0);
            (gl.glEnable)(c::BLEND);
            (gl.glBlendFunc)(c::ONE, c::ONE_MINUS_SRC_ALPHA);
            for (tex, opacity, first) in draws {
                (gl.glBindTexture)(c::TEXTURE_2D, tex);
                (gl.glUniform1f)(k.opacity, opacity);
                (gl.glDrawArrays)(c::TRIANGLES, first, 6);
            }
            (gl.glDisable)(c::SCISSOR_TEST);
            (gl.glBindVertexArray)(0);
        }
    }
}

fn free(gl: &Gl, tex: GLuint, fbo: GLuint) {
    // SAFETY: names this backend created.
    unsafe {
        (gl.glDeleteFramebuffers)(1, &fbo);
        (gl.glDeleteTextures)(1, &tex);
    }
}

/// A glyph quad: x, y, w, h in the layer; the atlas slot's x, y.
type Quad = [f32; 6];

impl Gles {
    /// The quads of a text paint in a `bx` box, its glyphs put into the atlas's CPU copy; None if the atlas is full.
    fn glyph_quads(&mut self, paint: &Paint, bx: [f32; 2]) -> Option<Vec<Quad>> {
        let Paint::Text { text, font, size, align, .. } = paint else { return Some(vec![]) };
        let lay = text::layout(&font.0, text, *size, bx[0]);
        let mut quads = vec![];
        for line in &lay.lines {
            let shift = match align {
                crate::Align::Start => 0.0,
                crate::Align::Center => ((bx[0] - line.width) * 0.5).max(0.0),
                crate::Align::End => (bx[0] - line.width).max(0.0),
            };
            for g in &line.glyphs {
                // Quarter-pixel placement across, whole pixels down (baselines are whole).
                let x = ((g.x + shift) * 4.0).floor() / 4.0;
                let q = (x.fract() * 4.0) as u8;
                let key = (font.key(), g.id, size.to_bits(), q);
                let slot = match self.atlas.map.get(&key) {
                    Some(s) => *s,
                    None => {
                        let b = text::rasterize(&font.0, g.id, *size, q as f32 / 4.0);
                        let slot = if b.data.is_empty() {
                            None
                        } else {
                            let (w, h) = (b.width as i32, b.height as i32);
                            let (ax, ay) = self.atlas.place(w, h)?;
                            let n = self.atlas.size as usize;
                            for (row, src) in b.data.chunks(b.width).enumerate() {
                                let at = (ay as usize + row) * n + ax as usize;
                                // Inside: `place` gave a slot of the glyph's size within the atlas.
                                if let Some(dst) = self.atlas.cpu.get_mut(at..at + src.len()) {
                                    dst.copy_from_slice(src);
                                }
                            }
                            let d = self.atlas.dirty.get_or_insert((ay, ay + h));
                            *d = (d.0.min(ay), d.1.max(ay + h));
                            Some(Slot { x: ax, y: ay, w, h, left: b.left, top: b.top })
                        };
                        self.atlas.map.insert(key, slot);
                        slot
                    }
                };
                if let Some(sl) = slot {
                    let (px, py) = (x.floor() + sl.left as f32, g.y + sl.top as f32);
                    quads.push([px, py, sl.w as f32, sl.h as f32, sl.x as f32, sl.y as f32]);
                }
            }
        }
        Some(quads)
    }

    /// Glyph quads for every text layer about to be painted; glyphs rasterized first and uploaded in one go, so no
    /// upload lands between draws that read the atlas. A full atlas is emptied once and all of them redone.
    fn prepare_text(
        &mut self,
        layers: &[(LayerId, &crate::Layer)],
        mode: Mode,
    ) -> Result<HashMap<LayerId, Vec<Quad>>, String> {
        let stale: Vec<_> = layers
            .iter()
            .filter(|(id, l)| matches!(l.paint(), Paint::Text { .. }) && self.stale(*id, l, mode))
            .collect();
        let mut out = HashMap::new();
        for attempt in 0..2 {
            out.clear();
            let mut full = false;
            for (id, l) in &stale {
                match self.glyph_quads(l.paint(), l.size) {
                    Some(q) => {
                        out.insert(*id, q);
                    }
                    None => {
                        full = true;
                        break;
                    }
                }
            }
            if !full {
                break;
            }
            if attempt == 1 {
                return Err("the text of one frame does not fit the glyph atlas".into());
            }
            self.atlas.clear();
        }
        Ok(out)
    }

    /// Sends the glyphs rasterized since the last upload to the atlas texture, in one upload.
    fn upload_atlas(&mut self) {
        if let Some((y0, y1)) = self.atlas.dirty.take() {
            let n = self.atlas.size;
            let rows = (y0 * n) as usize..(y1 * n) as usize;
            let Some(rows) = self.atlas.cpu.get(rows) else { return };
            // SAFETY: the atlas texture is this backend's; `rows` is checked to hold n * (y1 - y0) bytes.
            unsafe {
                let gl = &self.gl;
                (gl.glBindTexture)(c::TEXTURE_2D, self.atlas.tex);
                (gl.glPixelStorei)(c::UNPACK_ALIGNMENT, 1);
                (gl.glTexSubImage2D)(
                    c::TEXTURE_2D,
                    0,
                    0,
                    y0,
                    n,
                    y1 - y0,
                    c::RED,
                    c::UNSIGNED_BYTE,
                    rows.as_ptr().cast(),
                );
            }
        }
    }

    /// Draws glyph quads in `color` into the bound layer framebuffer (`tex` its size).
    fn draw_text(&self, quads: &[Quad], color: [f32; 4], tex: [i32; 2]) {
        let a = self.atlas.size as f32;
        let mut v: Vec<f32> = Vec::with_capacity(quads.len() * 24);
        for q in quads {
            let (x0, y0, x1, y1) = (q[0], q[1], q[0] + q[2], q[1] + q[3]);
            let (u0, v0, u1, v1) = (q[4] / a, q[5] / a, (q[4] + q[2]) / a, (q[5] + q[3]) / a);
            #[rustfmt::skip]
            v.extend_from_slice(&[
                x0, y0, u0, v0,  x1, y0, u1, v0,  x0, y1, u0, v1,
                x1, y0, u1, v0,  x1, y1, u1, v1,  x0, y1, u0, v1,
            ]);
        }
        let gl = &self.gl;
        let k = &self.text;
        // SAFETY: GL calls on the current context; the layer framebuffer is bound by the caller, buffers and
        // programs are this backend's, `v` outlives the upload.
        unsafe {
            (gl.glEnable)(c::BLEND);
            (gl.glBlendFunc)(c::ONE, c::ONE_MINUS_SRC_ALPHA);
            (gl.glUseProgram)(k.prog);
            (gl.glUniform2f)(k.size, tex[0] as f32, tex[1] as f32);
            (gl.glUniform4f)(k.color, color[0], color[1], color[2], color[3]);
            (gl.glBindTexture)(c::TEXTURE_2D, self.atlas.tex);
            (gl.glBindVertexArray)(self.compose.vao);
            (gl.glBindBuffer)(c::ARRAY_BUFFER, self.compose.vbo);
            (gl.glBufferData)(c::ARRAY_BUFFER, (v.len() * 4) as isize, v.as_ptr().cast(), c::STREAM_DRAW);
            (gl.glDrawArrays)(c::TRIANGLES, 0, (v.len() / 4) as i32);
            (gl.glBindVertexArray)(0);
            (gl.glDisable)(c::BLEND);
        }
    }
}

impl Drop for Gles {
    fn drop(&mut self) {
        for cc in self.cache.values().filter(|cc| cc.page.is_none()) {
            free(&self.gl, cc.tex, cc.fbo);
        }
        for p in &self.pages {
            free(&self.gl, p.tex, p.fbo);
        }
        // SAFETY: this backend's buffer and atlas texture, on its context.
        unsafe {
            (self.gl.glDeleteBuffers)(1, &self.compose.vbo);
            (self.gl.glDeleteTextures)(1, &self.atlas.tex);
        }
    }
}

impl Renderer for Gles {
    fn waiting(&self) -> &[LayerId] {
        &self.waiting
    }

    fn used(&mut self, ms: f32) {
        self.used = if ms.is_finite() { ms.max(0.0) } else { 0.0 };
    }

    fn frame(
        &mut self,
        scene: &Scene,
        target: u32,
        size: [u32; 2],
        bgr: bool,
        clip: Option<&[Rect]>,
    ) -> Result<FrameStats, String> {
        let mut stats = FrameStats::default();
        let (began, before) = (std::time::Instant::now(), std::mem::take(&mut self.used));
        // Caches of removed layers go.
        let gl = self.gl;
        let gone: Vec<LayerId> = self.cache.keys().filter(|id| scene.get(**id).is_none()).copied().collect();
        for id in gone {
            if let Some(cc) = self.cache.remove(&id) {
                self.release(&cc);
            }
        }
        let screen = Rect::new(0.0, 0.0, size[0] as f32, size[1] as f32);
        // Layers on screen. Those still transparent are painted too, though not composed: a view that fades in is
        // painted on the frame it is added (at opacity 0, which damages nothing) and only composed from the next, so
        // no frame pays for painting a big layer and composing everything over it.
        let shown: Vec<(LayerId, &crate::Layer, Rect)> = scene
            .layers()
            .filter(|(_, l)| l.paint().shown(scene.mode))
            .map(|(id, l)| (id, l, l.extent(scene.mode)))
            .filter(|(_, l, _)| l.shown(scene.mode).intersects(&screen))
            .collect();
        // What to paint (D36). What shows now is painted now: a layer composed on its own, and the members of a
        // showing group whose cache is out of date (it is made from them at once). Everything else that is stale
        // shows later (transparent, not live, in a group still hidden): it is painted ahead, back to front, while
        // the frame has room beside what it composes and paints anyway ([`CAPACITY`]).
        let is_group = |l: &crate::Layer| matches!(l.paint(), Paint::Group);
        let showing = |l: &crate::Layer| l.opacity > 0.0 && l.live;
        let current = |me: &Self, id: LayerId, l: &crate::Layer| {
            let (used, _, _) = Self::extent_px(l, scene.mode);
            let version = scene.version_of(id, l);
            me.cache.get(&id).is_some_and(|cc| cc.version == version && cc.mode == scene.mode && cc.used == used)
        };
        let urgent: std::collections::HashSet<LayerId> = shown
            .iter()
            .filter(|(id, l, _)| is_group(l) && showing(l) && !current(self, *id, l))
            .flat_map(|(id, l, _)| scene.drawn_members(*id, l).map(|(m, _)| m))
            .collect();
        // A layer's area in screens; what painting it costs.
        let area = |e: &Rect| e.w * e.h / (screen.w * screen.h).max(1.0);
        let cost = |e: &Rect| area(e) + EACH;
        // What this frame composes whatever is painted: every showing layer's part inside the damage (an
        // estimate from above: parts an opaque layer hides are counted too).
        let damage: Vec<Rect> = clip.map_or(vec![screen], |c| c.iter().map(|r| r.intersect(&screen)).collect());
        let composing: f32 = shown
            .iter()
            .filter(|(_, l, _)| showing(l) && !scene.grouped(l))
            .map(|(_, l, _)| {
                let s = l.shown(scene.mode).intersect(&screen);
                damage.iter().map(|d| area(&s.intersect(d)).max(0.0)).sum::<f32>()
            })
            .sum();
        let mut spent = composing * COMPOSE;
        let fits = |spent: f32, c: f32| spent + c <= CAPACITY;
        let mut stale: Vec<(LayerId, &crate::Layer, Rect)> = vec![];
        let mut ahead: Vec<(LayerId, &crate::Layer, Rect)> = vec![];
        for &(id, l, e) in &shown {
            if is_group(l) || !self.stale(id, l, scene.mode) {
                continue;
            }
            if (showing(l) && !scene.grouped(l)) || urgent.contains(&id) {
                spent += cost(&e);
                stale.push((id, l, e));
            } else {
                ahead.push((id, l, e));
            }
        }
        // Text is laid out and its new glyphs drawn on the processor, for what this frame paints only: first
        // what shows, then each layer painted ahead while the frame has room (what new glyphs cost is not
        // known before: opening a page of 24 lines of text took 11.8 ms in one frame on the cheapest phone).
        let must: Vec<(LayerId, &crate::Layer)> = stale.iter().map(|&(id, l, _)| (id, l)).collect();
        let mut glyphs = self.prepare_text(&must, scene.mode)?;
        // The processor time comes off the room for them: what the frame has used so far (read again before
        // each layer, since text new to the atlas costs time nobody knows beforehand) and what the renderer's
        // calls for this frame's layers will still take.
        let showing_now = shown.iter().filter(|(_, l, _)| showing(l) && !scene.grouped(l)).count();
        let used = |began: std::time::Instant, painting: usize| {
            let calls = PAINT_CPU_MS * painting as f32 + COMPOSE_CPU_MS * showing_now as f32;
            ((before + began.elapsed().as_secs_f32() * 1000.0 + calls - FREE_MS).max(0.0)) / SCREEN_MS
        };
        // Hidden layers this frame has no room for: they wait, and so does what shows them (a colour change).
        // One that has waited out its patience is painted all the same, alone.
        let mut left = vec![];
        let mut got = 0;
        for (n, &(id, l, e)) in ahead.iter().enumerate() {
            let c = cost(&e);
            if !fits(spent + used(began, stale.len().saturating_add(1)), c) && !(got == 0 && self.starved >= PATIENCE) {
                left.extend(ahead.iter().skip(n).map(|a| a.0));
                break;
            }
            if matches!(l.paint(), Paint::Text { .. }) {
                let mut quads = self.glyph_quads(l.paint(), l.size);
                // The atlas is full: emptied and filled anew if no text of this frame is in it yet; else this
                // layer waits for the next frame.
                if quads.is_none() && glyphs.is_empty() {
                    self.atlas.clear();
                    quads = self.glyph_quads(l.paint(), l.size);
                    if quads.is_none() {
                        return Err("the text of one layer does not fit the glyph atlas".into());
                    }
                }
                let Some(q) = quads else {
                    left.extend(ahead.iter().skip(n).map(|a| a.0));
                    break;
                };
                glyphs.insert(id, q);
            }
            (spent, got) = (spent + c, got + 1);
            stale.push((id, l, e));
        }
        self.upload_atlas();
        let mut hungry = !ahead.is_empty() && got == 0;
        // Stale layers get their place first, then are painted grouped by texture: one render pass per page.
        for &(id, l, _) in &stale {
            self.place(id, l, scene.mode)?;
        }
        stale.sort_by_key(|&(id, _, _)| self.cache.get(&id).map_or(0, |cc| cc.fbo));
        let mut bound = 0;
        for &(id, l, _) in &stale {
            self.paint(id, l, scene.mode, &mut glyphs, &mut bound);
        }
        stats.painted += stale.len() as u32;
        // Groups (D35), from their members' caches once all are painted: a showing one at once, a hidden one ahead
        // while the budget lasts. The rest wait, and the toolkit holds their fade until they are ready.
        let mut ready = std::collections::HashSet::new();
        self.waiting.clear();
        let layers_left = left.len();
        self.waiting.extend(left);
        for &(id, l, e) in shown.iter().filter(|(_, l, _)| is_group(l)) {
            if current(self, id, l) {
                ready.insert(id);
                continue;
            }
            // Only the members it draws (inside its box, which is cut to the screen) are waited for.
            let members: Vec<_> = scene.drawn_members(id, l).collect();
            let complete = members.iter().all(|(m, ml)| !self.stale(*m, ml, scene.mode));
            // A hidden group is made from its members (drawn into its cache, a screen of it costs as a screen of
            // painting on that phone) when the frame has room, or has had none for too long.
            let c = cost(&e);
            if !showing(l) && complete && !fits(spent, c) && self.starved < PATIENCE {
                hungry = true;
            }
            if !showing(l) && (!complete || (!fits(spent, c) && self.starved < PATIENCE)) {
                self.waiting.push(id);
                continue;
            }
            spent += c;
            self.place(id, l, scene.mode)?;
            self.paint_group(id, l, &members, scene.version_of(id, l), scene.mode);
            stats.painted += 1;
            ready.insert(id);
        }
        stats.waiting = (self.waiting.len() - layers_left) as u32;
        self.starved = if hungry { self.starved.saturating_add(1) } else { 0 };
        // A group that isn't live yet but is painted, at opacity and scale 1 (one leaving, on the frame of its
        // removal), shows exactly its members' pixels: it is composed in their place, one layer for all of them.
        let stands_in: std::collections::HashSet<LayerId> = shown
            .iter()
            .filter(|(id, l, _)| is_group(l) && !l.live && l.opacity >= 1.0 && l.scale == 1.0 && ready.contains(id))
            .map(|(id, _, _)| *id)
            .collect();
        // Composed: what shows (members of a live group show through it; a group only when live and painted).
        let visible: Vec<_> = shown
            .into_iter()
            .filter(|(id, l, _)| {
                let instead = l.group.is_some_and(|g| stands_in.contains(&g));
                l.opacity > 0.0
                    && (l.live || stands_in.contains(id))
                    && !scene.grouped(l)
                    && !instead
                    && (!is_group(l) || ready.contains(id))
            })
            .collect();
        let whole = [screen];
        let clips: Vec<Rect> =
            clip.unwrap_or(&whole).iter().map(|r| r.intersect(&screen).snapped()).filter(|r| !r.is_empty()).collect();
        // The pieces of every layer: its part inside each clip (clips never overlap), left out where an opaque layer
        // above hides all of it. Never cut around a cover: on a tile-based GPU (PowerVR GE8320) the cut pieces cost
        // more than the hidden pixels they save (docs/tasks/G2.md, G2.4).
        // A group standing in for its members shows their pixels, so it hides what they hide.
        let covers: Vec<Option<Rect>> = visible
            .iter()
            .map(|(id, l, _)| if stands_in.contains(id) { scene.members_cover(*id, l) } else { scene.cover_of(*id, l) })
            .collect();
        let k = &mut self.compose;
        k.verts.clear();
        let mut draws = vec![]; // (visible index, first vertex, vertices)
        for (i, (id, l, e)) in visible.iter().enumerate() {
            let first = k.verts.len() / 4;
            let Some(cc) = self.cache.get(id) else { continue }; // Placed above, or a group that is ready.
            let above = covers.get(i + 1..).unwrap_or_default();
            // Texels per screen pixel, and the slot's corner, in texture units.
            let (su, sv) = (cc.used[0] / e.w / cc.tw as f32, cc.used[1] / e.h / cc.th as f32);
            let (ou, ov) = (cc.x as f32 / cc.tw as f32, cc.y as f32 / cc.th as f32);
            let shown = l.shown(scene.mode);
            for r in clips.iter().filter(|r| shown.intersects(r)) {
                let p = shown.intersect(r);
                if above.iter().flatten().any(|c| c.contains(&p)) {
                    stats.hidden += 1;
                    continue;
                }
                stats.pieces += 1;
                {
                    let (u0, v0) = (ou + (p.x - e.x) * su, ov + (p.y - e.y) * sv);
                    let (u1, v1) = (u0 + p.w * su, v0 + p.h * sv);
                    let (x1, y1) = (p.x + p.w, p.y + p.h);
                    #[rustfmt::skip]
                    k.verts.extend_from_slice(&[
                        p.x, p.y, u0, v0,  x1, p.y, u1, v0,  p.x, y1, u0, v1,
                        x1, p.y, u1, v0,  x1, y1, u1, v1,  p.x, y1, u0, v1,
                    ]);
                }
            }
            let n = k.verts.len() / 4 - first;
            if n > 0 {
                draws.push((i, first as i32, n as i32));
                stats.composed += 1;
            }
        }
        // SAFETY: GL calls on the current context; textures, buffers and programs are this backend's, and the
        // vertex data outlives the upload.
        unsafe {
            (gl.glBindFramebuffer)(c::FRAMEBUFFER, target);
            (gl.glViewport)(0, 0, size[0] as i32, size[1] as i32);
            if clip.is_some() {
                (gl.glEnable)(c::SCISSOR_TEST);
            }
            (gl.glClearColor)(0.0, 0.0, 0.0, 1.0);
            for r in &clips {
                (gl.glScissor)(r.x as i32, r.y as i32, r.w as i32, r.h as i32);
                (gl.glClear)(c::COLOR_BUFFER_BIT);
            }
            (gl.glDisable)(c::SCISSOR_TEST);
            (gl.glBindVertexArray)(k.vao);
            (gl.glBindBuffer)(c::ARRAY_BUFFER, k.vbo);
            let bytes = (k.verts.len() * 4) as isize;
            (gl.glBufferData)(c::ARRAY_BUFFER, bytes, k.verts.as_ptr().cast(), c::STREAM_DRAW);
            (gl.glUseProgram)(k.prog);
            (gl.glUniform2f)(k.size, screen.w, screen.h);
            (gl.glUniform1f)(k.bgr, if bgr { 1.0 } else { 0.0 });
            (gl.glBlendFunc)(c::ONE, c::ONE_MINUS_SRC_ALPHA);
            for (i, first, n) in draws {
                let (Some((id, l, _)), Some(cover)) = (visible.get(i), covers.get(i)) else { continue };
                let Some(cc) = self.cache.get(id) else { continue };
                // Opaque over all it draws: no blending.
                let opaque = cover.is_some_and(|c| c.contains(&l.shown(scene.mode)));
                if opaque {
                    (gl.glDisable)(c::BLEND);
                } else {
                    (gl.glEnable)(c::BLEND);
                }
                (gl.glBindTexture)(c::TEXTURE_2D, cc.tex);
                (gl.glUniform1f)(k.opacity, l.opacity);
                (gl.glDrawArrays)(c::TRIANGLES, first, n);
            }
            (gl.glBindVertexArray)(0);
        }
        Ok(stats)
    }
}
