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
uniform vec3 u_lit;
out vec4 o;
float sd(vec2 p, vec2 b, float r) { vec2 q = abs(p) - b + r; return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r; }
// Half an 8-bit step of noise where the gloss is (as the sky has): a slow sheen on a big card shows no bands (the
// lock screen's dimmed wallpaper had a faint line every 250 pixels).
float nz(float fx) {
  highp vec2 fc = gl_FragCoord.xy;
  return (fract(52.9829189 * fract(dot(fc, vec2(0.06711056, 0.00583715)))) - 0.5) / 255.0 * fx;
}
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
    o = vec4(col * u_color.a + nz(fx), u_color.a);
    return;
  }
  float d = sd(p, u_half, r);
  if (u_lit.z > 0.5) {
    // A glass pane's stand-in (in a fading group): its tint, see-through, with the rim glass has, lit from the
    // same light by the same rule (FS_GLASS), so the edge is there while the page fades and does not appear
    // when the fade ends. Light over what is behind: it covers by its own strength.
    vec2 c = abs(p) - u_half + r;
    vec2 n = (c.x > 0.0 && c.y > 0.0) ? normalize(c) : (c.x > c.y ? vec2(1.0, 0.0) : vec2(0.0, 1.0));
    float facing = dot(n * sign(p), u_lit.xy);
    float lit = (1.0 - smoothstep(0.0, 2.5, abs(d + 1.0))) * (0.8 * max(facing, 0.0) + 0.22 * max(-facing, 0.0));
    float a = u_color.a;
    vec3 face = u_color.rgb + gloss * fx * (1.0 - u_color.rgb);
    float cv = clamp(0.5 - d, 0.0, 1.0);
    o = vec4(face * a * (1.0 - lit) + lit, a + lit - a * lit) * cv + vec4(vec3(nz(fx) * cv), 0.0);
    return;
  }
  float cov = clamp(0.5 - d, 0.0, 1.0) * u_color.a;
  float sh = 0.0;
  if (e >= 0.01) {
    float ds = sd(p - vec2(0.0, e * 0.6), u_half, r);
    sh = (1.0 - smoothstep(-e * 0.5, e * 1.8, ds)) * 0.5;
  }
  float rim = 0.18 * (1.0 - smoothstep(0.0, 1.5, abs(d + 1.0)));
  vec3 col = u_color.rgb + (gloss + rim) * fx * (1.0 - u_color.rgb);
  o = vec4(col * cov + nz(fx) * clamp(0.5 - d, 0.0, 1.0), cov) + vec4(0.0, 0.0, 0.0, sh) * (1.0 - cov);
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
uniform highp float u_fx;
in vec4 v_col;
out vec4 o;
// Half an 8-bit step of noise where the gloss is (as the sky has): a slow sheen on a big card shows no bands (the
// lock screen's dimmed wallpaper had a faint line every 250 pixels).
float nz(float fx) {
  highp vec2 fc = gl_FragCoord.xy;
  return (fract(52.9829189 * fract(dot(fc, vec2(0.06711056, 0.00583715)))) - 0.5) / 255.0 * fx;
}
void main() { o = vec4(v_col.rgb + nz(u_fx), v_col.a); }";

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

/// A layer drawn small into a glass pane's backdrop (at 1/down): four filtered reads `u_spread` apart around each
/// texel's middle, so it averages its whole footprint, not the 2 x 2 pixels one read takes. With one read, thin
/// bright things (the status bar's icons) were hit or missed: blocks, streaks behind the glass and a shimmer when
/// they move. The reads stay in the layer's slot (`u_rect`: its rim of 1 transparent texel included).
const FS_DOWN: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform float u_opacity; uniform highp vec2 u_spread; uniform highp vec4 u_rect;
in highp vec2 v_uv;
out vec4 o;
void main() {
  vec4 t = texture(u_tex, clamp(v_uv + vec2(-u_spread.x, -u_spread.y), u_rect.xy, u_rect.zw));
  t += texture(u_tex, clamp(v_uv + vec2(u_spread.x, -u_spread.y), u_rect.xy, u_rect.zw));
  t += texture(u_tex, clamp(v_uv + vec2(-u_spread.x, u_spread.y), u_rect.xy, u_rect.zw));
  t += texture(u_tex, clamp(v_uv + vec2(u_spread.x, u_spread.y), u_rect.xy, u_rect.zw));
  o = t * (0.25 * u_opacity);
}";

/// The whole blur in one pass (G2.6: on a tile-based GPU each pass into a target costs ~1.4 ms on the GE8320, so
/// one 2D pass replaces four separable ones): the 9-tap Gaussian (binomial, sigma 2 texels) on both axes, as 5 x 5
/// filtered fetches, each between the two texels it weighs. (Spread by √2 to blur further, its reads skipped
/// texels: a small bright thing came out as separate copies, streaks behind the glass. A wider blur now takes
/// bigger texels, `glass_down`, which also costs less; a 13-tap kernel in 7 x 7 fetches cost 3 ms more a frame.)
/// Over a whole small target: what lies behind a glass pane, at a fraction of its size.
const FS_BLUR: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform vec2 u_step; uniform vec2 u_inv; uniform vec4 u_lim;
out vec4 o;
const float OFF[5] = float[5](-3.2307692308, -1.3846153846, 0.0, 1.3846153846, 3.2307692308);
const float W[5] = float[5](0.0702702703, 0.3162162162, 0.2270270270, 0.3162162162, 0.0702702703);
void main() {
  vec2 uv = gl_FragCoord.xy * u_inv;
  vec2 s = u_step;
  vec4 acc = vec4(0.0);
  for (int j = 0; j < 5; j++) {
    for (int i = 0; i < 5; i++) {
      acc += texture(u_tex, clamp(uv + vec2(OFF[i], OFF[j]) * s, u_lim.xy, u_lim.zw)) * (W[i] * W[j]);
    }
  }
  o = acc;
}";

/// Living glass (D121), drawn where a pane's pieces are composed: its blurred backdrop, bent outward near the
/// rounded edge as a lens does (the three colours a little apart there), its tint over it, a rim lit from the
/// scene's light and a sheen toward it. Inside, away from the edge, a pixel is one fetch, a mix and the sheen.
/// Glass's vertex stage: what the panes' pixels need that is linear over the quad comes in as varyings, so the
/// backdrop is read at a coordinate the GPU knows before the fragment runs (PowerVR fetches such a texel ahead;
/// one computed in the fragment stage stalls every pixel), and the sheen's ramp costs nothing per pixel.
const VS_GLASS: &str = "#version 300 es
uniform highp vec2 u_size; uniform highp vec4 u_back; uniform highp vec2 u_centre; uniform highp vec3 u_box;
uniform highp vec4 u_light;
in vec2 a_pos; in vec2 a_uv;
out highp vec2 v_back; out highp vec2 v_p; out mediump float v_sheen;
void main() {
  v_back = (a_pos - u_back.xy) * u_back.zw;
  v_p = a_pos - u_centre;
  v_sheen = dot(v_p / u_box.xy, u_light.xy) * 0.5 + 0.5;
  gl_Position = vec4(a_pos / u_size * 2.0 - 1.0, 0.0, 1.0);
}";

const FS_GLASS: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform highp vec4 u_back; uniform highp vec2 u_centre; uniform highp vec3 u_box;
uniform vec4 u_tint; uniform highp vec4 u_light; uniform float u_opacity; uniform float u_bgr;
uniform vec3 u_lens;
in highp vec2 v_back; in highp vec2 v_p; in mediump float v_sheen;
out vec4 o;
float sd(vec2 p, vec2 b, float r) { vec2 q = abs(p) - b + r; return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r; }
void main() {
  vec2 half_ = u_box.xy; float r = u_box.z; float bend = u_light.z, band = u_light.w;
  vec2 p = v_p;
  float d = sd(p, half_, r);
  float cov = clamp(0.5 - d, 0.0, 1.0);
  // Read first, at the varying as it comes: the GPU fetches it before the shader runs (PowerVR); a coordinate
  // worked out here waits for its read.
  vec3 c = texture(u_tex, v_back).rgb;
  // How deep in the edge's band: 1 at the edge, 0 from `band` inward. The lens's strength `k` eases to 0 where
  // its shift would be under 1/8 texel of the backdrop (u_lens.x = that depth's e*e, u_lens.y = 1/(1 - it)):
  // nothing to see there, and the ring the full shader runs on ends there.
  float e = 1.0 - smoothstep(0.0, band, -d);
  float k = max(e * e - u_lens.x, 0.0) * u_lens.y;
  vec2 n = vec2(0.0);
  if (k > 0.0 || d > -6.0) {
    // The edge's outward normal (the rounded box's gradient).
    vec2 q = abs(p) - half_ + r;
    n = (q.x > 0.0 && q.y > 0.0) ? normalize(q) : (q.x > q.y ? vec2(1.0, 0.0) : vec2(0.0, 1.0));
    n *= sign(p);
  }
  if (k > 0.0) {
    vec2 off = n * bend * k * u_back.zw;
    // Colours split only where the split is half a texel or more (u_lens.z): under a heavy blur it never is,
    // and two reads are saved.
    if (u_lens.z > 0.5) {
      c.r = texture(u_tex, v_back + off * 1.06).r;
      c.g = texture(u_tex, v_back + off).g;
      c.b = texture(u_tex, v_back + off * 0.94).b;
    } else {
      c = texture(u_tex, v_back + off).rgb;
    }
  }
  c = mix(c, u_tint.rgb, u_tint.a);
  // The rim: bright where the edge faces the light, a fainter glint on the far side (light through the glass).
  float rim = 1.0 - smoothstep(0.0, 2.5, abs(d + 1.0));
  float facing = dot(n, u_light.xy);
  float lit = rim * (0.8 * max(facing, 0.0) + 0.22 * max(-facing, 0.0)) + k * 0.12 * max(facing, 0.0);
  // Its thickness: just inside the rim, the side turned from the light is a little darker (the slab's inner wall).
  float wall = (1.0 - smoothstep(1.5, 5.0, -d)) * smoothstep(1.0, 2.5, -d) * max(-facing, 0.0);
  c *= 1.0 - 0.22 * wall;
  // The sheen: the face a little brighter toward the light, so a turn of the light slides over the whole pane.
  float f = clamp(v_sheen, 0.0, 1.0);
  lit += 0.1 * f * f * f;
  c += lit * (1.0 - c);
  vec4 t = vec4(c, 1.0) * cov * u_opacity;
  o = u_bgr > 0.5 ? t.bgra : t;
}";

/// A straight stretch of a glass pane's edge band, between its corners: what [`FS_GLASS`] computes there, for a
/// fraction of the work (the GE8320 is ALU-bound). The distance to the edge is a straight line (`u_axis.xy` the
/// edge's axis, `u_axis.z` the half size along it) and the normal is the edge's own, so the lens shift
/// (`u_shift`, the full shift in backdrop units) and how the edge faces the light (`u_face`: rim, glow, wall)
/// are worked out once on the processor. Only without the colour split (one lens read).
const FS_GLASS_EDGE: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform highp vec4 u_light; uniform vec4 u_tint; uniform float u_opacity;
uniform float u_bgr; uniform vec3 u_lens; uniform highp vec3 u_axis; uniform highp vec2 u_shift; uniform vec3 u_face;
in highp vec2 v_back; in highp vec2 v_p; in mediump float v_sheen;
out vec4 o;
void main() {
  vec3 c = texture(u_tex, v_back).rgb;
  float d = abs(dot(v_p, u_axis.xy)) - u_axis.z;
  float cov = clamp(0.5 - d, 0.0, 1.0);
  float e = 1.0 - smoothstep(0.0, u_light.w, -d);
  float k = max(e * e - u_lens.x, 0.0) * u_lens.y;
  if (k > 0.0) {
    c = texture(u_tex, v_back + u_shift * k).rgb;
  }
  c = mix(c, u_tint.rgb, u_tint.a);
  float rim = 1.0 - smoothstep(0.0, 2.5, abs(d + 1.0));
  float lit = rim * u_face.x + k * u_face.y;
  float wall = (1.0 - smoothstep(1.5, 5.0, -d)) * smoothstep(1.0, 2.5, -d) * u_face.z;
  c *= 1.0 - 0.22 * wall;
  float f = clamp(v_sheen, 0.0, 1.0);
  lit += 0.1 * f * f * f;
  c += lit * (1.0 - c);
  vec4 t = vec4(c, 1.0) * cov * u_opacity;
  o = u_bgr > 0.5 ? t.bgra : t;
}";

/// The middle of a glass pane, away from its edge band: what [`FS_GLASS`] computes there, without the lens, rim
/// and wall that are zero there (G2: the GE8320 is ALU-bound on big panes; the edge band is a thin ring).
const FS_GLASS_INNER: &str = "#version 300 es
precision mediump float;
uniform sampler2D u_tex; uniform highp vec4 u_back; uniform highp vec2 u_centre; uniform highp vec3 u_box;
uniform vec4 u_tint; uniform highp vec4 u_light; uniform float u_opacity; uniform float u_bgr;
in highp vec2 v_back; in highp vec2 v_p; in mediump float v_sheen;
out vec4 o;
void main() {
  vec3 c = texture(u_tex, v_back).rgb;
  c = mix(c, u_tint.rgb, u_tint.a);
  float f = clamp(v_sheen, 0.0, 1.0);
  c += 0.1 * f * f * f * (1.0 - c);
  vec4 t = vec4(c, 1.0) * u_opacity;
  o = u_bgr > 0.5 ? t.bgra : t;
}";

/// Pixels a cover must hide of a piece before the piece is cut around it: below this the extra quads cost more
/// than the pixels (G2.4).
const CUT_MIN_PX: f32 = 32_768.0;

/// The part of piece `p` of layer `i` to leave out, cut around the opaque layer above that hides most of it, or
/// None. Only where the GPU would shade those pixels anyway: on a tile-based GPU (PowerVR) an opaque layer over an
/// opaque one is removed for free (hidden-surface removal; cutting it costs more, G2.4), but a blended layer is
/// always shaded, and one blended layer between ends the removal for all under it.
fn cut_hole(
    p: Rect,
    i: usize,
    covers: &[Option<Rect>],
    blended: &[bool],
    shown: impl Fn(usize) -> Option<Rect>,
) -> Option<Rect> {
    let (j, h) = covers
        .iter()
        .enumerate()
        .skip(i + 1)
        .filter_map(|(j, c)| c.map(|c| (j, c.intersect(&p))))
        .filter(|(_, h)| !h.is_empty() && h.area() >= CUT_MIN_PX)
        .max_by(|a, b| a.1.area().total_cmp(&b.1.area()))?;
    let shaded = blended.get(i).copied().unwrap_or(true)
        || (i + 1..j).any(|k| blended.get(k).copied().unwrap_or(true) && shown(k).is_some_and(|s| s.intersects(&h)));
    shaded.then_some(h)
}

/// Piece `p` without hole `h` (inside it): the bands above and below, and left and right of it between them.
fn around(p: Rect, h: Rect) -> Vec<Rect> {
    let (px1, py1, hx1, hy1) = (p.x + p.w, p.y + p.h, h.x + h.w, h.y + h.h);
    [
        Rect { x: p.x, y: p.y, w: p.w, h: h.y - p.y },
        Rect { x: p.x, y: hy1, w: p.w, h: py1 - hy1 },
        Rect { x: p.x, y: h.y, w: h.x - p.x, h: h.h },
        Rect { x: hx1, y: h.y, w: px1 - hx1, h: h.h },
    ]
    .into_iter()
    .filter(|r| r.w > 0.0 && r.h > 0.0)
    .collect()
}

/// A glass pane at `b` split for drawing: the middle where [`FS_GLASS`] has no lens, rim or wall (deeper than the
/// band, the wall (5 px) and the rim, past the rounded corners), as a scissor box `[x, y, w, h]`, and the four
/// boxes of the ring around it. `None` when the pane is too small to have such a middle.
/// What [`FS_GLASS`] needs to know of a pane's lens, worked out once on the processor.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Lens {
    /// `e * e` where the lens's shift falls to 1/8 texel of the backdrop, and `1 / (1 - it)`: the strength
    /// `k = (e * e - floor) * scale` is 1 at the edge and eases to 0 there, so the lens has no seam.
    floor: f32,
    scale: f32,
    /// How deep from the edge the lens reaches, in pixels.
    depth: f32,
    /// Whether colours split by half a texel or more at the edge (else one read, not three).
    split: bool,
}

impl Lens {
    fn new(bend: f32, band: f32, down: f32) -> Lens {
        let floor = if bend > 0.0 { down / 8.0 / bend } else { 1.0 };
        if floor >= 1.0 {
            return Lens { floor: 1.0, scale: 0.0, depth: 0.0, split: false };
        }
        // e = 1 - smoothstep(0, band, depth): the smoothstep's inverse at 1 - sqrt(floor).
        let s = 1.0 - floor.sqrt();
        let t = 0.5 - ((1.0 - 2.0 * s).asin() / 3.0).sin();
        Lens { floor, scale: 1.0 / (1.0 - floor), depth: t * band, split: bend * 0.06 / down >= 0.5 }
    }
}

/// A glass pane's edge band in scissor boxes: the corners (the full shader) and the straight edges between them.
struct Ring {
    corners: [[i32; 4]; 4],
    edges: [([i32; 4], [f32; 2]); 4],
}

fn glass_split(b: &Rect, band: f32, radius: f32) -> Option<([i32; 4], Ring)> {
    // A point `m` inside both straight edges lies at least `m sqrt 2 - (sqrt 2 - 1) r` inside a corner of radius
    // `r`: `m = depth + 0.3 r` puts it `depth` deep everywhere. The straight edges' boxes (the cheaper edge
    // shader) must hold no curve, so the corners' boxes are at least `r` wide (an unbent pane's band is thin).
    let m = (band.max(6.0) + 0.3 * radius).max(radius);
    let (ox0, oy0) = (b.x.floor() as i32 - 1, b.y.floor() as i32 - 1);
    let (ox1, oy1) = ((b.x + b.w).ceil() as i32 + 1, (b.y + b.h).ceil() as i32 + 1);
    let (ix0, iy0) = ((b.x + m).ceil() as i32, (b.y + m).ceil() as i32);
    let (ix1, iy1) = ((b.x + b.w - m).floor() as i32, (b.y + b.h - m).floor() as i32);
    if ix1 - ix0 < 16 || iy1 - iy0 < 16 {
        return None;
    }
    let ring = Ring {
        corners: [
            [ox0, oy0, ix0 - ox0, iy0 - oy0],
            [ix1, oy0, ox1 - ix1, iy0 - oy0],
            [ox0, iy1, ix0 - ox0, oy1 - iy1],
            [ix1, iy1, ox1 - ix1, oy1 - iy1],
        ],
        // Top, bottom, left, right, with their outward normals (y grows down).
        edges: [
            ([ix0, oy0, ix1 - ix0, iy0 - oy0], [0.0, -1.0]),
            ([ix0, iy1, ix1 - ix0, oy1 - iy1], [0.0, 1.0]),
            ([ox0, iy0, ix0 - ox0, iy1 - iy0], [-1.0, 0.0]),
            ([ix1, iy0, ox1 - ix1, iy1 - iy0], [1.0, 0.0]),
        ],
    };
    Some(([ix0, iy0, ix1 - ix0, iy1 - iy0], ring))
}

/// A cache's version before its first painting: no layer's (they count up from 0), so it is stale until painted
/// and a backdrop made from it is made again once it is.
const UNPAINTED: u64 = u64::MAX;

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
    /// The light a glass pane's stand-in was painted under ([`FS_CARD`], `u_lit`).
    lit: [f32; 2],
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
    lit: GLint,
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
    map: HashMap<(crate::FontKey, u16, u32, u8), Option<Slot>>,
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

struct DownProg {
    prog: GLuint,
    size: GLint,
    opacity: GLint,
    spread: GLint,
    rect: GLint,
}

struct BlurProg {
    prog: GLuint,
    step: GLint,
    inv: GLint,
    lim: GLint,
}

/// A pane's textures with room to grow: a panel pulled down grows every frame, and new textures each frame cost
/// the driver an allocation and the GPU fresh memory (the late first frames of a pull).
fn roomy(v: i32) -> i32 {
    (v + v / 8 + 15) & !15
}

struct GlassProg {
    prog: GLuint,
    size: GLint,
    back: GLint,
    lens: GLint,
    centre: GLint,
    bx: GLint,
    tint: GLint,
    light: GLint,
    opacity: GLint,
    bgr: GLint,
    axis: GLint,
    shift: GLint,
    face: GLint,
}

/// What lies behind one glass pane, blurred: two textures of its region at 1/`down` of its size (the blur goes
/// back and forth between them; the first holds the result), and what they were made from.
struct Pane {
    tex: [GLuint; 2],
    fbo: [GLuint; 2],
    /// The textures' size; the backdrop uses `w` x `h` of it.
    cap: [i32; 2],
    w: i32,
    h: i32,
    /// The region of the screen it holds, and how many pixels per texel.
    region: Rect,
    down: f32,
    /// A hash of the layers it was made from (their paint and placement): the same next frame, it is kept.
    key: u64,
}

/// Tints laid over a backdrop one after another, as one: mixing with t1 then t2 is a single mix with the colour
/// (t1 a1 (1 - a2) + t2 a2) / A at A = 1 - (1 - a1)(1 - a2). Held premultiplied: colour times A, and A.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Fold([f32; 4]);

impl Fold {
    /// This, then `t` over it.
    fn over(self, t: [f32; 4]) -> Fold {
        let a = t[3].clamp(0.0, 1.0);
        let [r, g, b, k] = self.0;
        Fold([
            r * (1.0 - a) + t[0] * a,
            g * (1.0 - a) + t[1] * a,
            b * (1.0 - a) + t[2] * a,
            1.0 - (1.0 - k) * (1.0 - a),
        ])
    }

    /// As one straight tint (colour, amount).
    fn tint(self) -> [f32; 4] {
        let [r, g, b, k] = self.0;
        if k <= 1e-6 { [0.0; 4] } else { [r / k, g / k, b / k, k] }
    }
}

/// Screen pixels per backdrop texel for a blur of `blur` pixels: a softer blur needs fewer texels. The blur pass
/// spreads 2 texels (sigma), so a texel of blur/2.83 pixels blurs blur·0.71 pixels, as far as before. The
/// simpler glass (`lite`) takes texels 1.5x as big: a coarser frost, 2.25x fewer texels to make.
fn glass_down(blur: f32, lite: bool) -> f32 {
    let d = (blur / 2.83).floor().clamp(2.0, 12.0);
    if lite { (d * 1.5).floor().min(18.0) } else { d }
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
    blur: BlurProg,
    glass: GlassProg,
    /// The same uniforms, for a pane's middle ([`FS_GLASS_INNER`]).
    glass_inner: GlassProg,
    glass_edge: GlassProg,
    down_prog: DownProg,
    /// Whether straight edges take [`FS_GLASS_EDGE`] (off only to test that it draws what the full shader does).
    edge_shader: bool,
    panes: HashMap<LayerId, Pane>,
    /// Textures of panes gone or grown out of them, for the next pane that fits (the panel pulled again).
    spare: Vec<([GLuint; 2], [GLuint; 2], [i32; 2])>,
    /// Glass backdrops made so far (a kept one is not counted).
    made: u64,
    pane_textures: u64,
    /// The simpler glass (D121, chosen by `GlassTier` from measured GPU time): no lens, a coarser backdrop.
    glass_lite: bool,
    cache: HashMap<LayerId, Cached>,
    pages: Vec<Page>,
    /// Groups the last frame could not make ready yet (D36).
    waiting: Vec<LayerId>,
    /// Frames in a row that had layers to paint ahead and no room for any ([`PATIENCE`]).
    starved: u32,
    /// Processor time the frame to come has used before the renderer ([`Renderer::used`]), ms.
    used: f32,
    /// The scene's light in the frame being drawn (D121): glass stand-ins are painted with their rim lit by it.
    light: [f32; 2],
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
/// How far the light may turn (either part of its direction) before a glass stand-in's rim is painted anew.
const LIT_TURN: f32 = 0.08;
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
            lit: uni(p, "u_lit"),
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
        let dp = ctx.program(VS_COMPOSE, FS_DOWN, &["a_pos", "a_uv"])?;
        let down_prog = DownProg {
            prog: dp,
            size: uni(dp, "u_size"),
            opacity: uni(dp, "u_opacity"),
            spread: uni(dp, "u_spread"),
            rect: uni(dp, "u_rect"),
        };
        let b = ctx.program(VS_FULL, FS_BLUR, &[])?;
        let blur = BlurProg { prog: b, step: uni(b, "u_step"), inv: uni(b, "u_inv"), lim: uni(b, "u_lim") };
        let glass_prog = |fs: &str| -> Result<GlassProg, String> {
            let g = ctx.program(VS_GLASS, fs, &["a_pos", "a_uv"])?;
            Ok(GlassProg {
                prog: g,
                size: uni(g, "u_size"),
                back: uni(g, "u_back"),
                lens: uni(g, "u_lens"),
                centre: uni(g, "u_centre"),
                bx: uni(g, "u_box"),
                tint: uni(g, "u_tint"),
                light: uni(g, "u_light"),
                opacity: uni(g, "u_opacity"),
                bgr: uni(g, "u_bgr"),
                axis: uni(g, "u_axis"),
                shift: uni(g, "u_shift"),
                face: uni(g, "u_face"),
            })
        };
        let glass = glass_prog(FS_GLASS)?;
        let glass_inner = glass_prog(FS_GLASS_INNER)?;
        let glass_edge = glass_prog(FS_GLASS_EDGE)?;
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
            blur,
            glass,
            glass_inner,
            glass_edge,
            down_prog,
            edge_shader: true,
            panes: HashMap::new(),
            spare: vec![],
            made: 0,
            pane_textures: 0,
            glass_lite: false,
            cache: HashMap::new(),
            pages: vec![],
            waiting: vec![],
            starved: 0,
            used: 0.0,
            light: crate::LIGHT,
        })
    }

    /// Glass backdrops made so far: one kept from the frame before is not made again.
    pub fn backdrops_made(&self) -> u64 {
        self.made
    }

    /// Texture pairs made for glass backdrops so far: a pane that grows a little, or comes after one that went,
    /// reuses textures.
    /// Chooses the simpler glass (true) or the full one; every pane's backdrop is made again at the next frame.
    pub fn set_glass_lite(&mut self, lite: bool) {
        self.glass_lite = lite;
    }

    pub fn backdrop_textures_made(&self) -> u64 {
        self.pane_textures
    }

    /// For tests: draws glass edges with the full shader only, to compare with the straight-edge one.
    #[doc(hidden)]
    pub fn edge_shader(&mut self, on: bool) {
        self.edge_shader = on;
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
        // A glass pane in a group shows as its stand-in, rim lit by the scene's light: painted anew when the
        // light has turned since (a pane on its own is drawn as glass, its cache not shown).
        let turned = |cc: &Cached| {
            mode == Mode::Beautiful
                && l.group.is_some()
                && matches!(l.paint(), Paint::Glass { .. })
                && (cc.lit[0] - self.light[0]).abs().max((cc.lit[1] - self.light[1]).abs()) > LIT_TURN
        };
        !self
            .cache
            .get(&id)
            .is_some_and(|cc| cc.version == l.version() && cc.mode == mode && cc.used == used && !turned(cc))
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
            let cc = Cached {
                tex,
                fbo: 0,
                x: 0,
                y: 0,
                w,
                h,
                tw,
                th,
                page: None,
                borrowed: true,
                version: UNPAINTED,
                mode,
                used,
                lit: [0.0; 2],
            };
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
            Cached {
                tex,
                fbo,
                x,
                y,
                w,
                h,
                tw: PAGE,
                th: PAGE,
                page: Some(i),
                borrowed: false,
                version: UNPAINTED,
                mode,
                used,
                lit: [0.0; 2],
            }
        } else {
            let (tex, fbo) = self.target(w, h)?;
            Cached {
                tex,
                fbo,
                x: 0,
                y: 0,
                w,
                h,
                tw: w,
                th: h,
                page: None,
                borrowed: false,
                version: UNPAINTED,
                mode,
                used,
                lit: [0.0; 2],
            }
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
        cc.lit = self.light;
        let light = self.light;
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
                p @ (Paint::Card { .. } | Paint::Glass { .. } | Paint::Wash { .. }) => {
                    // A wash is the card's flat face alone, with none of its effects.
                    let fx = if matches!(p, Paint::Wash { .. }) { 0.0 } else { fx };
                    // A glass pane's cache is what it is where it cannot be glass. In Minimal mode: a card of its
                    // tint, opaque enough to read text on. In a group fading in or out (Beautiful mode): its tint as
                    // it is, see-through like the glass it stands for (an opaque one flashed near white while the
                    // home faded in after an unlock).
                    let (color, radius, elevation) = match p {
                        Paint::Card { color, radius, elevation } => (*color, *radius, *elevation),
                        Paint::Wash { color } => (*color, 0.0, 0.0),
                        Paint::Glass { tint, radius, .. } => {
                            let a = if mode == Mode::Minimal { tint[3].max(0.85) } else { tint[3] };
                            ([tint[0], tint[1], tint[2], a], *radius, 0.0)
                        }
                        _ => return,
                    };
                    let (color, radius, elevation) = (&color, &radius, &elevation);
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
                    let lit = matches!(p, Paint::Glass { .. }) && mode == Mode::Beautiful;
                    (gl.glUniform3f)(k.lit, light[0], light[1], if lit { 1.0 } else { 0.0 });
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

impl Gles {
    /// Glass (D121): what lies behind each pane composed this frame, at 1/`down` of its size and blurred, made
    /// before the frame's own pass (a switch of target in the middle of it costs a pass of its own on a tile-based
    /// GPU). A pane whose backdrop is made of the same layers in the same places as last frame keeps it: glass
    /// over a still background costs one draw. Returns the panes by their place in `visible`.
    fn backdrops(
        &mut self,
        scene: &Scene,
        visible: &[(LayerId, &crate::Layer, Rect)],
        draws: &[(usize, i32, i32)],
        screen: Rect,
    ) -> Result<HashMap<usize, (LayerId, Fold)>, String> {
        use std::hash::{Hash, Hasher};
        let mode = scene.mode;
        let mut out: HashMap<usize, (LayerId, Fold)> = HashMap::new();
        if mode == Mode::Beautiful {
            for &(i, _, _) in draws {
                let Some(&(id, l, _)) = visible.get(i) else { continue };
                let Paint::Glass { blur, bend, .. } = *l.paint() else { continue };
                // The simpler glass bends nothing: its backdrop reaches only as far as the blur.
                let bend = if self.glass_lite { 0.0 } else { bend };
                let reach = crate::glass_reach(&Paint::Glass { blur, bend, radius: 0.0, tint: [0.0; 4] });
                let region = l.bounds().outset(reach).intersect(&screen).snapped();
                if region.is_empty() {
                    continue;
                }
                // Glass on glass (a tile on a panel), nothing else between them over it: what it shows through is
                // the outer pane's backdrop under the outer's tint, so it reads that backdrop with the tints folded
                // and needs no backdrop of its own (each costs render passes, G2.6).
                let shown = l.shown(mode);
                let outer = out
                    .iter()
                    .filter(|&(&j, _)| {
                        j < i
                            && visible
                                .get(j)
                                .is_some_and(|v: &(LayerId, &crate::Layer, Rect)| v.1.shown(mode).contains(&shown))
                    })
                    .max_by_key(|&(&j, _)| j)
                    .map(|(&j, &v)| (j, v));
                if let Some((j, (owner, fold))) = outer {
                    let between = visible
                        .get(j.saturating_add(1)..i)
                        .unwrap_or_default()
                        .iter()
                        .any(|(_, u, _)| u.shown(mode).intersects(&shown));
                    if let (false, Some(Paint::Glass { tint, .. })) = (between, visible.get(j).map(|v| v.1.paint())) {
                        out.insert(i, (owner, fold.over(*tint)));
                        continue;
                    }
                }
                let down = glass_down(blur, self.glass_lite);
                let (w, h) = ((region.w / down).ceil().max(1.0) as i32, (region.h / down).ceil().max(1.0) as i32);
                // Texels past the region the blur also writes (copies of its edge): the lens may read up to its
                // bend outside, where the screen's edge cut the region short; the glass shader needs no clamp.
                let pad = ((bend.max(0.0) * l.scale / down).ceil() as i32 + 1).min(64);
                let under: Vec<(LayerId, &crate::Layer, Rect)> = visible
                    .get(..i)
                    .unwrap_or_default()
                    .iter()
                    .filter(|(_, u, _)| u.shown(mode).intersects(&region))
                    .copied()
                    .collect();
                let mut hs = std::collections::hash_map::DefaultHasher::new();
                [region.x, region.y, region.w, region.h, down].map(f32::to_bits).hash(&mut hs);
                for (uid, u, _) in &under {
                    let clip = u.clip.map(|c| [c.x, c.y, c.w, c.h].map(f32::to_bits));
                    // What its cache holds now, not what the scene wants it to be: a layer not painted yet this
                    // frame (painted ahead later, or waiting for room) is used as it is, and its painting must
                    // then make the backdrop again.
                    let held = self.cache.get(uid).map(|cc| (cc.version, cc.used.map(f32::to_bits)));
                    (uid, held, u.at.map(f32::to_bits), u.size.map(f32::to_bits)).hash(&mut hs);
                    (u.scale.to_bits(), u.opacity.to_bits(), clip).hash(&mut hs);
                }
                let key = hs.finish();
                out.insert(i, (id, Fold::default()));
                let kept = self.panes.get(&id).is_some_and(|p| (p.w, p.h, p.key, p.region) == (w, h, key, region));
                if kept {
                    continue;
                }
                if self.panes.get(&id).is_some_and(|p| p.cap[0] < w + pad || p.cap[1] < h + pad)
                    && let Some(p) = self.panes.remove(&id)
                {
                    self.spare.push((p.tex, p.fbo, p.cap));
                }
                if !self.panes.contains_key(&id) {
                    // The smallest spare that holds it, if not much bigger (a pass touches every tile it clears).
                    let room = roomy(w + pad) * roomy(h + pad) * 2;
                    let pick = (self.spare.iter().enumerate())
                        .filter(|(_, s)| s.2[0] >= w + pad && s.2[1] >= h + pad && s.2[0] * s.2[1] <= room)
                        .min_by_key(|(_, s)| s.2[0] * s.2[1])
                        .map(|(n, _)| n);
                    let (tex, fbo, cap) = match pick {
                        Some(n) => self.spare.swap_remove(n),
                        None => {
                            let cap = [roomy(w + pad), roomy(h + pad)];
                            self.pane_textures += 1;
                            let (t0, f0) = self.target(cap[0], cap[1])?;
                            let (t1, f1) = self.target(cap[0], cap[1])?;
                            ([t0, t1], [f0, f1], cap)
                        }
                    };
                    self.panes.insert(id, Pane { tex, fbo, cap, w, h, region, down, key: 0 });
                }
                // The layers under it, composed into its region at 1/down.
                let mut verts: Vec<f32> = vec![];
                // (texture, opacity, spread, slot rect, first vertex): each its own draw (its own slot).
                let mut parts = vec![];
                for (uid, u, e) in &under {
                    let Some(cc) = self.cache.get(uid) else { continue };
                    let (su, sv) = (cc.used[0] / e.w / cc.tw as f32, cc.used[1] / e.h / cc.th as f32);
                    let (ou, ov) = (cc.x as f32 / cc.tw as f32, cc.y as f32 / cc.th as f32);
                    let p = u.shown(mode).intersect(&region);
                    if p.is_empty() || e.w <= 0.0 || e.h <= 0.0 {
                        continue;
                    }
                    // Out to whole backdrop pixels: a layer thinner than one (a status bar icon's stroke at 1/8)
                    // covered no pixel's middle and was not drawn, or drawn whole where it did: gone or a hard
                    // block, flickering as it moved. Past its slot the reads find the transparent rim.
                    let (fx0, fy0) = ((p.x - region.x) / down, (p.y - region.y) / down);
                    let (fx1, fy1) = (fx0 + p.w / down, fy0 + p.h / down);
                    let (x0, y0, x1, y1) = (fx0.floor(), fy0.floor(), fx1.ceil(), fy1.ceil());
                    let (u0, v0) = (ou + (p.x - e.x) * su, ov + (p.y - e.y) * sv);
                    let (u0, v0) = (u0 - (fx0 - x0) * down * su, v0 - (fy0 - y0) * down * sv);
                    let (u1, v1) = (u0 + (x1 - x0) * down * su, v0 + (y1 - y0) * down * sv);
                    let first = (verts.len() / 4) as i32;
                    #[rustfmt::skip]
                    verts.extend_from_slice(&[
                        x0, y0, u0, v0,  x1, y0, u1, v0,  x0, y1, u0, v1,
                        x1, y0, u1, v0,  x1, y1, u1, v1,  x0, y1, u0, v1,
                    ]);
                    // Reads a quarter of a backdrop texel each way: four of them cover its footprint.
                    let spread = [0.25 * down * su, 0.25 * down * sv];
                    let (tw, th) = (cc.tw as f32, cc.th as f32);
                    let rect = [
                        (cc.x as f32 - 0.5) / tw,
                        (cc.y as f32 - 0.5) / th,
                        (cc.x as f32 + cc.used[0] + 0.5) / tw,
                        (cc.y as f32 + cc.used[1] + 0.5) / th,
                    ];
                    parts.push((cc.tex, u.opacity, spread, rect, first));
                }
                let gl = self.gl;
                self.made = self.made.saturating_add(1);
                let Some(pane) = self.panes.get_mut(&id) else { continue };
                (pane.key, pane.region, pane.w, pane.h, pane.down) = (key, region, w, h, down);
                let (k, b, dp) = (&self.compose, &self.blur, &self.down_prog);
                let (cw, ch) = (pane.cap[0] as f32, pane.cap[1] as f32);
                // SAFETY: GL calls on the current context; the pane's textures and framebuffers, the compose
                // program and buffer are this backend's, and `verts` outlives the upload.
                unsafe {
                    // Composed into the second target, blurred from it into the first (which glass reads).
                    (gl.glBindFramebuffer)(c::FRAMEBUFFER, pane.fbo[1]);
                    (gl.glViewport)(0, 0, w, h);
                    (gl.glClearColor)(0.0, 0.0, 0.0, 1.0);
                    (gl.glClear)(c::COLOR_BUFFER_BIT);
                    (gl.glBindVertexArray)(k.vao);
                    (gl.glBindBuffer)(c::ARRAY_BUFFER, k.vbo);
                    let bytes = (verts.len() * 4) as isize;
                    (gl.glBufferData)(c::ARRAY_BUFFER, bytes, verts.as_ptr().cast(), c::STREAM_DRAW);
                    (gl.glUseProgram)(dp.prog);
                    (gl.glUniform2f)(dp.size, w as f32, h as f32);
                    (gl.glEnable)(c::BLEND);
                    (gl.glBlendFunc)(c::ONE, c::ONE_MINUS_SRC_ALPHA);
                    for (tex, opacity, spread, rect, first) in parts {
                        (gl.glBindTexture)(c::TEXTURE_2D, tex);
                        (gl.glUniform1f)(dp.opacity, opacity);
                        (gl.glUniform2f)(dp.spread, spread[0], spread[1]);
                        (gl.glUniform4f)(dp.rect, rect[0], rect[1], rect[2], rect[3]);
                        (gl.glDrawArrays)(c::TRIANGLES, first, 6);
                    }
                    // Blurred in one pass: 1 -> 0.
                    (gl.glDisable)(c::BLEND);
                    (gl.glBindVertexArray)(self.vao);
                    (gl.glUseProgram)(b.prog);
                    (gl.glUniform2f)(b.inv, 1.0 / cw, 1.0 / ch);
                    (gl.glUniform2f)(b.step, 1.0 / cw, 1.0 / ch);
                    let (wf, hf) = (w as f32, h as f32);
                    (gl.glUniform4f)(b.lim, 0.5 / cw, 0.5 / ch, (wf - 0.5) / cw, (hf - 0.5) / ch);
                    (gl.glBindFramebuffer)(c::FRAMEBUFFER, pane.fbo[0]);
                    (gl.glViewport)(0, 0, (w + pad).min(pane.cap[0]), (h + pad).min(pane.cap[1]));
                    (gl.glBindTexture)(c::TEXTURE_2D, pane.tex[1]);
                    (gl.glDrawArrays)(c::TRIANGLE_STRIP, 0, 3);
                    (gl.glBindVertexArray)(0);
                }
            }
        }
        // Panes of layers no longer shown as glass give their textures back (one left out of this frame's damage
        // keeps its own).
        let mut used: std::collections::HashSet<LayerId> = out.values().map(|v| v.0).collect();
        // One left out of this frame's damage keeps its own.
        used.extend(
            visible
                .iter()
                .filter(|(_, l, _)| mode == Mode::Beautiful && matches!(l.paint(), Paint::Glass { .. }))
                .map(|(id, _, _)| *id),
        );
        let gone: Vec<LayerId> = self.panes.keys().filter(|id| !used.contains(id)).copied().collect();
        for id in gone {
            if let Some(p) = self.panes.remove(&id) {
                self.spare.push((p.tex, p.fbo, p.cap));
            }
        }
        // A few spares kept, the biggest (they hold the most panes).
        const SPARE: usize = 3;
        if self.spare.len() > SPARE {
            self.spare.sort_by_key(|s| std::cmp::Reverse(s.2[0] * s.2[1]));
            for (tex, fbo, _) in self.spare.drain(SPARE..) {
                free(&self.gl, tex[0], fbo[0]);
                free(&self.gl, tex[1], fbo[1]);
            }
        }
        Ok(out)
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
        for (tex, fbo) in self.panes.values().map(|p| (p.tex, p.fbo)).chain(self.spare.iter().map(|s| (s.0, s.1))) {
            free(&self.gl, tex[0], fbo[0]);
            free(&self.gl, tex[1], fbo[1]);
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

    fn cache_bytes(&self) -> usize {
        let px = |w: i32, h: i32| (w.max(0) as usize).saturating_mul(h.max(0) as usize).saturating_mul(4);
        let own: usize =
            self.cache.values().filter(|cc| cc.page.is_none() && !cc.borrowed).map(|cc| px(cc.tw, cc.th)).sum();
        own.saturating_add(self.pages.len().saturating_mul(px(PAGE, PAGE)))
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
        self.light = scene.light;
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
        // Layers within a screen of the screen (D133): a panel waiting just above it, a list's next rows. They
        // are painted ahead like the hidden ones, after them, so the frame that brings them in paints nothing.
        let reach = Rect::new(-screen.w, -screen.h, 3.0 * screen.w, 3.0 * screen.h);
        let near: Vec<(LayerId, &crate::Layer, Rect)> = scene
            .layers()
            .filter(|(_, l)| l.paint().shown(scene.mode) && !matches!(l.paint(), Paint::Group))
            .filter(|(_, l)| {
                let s = l.shown(scene.mode);
                !s.intersects(&screen) && s.intersects(&reach)
            })
            .map(|(id, l)| (id, l, l.extent(scene.mode)))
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
        ahead.extend(near.iter().filter(|(id, l, _)| self.stale(*id, l, scene.mode)));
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
        let painting = std::time::Instant::now();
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
        // Glass is opaque inside when it has its backdrop (Beautiful).
        let beautiful = scene.mode == Mode::Beautiful;
        let covers: Vec<Option<Rect>> = visible
            .iter()
            .map(|(id, l, _)| match l.paint() {
                Paint::Glass { .. } if beautiful => l.glass_cover(),
                _ if stands_in.contains(id) => scene.members_cover(*id, l),
                _ => scene.cover_of(*id, l),
            })
            .collect();
        let bands: Vec<Option<Rect>> =
            visible.iter().map(|(_, l, _)| if beautiful { l.glass_band() } else { None }).collect();
        // Drawn with blending: glass always (its rim), any other layer not opaque over all it draws.
        let blended: Vec<bool> = visible
            .iter()
            .zip(&covers)
            .map(|((_, l, _), c)| {
                matches!(l.paint(), Paint::Glass { .. }) || !c.is_some_and(|c| c.contains(&l.shown(scene.mode)))
            })
            .collect();
        let k = &mut self.compose;
        k.verts.clear();
        let mut draws = vec![]; // (visible index, first vertex, vertices)
        for (i, (id, l, e)) in visible.iter().enumerate() {
            let first = k.verts.len() / 4;
            let Some(cc) = self.cache.get(id) else { continue }; // Placed above, or a group that is ready.
            let above = covers.get(i + 1..).unwrap_or_default();
            let above_bands = bands.get(i + 1..).unwrap_or_default();
            // Texels per screen pixel, and the slot's corner, in texture units.
            let (su, sv) = (cc.used[0] / e.w / cc.tw as f32, cc.used[1] / e.h / cc.th as f32);
            let (ou, ov) = (cc.x as f32 / cc.tw as f32, cc.y as f32 / cc.th as f32);
            let shown = l.shown(scene.mode);
            for r in clips.iter().filter(|r| shown.intersects(r)) {
                let p = shown.intersect(r);
                if above.iter().chain(above_bands).flatten().any(|c| c.contains(&p)) {
                    stats.hidden += 1;
                    continue;
                }
                let hole = cut_hole(p, i, &covers, &blended, |j| visible.get(j).map(|v| v.1.shown(scene.mode)));
                for q in hole.map_or_else(|| vec![p], |h| around(p, h)) {
                    stats.pieces += 1;
                    let (u0, v0) = (ou + (q.x - e.x) * su, ov + (q.y - e.y) * sv);
                    let (u1, v1) = (u0 + q.w * su, v0 + q.h * sv);
                    let (x1, y1) = (q.x + q.w, q.y + q.h);
                    #[rustfmt::skip]
                    k.verts.extend_from_slice(&[
                        q.x, q.y, u0, v0,  x1, q.y, u1, v0,  q.x, y1, u0, v1,
                        x1, q.y, u1, v0,  x1, y1, u1, v1,  q.x, y1, u0, v1,
                    ]);
                }
            }
            let n = k.verts.len() / 4 - first;
            if n > 0 {
                draws.push((i, first as i32, n as i32));
                stats.composed += 1;
            }
        }
        let made = self.made;
        let backing = std::time::Instant::now();
        let glass = self.backdrops(scene, &visible, &draws, screen)?;
        stats.backdrops = self.made.saturating_sub(made) as u32;
        let composing = std::time::Instant::now();
        let us = |a: std::time::Instant, b: std::time::Instant| b.saturating_duration_since(a).as_micros() as u32;
        stats.cpu_us = [us(began, painting), us(painting, backing), us(backing, composing), 0];
        let k = &self.compose;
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
            // Neighbouring layers with the same texture page, opacity and blending, whose vertices follow each
            // other, go out as one draw: each GL call costs the driver processor time (G2.6 put many layers on one
            // page). `run`: (texture, opacity, opaque, first vertex, vertices); `blend`: the state set last.
            let mut run: Option<(GLuint, f32, bool, i32, i32)> = None;
            let mut blend: Option<bool> = None;
            let flush = |run: &mut Option<(GLuint, f32, bool, i32, i32)>, blend: &mut Option<bool>| {
                let Some((tex, opacity, opaque, first, n)) = run.take() else { return };
                if *blend != Some(!opaque) {
                    if opaque {
                        (gl.glDisable)(c::BLEND)
                    } else {
                        (gl.glEnable)(c::BLEND)
                    }
                    *blend = Some(!opaque);
                }
                (gl.glBindTexture)(c::TEXTURE_2D, tex);
                (gl.glUniform1f)(k.opacity, opacity);
                (gl.glDrawArrays)(c::TRIANGLES, first, n);
            };
            for (i, first, n) in draws {
                let (Some((id, l, _)), Some(cover)) = (visible.get(i), covers.get(i)) else { continue };
                let Some(cc) = self.cache.get(id) else { continue };
                // Opaque over all it draws: no blending.
                let opaque = cover.is_some_and(|c| c.contains(&l.shown(scene.mode)));
                if let (Some((pane, fold)), Paint::Glass { radius, tint, bend, .. }) =
                    (glass.get(&i).and_then(|(id, f)| self.panes.get(id).map(|p| (p, *f))), l.paint())
                {
                    flush(&mut run, &mut blend);
                    blend = Some(true);
                    let tint = fold.over(*tint).tint();
                    let b = l.bounds();
                    let (hw, hh) = (b.w * 0.5, b.h * 0.5);
                    let (cw, ch) = (pane.cap[0] as f32, pane.cap[1] as f32);
                    let (tw, th) = (cw * pane.down, ch * pane.down);
                    // The simpler glass bends nothing: no lens, its rim and sheen stay.
                    let bend = if self.glass_lite { 0.0 } else { bend.max(0.0) * l.scale };
                    let radius = (radius * l.scale).clamp(0.0, hw.min(hh));
                    stats.glass += 1;
                    // The lens band: as deep as the bend reaches, at most half the pane's shorter side.
                    let band = (bend * 2.5).min(hw.min(hh) * 0.5).max(1.0);
                    let lens = Lens::new(bend, band, pane.down);
                    (gl.glEnable)(c::BLEND);
                    (gl.glBindTexture)(c::TEXTURE_2D, pane.tex[0]);
                    let set = |g: &GlassProg| {
                        (gl.glUseProgram)(g.prog);
                        (gl.glUniform2f)(g.size, screen.w, screen.h);
                        (gl.glUniform4f)(g.back, pane.region.x, pane.region.y, 1.0 / tw, 1.0 / th);
                        (gl.glUniform3f)(g.lens, lens.floor, lens.scale, if lens.split { 1.0 } else { 0.0 });
                        (gl.glUniform2f)(g.centre, b.x + hw, b.y + hh);
                        (gl.glUniform3f)(g.bx, hw, hh, radius);
                        (gl.glUniform4f)(g.tint, tint[0], tint[1], tint[2], tint[3].clamp(0.0, 1.0));
                        (gl.glUniform4f)(g.light, scene.light[0], scene.light[1], bend, band);
                        (gl.glUniform1f)(g.opacity, l.opacity);
                        (gl.glUniform1f)(g.bgr, if bgr { 1.0 } else { 0.0 });
                    };
                    // The middle, where the lens, rim and wall are all zero, takes the cheap shader; only the
                    // ring around it takes the full one (G2: the GE8320 is ALU-bound on big panes).
                    let split = glass_split(&b, lens.depth, radius);
                    set(&self.glass);
                    match &split {
                        None => (gl.glDrawArrays)(c::TRIANGLES, first, n),
                        Some((_, ring)) => {
                            (gl.glEnable)(c::SCISSOR_TEST);
                            let edges_too = lens.split || !self.edge_shader;
                            for [x, y, w, h] in
                                ring.corners.iter().chain(ring.edges.iter().map(|e| &e.0).filter(|_| edges_too))
                            {
                                (gl.glScissor)(*x, *y, *w, *h);
                                (gl.glDrawArrays)(c::TRIANGLES, first, n);
                            }
                            if !edges_too {
                                let g = &self.glass_edge;
                                set(g);
                                for ([x, y, w, h], nrm) in &ring.edges {
                                    let along = if nrm[0] != 0.0 { [1.0, 0.0, hw] } else { [0.0, 1.0, hh] };
                                    (gl.glUniform3f)(g.axis, along[0], along[1], along[2]);
                                    let (sx, sy) = (nrm[0] * bend / tw, nrm[1] * bend / th);
                                    (gl.glUniform2f)(g.shift, sx, sy);
                                    let f = nrm[0] * scene.light[0] + nrm[1] * scene.light[1];
                                    let face =
                                        [0.8 * f.max(0.0) + 0.22 * (-f).max(0.0), 0.12 * f.max(0.0), (-f).max(0.0)];
                                    (gl.glUniform3f)(g.face, face[0], face[1], face[2]);
                                    (gl.glScissor)(*x, *y, *w, *h);
                                    (gl.glDrawArrays)(c::TRIANGLES, first, n);
                                }
                            }
                        }
                    }
                    if let Some(([x, y, w, h], _)) = split {
                        set(&self.glass_inner);
                        (gl.glScissor)(x, y, w, h);
                        (gl.glDrawArrays)(c::TRIANGLES, first, n);
                        (gl.glDisable)(c::SCISSOR_TEST);
                    }
                    (gl.glUseProgram)(k.prog);
                    continue;
                }
                match &mut run {
                    Some((tex, opacity, o, f, m))
                        if *tex == cc.tex && *opacity == l.opacity && *o == opaque && *f + *m == first =>
                    {
                        *m += n;
                    }
                    _ => {
                        flush(&mut run, &mut blend);
                        run = Some((cc.tex, l.opacity, opaque, first, n));
                    }
                }
            }
            flush(&mut run, &mut blend);
            (gl.glBindVertexArray)(0);
        }
        stats.cpu_us[3] = composing.elapsed().as_micros() as u32;
        Ok(stats)
    }
}

#[cfg(test)]
mod lens_tests {
    use super::Lens;

    #[test]
    fn the_lens_is_full_at_the_edge_and_ends_where_its_shift_is_an_eighth_texel() {
        // The quick panel: bend 28 px over a backdrop at 1/8.
        let l = Lens::new(28.0, 70.0, 8.0);
        let k = |depth: f32| {
            let t = (depth / 70.0).clamp(0.0, 1.0);
            let e = 1.0 - t * t * (3.0 - 2.0 * t);
            ((e * e - l.floor).max(0.0) * l.scale, 28.0 * e * e)
        };
        assert!((k(0.0).0 - 1.0).abs() < 1e-5, "full strength at the edge");
        assert!(k(l.depth - 0.01).0 > 0.0 && k(l.depth + 0.01).0 == 0.0, "ends at its depth: {l:?}");
        assert!((k(l.depth).1 - 1.0).abs() < 0.01, "where the plain shift would be 1 px = 1/8 texel");
        assert!(l.depth > 30.0 && l.depth < 70.0 * 0.75, "well inside the band: {l:?}");
        assert!(!l.split, "a 0.2-texel colour split is not drawn");
        assert!(Lens::new(28.0, 70.0, 2.0).split, "0.84 texel is");
        assert_eq!(Lens::new(0.0, 1.0, 8.0).depth, 0.0, "no bend, no lens");
        assert_eq!(Lens::new(0.5, 1.0, 8.0).scale, 0.0, "a bend under 1/8 texel, no lens");
    }
}

#[cfg(test)]
mod cut_tests {
    use super::{around, cut_hole};
    use crate::Rect;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn a_piece_cut_around_a_hole_keeps_every_other_pixel_once() {
        let p = r(0.0, 0.0, 720.0, 1560.0);
        let h = r(17.0, 80.0, 686.0, 608.0);
        let bands = around(p, h);
        let sum: f32 = bands.iter().map(Rect::area).sum();
        assert_eq!(sum, p.area() - h.area());
        for (a, b) in bands.iter().zip(bands.iter().skip(1)) {
            assert!(!a.intersects(b) && !a.intersects(&h));
        }
        // A hole at an edge leaves no empty band.
        assert_eq!(around(p, r(0.0, 0.0, 720.0, 600.0)).len(), 1);
    }

    #[test]
    fn only_pixels_the_gpu_would_shade_anyway_are_cut_out() {
        let screen = r(0.0, 0.0, 720.0, 1560.0);
        let pane = r(20.0, 80.0, 680.0, 600.0);
        let shown = |_| Some(screen);
        // Opaque wallpaper under an opaque pane: hidden-surface removal does it, no cut.
        assert_eq!(cut_hole(screen, 0, &[Some(screen), Some(pane)], &[false, false], shown), None);
        // A blended layer between them: the wallpaper is shaded under it, so the pane's part is cut out.
        let covers = [Some(screen), None, Some(pane)];
        assert_eq!(cut_hole(screen, 0, &covers, &[false, true, true], shown), Some(pane));
        // The blended layer itself (a dim over the screen) is cut too.
        assert_eq!(cut_hole(screen, 1, &covers, &[false, true, true], shown), Some(pane));
        // A small cover is not worth the quads.
        let small = [None, Some(r(0.0, 0.0, 100.0, 100.0))];
        assert_eq!(cut_hole(screen, 0, &small, &[true, true], shown), None);
        // Nothing above: nothing to cut.
        assert_eq!(cut_hole(screen, 2, &covers, &[false, true, true], shown), None);
    }
}

#[cfg(test)]
mod split_tests {
    use super::glass_split;
    use crate::Rect;

    #[test]
    fn the_straight_edge_boxes_hold_no_corner_curve_even_without_a_bend() {
        let b = Rect { x: 20.0, y: 80.0, w: 320.0, h: 200.0 };
        for (band, radius) in [(1.0, 16.0), (0.0, 40.0), (35.0, 16.0), (1.0, 0.0)] {
            let (_, ring) = glass_split(&b, band, radius).unwrap();
            for (e, _) in ring.edges {
                let [x, y, w, h] = e.map(|v| v as f32);
                // Across the edge its box starts at least `radius` past each corner.
                let (along0, along1) =
                    if w > h { (x - b.x, b.x + b.w - (x + w)) } else { (y - b.y, b.y + b.h - (y + h)) };
                assert!(along0 >= radius && along1 >= radius, "band {band} radius {radius}: {e:?}");
            }
        }
    }
}
