//! Lumen's light, animated on the CPU framebuffer (D75): the night sky and the light's wide halo are drawn once into
//! a base image; each frame redraws only the box around the light's core (bloom, breathing, a ripple ring), from
//! radial tables made once per frame. The light at rest is exactly what the PIN screen's background shows; the
//! seed it blooms from is the phone's boot logo (D73), so the bootloader's picture flows into init's animation.

// init draws this light: a panic here is a kernel panic (tests exempt; audit O3).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

use display::Mode;

/// Size of the layout unit: the screen is 360 units wide.
pub fn unit(m: &Mode) -> f32 {
    m.width as f32 / 360.0
}

/// Where the light sits, in units above the bottom of the screen: over the PIN screen's keypad with room for the
/// title and dots between (init's pinscreen.rs checks its layout against it).
pub const LIGHT_ABOVE_BOTTOM: f32 = 672.0;

/// The light's centre (pixels) on the splash, the PIN screen and the boot logo: halfway across, at
/// [`LIGHT_ABOVE_BOTTOM`] (at least 40 units from the top on a short screen).
pub fn light_at(m: &Mode) -> (f32, f32) {
    let u = unit(m);
    (m.width as f32 * 0.5, (m.height as f32 - LIGHT_ABOVE_BOTTOM * u).max(40.0 * u))
}

/// The light's colour (linear).
pub const LIGHT: [f32; 3] = [0.55, 0.80, 1.0];
/// Half the side of the box a frame redraws, in units: past it the core, glow and ring add nothing visible.
pub const BOX: f32 = 104.0;
/// Radial table steps per unit.
const STEPS: f32 = 4.0;

/// How the light looks in one frame. `REST` is the still light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    /// Size of the core and inner glow (1 at rest).
    pub scale: f32,
    /// Strength of the inner glow (1 at rest).
    pub glow: f32,
    /// A ripple ring: radius (units) and strength.
    pub ring: Option<(f32, f32)>,
}

/// How long the light takes to bloom (s).
pub const BLOOM: f32 = 0.7;

impl Pose {
    pub const REST: Pose = Pose { scale: 1.0, glow: 1.0, ring: None };
    /// The seed of light the splash blooms from: the boot logo.
    pub const SEED: Pose = Pose { scale: 0.35, glow: 0.3, ring: None };

    /// The splash at `t` seconds: it blooms from the seed in the first 0.7 s, then breathes with a ripple every
    /// 3.2 s.
    pub fn splash(t: f32, bloom: bool) -> Pose {
        const BREATH: f32 = 3.2;
        if bloom && t < BLOOM {
            let p = t / BLOOM;
            let (s, g) = (Pose::SEED.scale, Pose::SEED.glow);
            return Pose { scale: s + (1.0 - s) * ease_out_back(p), glow: g + (1.0 - g) * smooth(p), ring: None };
        }
        let t = if bloom { t - BLOOM } else { t };
        let phase = (t / BREATH).fract();
        let breath = 1.0 + 0.14 * (std::f32::consts::TAU * phase).sin();
        let p = 1.0 - (1.0 - phase).powi(3); // fast out, slow at the end
        let ring = (12.0 + 80.0 * p, 0.24 * (1.0 - phase).powi(2));
        Pose { scale: 1.0, glow: breath, ring: Some(ring) }
    }

    /// The charging screen at `t` seconds: the light breathes while a ripple flows in from the ring to the core
    /// every 2.4 s.
    pub fn charging(t: f32) -> Pose {
        const PERIOD: f32 = 2.4;
        let phase = (t / PERIOD).fract();
        let glow = 1.0 + 0.12 * (std::f32::consts::TAU * phase).sin();
        let p = smooth(phase);
        let ring = (78.0 - 64.0 * p, 0.22 * (std::f32::consts::PI * phase).sin());
        Pose { scale: 1.0, glow, ring: Some(ring) }
    }
}

/// A ring of radius `r` and width `w` (pixels) round (cx, cy): `fill` of it, clockwise from the top with round
/// ends, in `fill_c` (linear); the rest a faint track.
#[allow(clippy::too_many_arguments)]
pub fn ring(m: &Mode, g: &Gamma, buf: &mut [u8], cx: f32, cy: f32, r: f32, w: f32, fill: f32, fill_c: [f32; 3]) {
    use std::f32::consts::TAU;
    let fill = fill.clamp(0.0, 1.0);
    let end = fill * TAU;
    let caps = [(cx, cy - r), (cx + r * end.sin(), cy - r * end.cos())];
    let clip = |v: f32, max: u32| v.clamp(0.0, max as f32) as usize;
    let (x0, x1) = (clip(cx - r - w, m.width), clip(cx + r + w + 1.0, m.width));
    let (y0, y1) = (clip(cy - r - w, m.height), clip(cy + r + w + 1.0, m.height));
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let rho = (px * px + py * py).sqrt();
            let band = (w * 0.5 - (rho - r).abs() + 0.5).clamp(0.0, 1.0);
            let mut a = px.atan2(-py);
            if a < 0.0 {
                a += TAU;
            }
            let on = if fill <= 0.0 {
                0.0
            } else if a <= end {
                band
            } else {
                let d =
                    caps.iter().map(|(ex, ey)| ((x as f32 + 0.5 - ex).powi(2) + (y as f32 + 0.5 - ey).powi(2)).sqrt());
                d.map(|d| (w * 0.5 - d + 0.5).clamp(0.0, 1.0)).fold(0.0, f32::max)
            };
            let track = band * 0.10 * (1.0 - on);
            if on <= 0.0 && track <= 0.0 {
                continue;
            }
            let at = y * m.stride + x * 4;
            let Some(dst) = buf.get_mut(at..at + 4) else { continue };
            let Ok(old) = <[u8; 4]>::try_from(&*dst) else { continue };
            let c = zip3(unpack(m, g, old), fill_c, |s, f| s + (f - s) * on + (1.0 - s) * track * 0.4);
            dst.copy_from_slice(&pack(m, g, c));
        }
    }
}

pub fn smooth(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    p * p * (3.0 - 2.0 * p)
}

fn ease_out_back(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0) - 1.0;
    1.0 + p * p * (2.7 * p + 1.7)
}

/// The wide halo, part of the base image (does not move).
fn halo(r: f32) -> f32 {
    (-r * r / (2.0 * 70.0 * 70.0)).exp() * 0.12
}

/// The inner light at distance `r` (units): (coloured, white).
fn inner(r: f32, p: &Pose) -> (f32, f32) {
    let s = p.scale.max(0.0);
    let sg = (20.0 * s).max(0.5);
    let glow = (-r * r / (2.0 * sg * sg)).exp() * 0.45 * p.glow * s.min(1.0);
    let core = if s > 0.0 { (1.0 - (r - 9.0 * s).max(0.0) / 1.5).clamp(0.0, 1.0) } else { 0.0 };
    let (mut c, mut w) = (glow, core);
    if let Some((rr, a)) = p.ring {
        let d = (r - rr) / 3.0;
        let ring = (-d * d * 0.5).exp() * a;
        c += ring;
        w += ring * 0.35;
    }
    (c, w)
}

/// sRGB ↔ linear tables.
pub struct Gamma {
    to_lin: [f32; 256],
    to_srgb: Vec<u8>,
}

const SRGB_STEPS: usize = 4096;

impl Gamma {
    pub fn new() -> Gamma {
        let to_lin = std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2));
        let to_srgb = (0..SRGB_STEPS)
            .map(|i| ((i as f32 / (SRGB_STEPS - 1) as f32).powf(1.0 / 2.2) * 255.0 + 0.5) as u8)
            .collect();
        Gamma { to_lin, to_srgb }
    }

    pub fn lin(&self, v: u8) -> f32 {
        // A u8 always indexes the 256-entry table; `get` keeps it under the no-panic lint at no cost.
        self.to_lin.get(usize::from(v)).copied().unwrap_or(1.0)
    }

    pub fn srgb(&self, v: f32) -> u32 {
        let i = (v.clamp(0.0, 1.0) * (SRGB_STEPS - 1) as f32) as usize;
        u32::from(self.to_srgb.get(i).copied().unwrap_or(255))
    }
}

impl Default for Gamma {
    fn default() -> Self {
        Gamma::new()
    }
}

/// Packs linear `c` as the display's pixel.
/// Three colour lanes combined lane by lane (no indexes, so nothing to bound).
fn zip3(a: [f32; 3], b: [f32; 3], f: impl Fn(f32, f32) -> f32) -> [f32; 3] {
    let ([a0, a1, a2], [b0, b1, b2]) = (a, b);
    [f(a0, b0), f(a1, b1), f(a2, b2)]
}

pub fn pack(m: &Mode, g: &Gamma, c: [f32; 3]) -> [u8; 4] {
    let f = m.format;
    (g.srgb(c[0]) << f.r | g.srgb(c[1]) << f.g | g.srgb(c[2]) << f.b | f.a.map_or(0, |a| 0xff << a)).to_le_bytes()
}

/// Unpacks a display pixel to linear.
pub fn unpack(m: &Mode, g: &Gamma, px: [u8; 4]) -> [f32; 3] {
    let f = m.format;
    let w = u32::from_le_bytes(px);
    [g.lin((w >> f.r) as u8), g.lin((w >> f.g) as u8), g.lin((w >> f.b) as u8)]
}

/// The halo by squared distance (units²), in steps of [`HALO_STEP`] up to where it adds nothing ([`ADDS`]): it
/// is smooth, so a line between two steps is it to far less than a step of the output.
fn halo_table() -> Vec<f32> {
    let mut t: Vec<f32> = (0..).map(|i| halo((i as f32 * HALO_STEP).sqrt())).take_while(|&a| a > ADDS).collect();
    t.extend([0.0, 0.0]);
    t
}
const HALO_STEP: f32 = 16.0;

/// The night sky with the light's wide halo at (cx, cy) pixels. A row the halo does not reach is one colour;
/// in the others the halo is read from a table (an `exp` for each of a million pixels took the first picture
/// of every start 118 ms on the reference phone, docs/SPEED.md).
pub fn base(m: &Mode, g: &Gamma, buf: &mut [u8], cx: f32, cy: f32) {
    base_with(m, g, buf, cx, cy, true);
}

/// [`base`] with the halo's rows worked out by the reference loop only (`fast` false): for the test that holds
/// the NEON loop to it, and the speed audit.
#[doc(hidden)]
pub fn base_with(m: &Mode, g: &Gamma, buf: &mut [u8], cx: f32, cy: f32, fast: bool) {
    let (h, u) = (m.height as f32, unit(m));
    let table = halo_table();
    let reach2 = (table.len() - 2) as f32 * HALO_STEP;
    let f = m.format;
    let mut halo = Halo {
        table: &table,
        g,
        shifts: [f.r, f.g, f.b],
        alpha: f.a.map_or(0, |a| 0xffu32 << a),
        scale: 1.0 / (u * u * HALO_STEP),
        sky: [0.0; 3],
    };
    for y in 0..m.height as usize {
        let t = y as f32 / h;
        let top = [0.035f32, 0.05, 0.13];
        let bot = [0.10f32, 0.06, 0.24];
        halo.sky = zip3(top, bot, |a, b| (a + (b - a) * t).powf(2.2));
        let Some(row) = buf.get_mut(y * m.stride..y * m.stride + m.width as usize * 4) else { return };
        let row = row.as_chunks_mut::<4>().0;
        row.fill(pack(m, g, halo.sky));
        let dy = y as f32 - cy;
        let half = (reach2 * u * u - dy * dy).max(0.0).sqrt();
        if half <= 0.0 {
            continue;
        }
        let col = |v: f32| v.clamp(0.0, m.width as f32) as usize;
        let (a, b) = (col(cx - half), col(cx + half + 1.0));
        let Some(part) = row.get_mut(a..b) else { continue };
        if fast {
            halo.draw(part, a, cx, dy);
        } else {
            halo.draw_ref(part, a, cx, dy);
        }
    }
}

/// What the rows of the sky's halo share: the halo by squared distance (table steps), the output table, where
/// the channels sit in a pixel, table steps per squared pixel, and the row's sky colour (linear).
struct Halo<'a> {
    table: &'a [f32],
    g: &'a Gamma,
    shifts: [u32; 3],
    alpha: u32,
    scale: f32,
    sky: [f32; 3],
}

impl Halo<'_> {
    /// The table step of the pixel in column `x`, `dy` rows from the centre.
    fn step(&self, x: usize, cx: f32, dy: f32) -> f32 {
        let dx = x as f32 - cx;
        (dx * dx + dy * dy) * self.scale
    }

    /// The sky with the halo into `part`, a row's pixels from column `a` on: NEON on arm64 (D129), else
    /// [`Halo::draw_ref`]. Pixels past the table's end keep what they hold (the sky), as in the reference.
    fn draw(&self, part: &mut [[u8; 4]], a: usize, cx: f32, dy: f32) {
        #[cfg(target_arch = "aarch64")]
        {
            // The pixels whose step and the one after it are in the table: one run (the distance has no
            // maximum between a row's ends), found from both ends.
            let inside = |x: usize| {
                let d = self.step(x, cx, dy);
                d.is_finite() && (d as usize).saturating_add(2) <= self.table.len()
            };
            let (mut from, mut to) = (0usize, part.len());
            while from < to && !inside(a.saturating_add(from)) {
                from += 1;
            }
            while to > from && !inside(a.saturating_add(to - 1)) {
                to -= 1;
            }
            let ok = self.shifts.iter().all(|s| *s <= 24) && self.g.to_srgb.len() == SRGB_STEPS;
            if let Some(run) = part.get_mut(from..to).filter(|r| ok && !r.is_empty()) {
                // SAFETY: `run` holds `run.len()` pixels of 4 bytes; every pixel's table step is at most
                // that of the run's first or last pixel, both checked to leave the next step in the table;
                // `to_srgb` has 4096 entries for an index clamped to 0..=4095.
                unsafe { self.draw_neon(run.as_mut_ptr().cast(), run.len(), a.saturating_add(from), cx, dy) };
                return;
            }
        }
        self.draw_ref(part, a, cx, dy);
    }

    /// The reference for [`Halo::draw`]: one pixel at a time.
    fn draw_ref(&self, part: &mut [[u8; 4]], a: usize, cx: f32, dy: f32) {
        let (g, [sr, sg, sb]) = (self.g, self.shifts);
        for (x, px) in part.iter_mut().enumerate() {
            let d = self.step(a + x, cx, dy);
            let (i, f) = (d as usize, d.fract());
            let (Some(p), Some(q)) = (self.table.get(i), self.table.get(i + 1)) else { continue };
            let halo = p + (q - p) * f;
            let [r, gr, b] = zip3(self.sky, LIGHT, |s, l| s + l * halo);
            *px = (g.srgb(r) << sr | g.srgb(gr) << sg | g.srgb(b) << sb | self.alpha).to_le_bytes();
        }
    }

    /// One pixel a step, its three channels in the lanes of a vector; the operations and their order are the
    /// reference's, so the bytes are too.
    ///
    /// # Safety
    /// `n` > 0; `dst` writable for `n` pixels (4 bytes each); for every column `x` in `a..a + n` the table step
    /// `((x - cx)^2 + dy^2) * scale`, truncated, is at most `table.len() - 2`; the channel shifts are at most
    /// 24; `to_srgb` holds 4096 bytes.
    #[cfg(target_arch = "aarch64")]
    unsafe fn draw_neon(&self, dst: *mut u8, n: usize, a: usize, cx: f32, dy: f32) {
        let [lr, lg, lb] = LIGHT;
        let [kr, kg, kb] = self.sky;
        let consts = [lr, lg, lb, 0.0f32, kr, kg, kb, 0.0];
        let [sr, sg, sb] = self.shifts;
        // SAFETY: the caller's contract; see the bounds named there for every load and store below.
        unsafe {
            core::arch::asm!(
                "ld1 {{v20.4s, v21.4s}}, [{consts}]", // the light's colour, the row's sky
                "fmul s17, s17, s17",                 // dy * dy
                "fmov v22.4s, #1.0",
                "movi v23.4s, #0",
                "mov {t:w}, #0xf000",                 // 4095.0 = 0x457ff000
                "movk {t:w}, #0x457f, lsl #16",
                "dup v24.4s, {t:w}",
                "2:",
                "ucvtf s0, {x}",
                "add {x}, {x}, #1",
                "fsub s0, s0, s16",              // dx
                "fmul s0, s0, s0",
                "fadd s0, s0, s17",
                "fmul s0, s0, s18",              // the table step
                "fcvtzu {i:w}, s0",
                "frintz s1, s0",
                "fsub s1, s0, s1",               // the share of the next step
                "add {i}, {table}, {i}, lsl #2",
                "ldp s2, s3, [{i}]",
                "fsub s3, s3, s2",
                "fmul s3, s3, s1",
                "fadd s2, s2, s3",               // the halo here
                "dup v2.4s, v2.s[0]",
                "fmul v2.4s, v20.4s, v2.4s",
                "fadd v2.4s, v21.4s, v2.4s",     // sky + light * halo
                "fminnm v2.4s, v2.4s, v22.4s",
                "fmaxnm v2.4s, v2.4s, v23.4s",
                "fmul v2.4s, v2.4s, v24.4s",
                "fcvtzu v2.4s, v2.4s",           // 0..=4095
                "umov {c:w}, v2.s[0]",
                "ldrb {c:w}, [{srgb}, {c}]",
                "lsl {px:w}, {c:w}, {sr:w}",
                "umov {c:w}, v2.s[1]",
                "ldrb {c:w}, [{srgb}, {c}]",
                "lsl {c:w}, {c:w}, {sg:w}",
                "orr {px:w}, {px:w}, {c:w}",
                "umov {c:w}, v2.s[2]",
                "ldrb {c:w}, [{srgb}, {c}]",
                "lsl {c:w}, {c:w}, {sb:w}",
                "orr {px:w}, {px:w}, {c:w}",
                "orr {px:w}, {px:w}, {alpha:w}",
                "str {px:w}, [{dst}], #4",
                "subs {n}, {n}, #1",
                "b.ne 2b",
                consts = in(reg) consts.as_ptr(),
                table = in(reg) self.table.as_ptr(),
                srgb = in(reg) self.g.to_srgb.as_ptr(),
                dst = inout(reg) dst => _,
                n = inout(reg) n => _,
                x = inout(reg) a => _,
                sr = in(reg) sr,
                sg = in(reg) sg,
                sb = in(reg) sb,
                alpha = in(reg) self.alpha,
                t = out(reg) _,
                i = out(reg) _,
                c = out(reg) _,
                px = out(reg) _,
                in("v16") cx,
                inout("v17") dy => _,
                in("v18") self.scale,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                out("v20") _, out("v21") _, out("v22") _, out("v23") _, out("v24") _,
                options(nostack),
            );
        }
    }
}

/// The light's box: pixel bounds (x0, y0, x1, y1), clipped to the screen.
pub fn light_box(m: &Mode, cx: f32, cy: f32) -> (usize, usize, usize, usize) {
    let r = BOX * unit(m);
    let clip = |v: f32, max: u32| v.clamp(0.0, max as f32) as usize;
    (clip(cx - r, m.width), clip(cy - r, m.height), clip(cx + r + 1.0, m.width), clip(cy + r + 1.0, m.height))
}

/// What the light must add (linear) to change a pixel: half a step of the output table. Past the last radius
/// where it adds that much, a pixel is the base's.
const ADDS: f32 = 0.5 / SRGB_STEPS as f32;

/// Draws the light in `pose` at (cx, cy) over `base` into `buf` (only its box). Each row of the box is the
/// base's, with the pixels the light reaches worked out: on the processor this is every frame of the start-up
/// light, and most of the box is beyond the light's reach in most poses (docs/SPEED.md).
pub fn light(m: &Mode, g: &Gamma, base: &[u8], buf: &mut [u8], cx: f32, cy: f32, pose: &Pose) {
    light_with(m, g, base, buf, cx, cy, pose, true);
}

/// [`light`] with the rows worked out by the reference loop only (`fast` false): for the test that holds the
/// NEON loop to it, and the speed audit.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn light_with(m: &Mode, g: &Gamma, base: &[u8], buf: &mut [u8], cx: f32, cy: f32, pose: &Pose, fast: bool) {
    let u = unit(m);
    let n = (BOX * 1.5 * STEPS) as usize + 2;
    let table: Vec<[f32; 2]> = (0..n).map(|i| inner(i as f32 / STEPS, pose)).map(|(c, w)| [c, w]).collect();
    // How far the light reaches, pixels.
    let reach = table.iter().rposition(|&[c, w]| c > ADDS || w > ADDS).map_or(0.0, |i| (i + 2) as f32 / STEPS * u);
    let (x0, y0, x1, y1) = light_box(m, cx, cy);
    let (f, scale) = (m.format, STEPS / u);
    let row = Row { table: &table, g, shifts: [f.r, f.g, f.b], alpha: f.a.map_or(0, |a| 0xffu32 << a), scale };
    for y in y0..y1 {
        let (from, to) = (y * m.stride + x0 * 4, y * m.stride + x1 * 4);
        let (Some(src), Some(dst)) = (base.get(from..to), buf.get_mut(from..to)) else { continue };
        dst.copy_from_slice(src);
        let dy = y as f32 + 0.5 - cy;
        let half = (reach * reach - dy * dy).max(0.0).sqrt();
        if half <= 0.0 {
            continue;
        }
        // The pixels of this row within reach (as columns of the box).
        let col = |v: f32| (v.clamp(x0 as f32, x1 as f32) as usize).saturating_sub(x0);
        let (a, b) = (col(cx - half - 0.5), col(cx + half + 1.5));
        let (Some(src), Some(dst)) = (src.get(a * 4..b * 4), dst.get_mut(a * 4..b * 4)) else { continue };
        let (dy, dx) = (dy * scale, ((x0 + a) as f32 + 0.5 - cx) * scale);
        if fast {
            row.draw(src, dst, dx, dy);
        } else {
            row.draw_ref(src, dst, dx, dy);
        }
    }
}

/// Whether a row of `n` pixels, its first `dx`, `dy` table steps from the centre and each `scale` further along,
/// reads only inside a table of `len` steps (each pixel reads its step and the one after).
#[cfg_attr(not(any(test, target_arch = "aarch64")), allow(dead_code))]
fn row_inside(n: usize, dx: f32, dy: f32, scale: f32, len: usize) -> bool {
    // The farthest pixel of the row is its first or its last: both must lie inside the table (with the step
    // after them).
    let far = |dx: f32| (dx * dx + dy * dy).sqrt();
    let last = dx + scale * n.saturating_sub(1) as f32;
    let reach = far(dx).max(far(last));
    // The loop reaches its last pixel by adding `scale` n - 1 times, not by the one multiplication above (X1,
    // the assembly's security audit: the two differ). Each add is off by at most 2^-24 of a number no larger
    // than `reach`, so the loop's distances stay within `drift` of the row's true ones; under half a step is
    // asked, and a whole step is left spare in the table.
    let drift = n as f32 * reach * f32::EPSILON;
    // `max` passes over a NaN: a row with a broken end must not count as its good end.
    let whole = far(dx).is_finite() && far(last).is_finite();
    whole && drift < 0.5 && ((reach + 1.0) as usize).saturating_add(2) <= len
}

/// What every row of one frame of the light shares: the radial table (coloured, white by distance in table
/// steps), the gamma tables, where the channels sit in a pixel and the table steps per pixel.
struct Row<'a> {
    table: &'a [[f32; 2]],
    g: &'a Gamma,
    shifts: [u32; 3],
    alpha: u32,
    scale: f32,
}

impl Row<'_> {
    /// The light added to the pixels of `src` into `dst` (as long), the first pixel `dx`, `dy` table steps from
    /// the light's centre: NEON on arm64 (D129), else [`Row::draw_ref`].
    fn draw(&self, src: &[u8], dst: &mut [u8], dx: f32, dy: f32) {
        #[cfg(target_arch = "aarch64")]
        {
            let n = (src.len().min(dst.len())) / 4;
            let inside = row_inside(n, dx, dy, self.scale, self.table.len());
            if n > 0 && inside && self.shifts.iter().all(|s| *s <= 24) && self.g.to_srgb.len() == SRGB_STEPS {
                // SAFETY: `src` and `dst` hold `n` pixels of 4 bytes; the loop's distances are monotonic from
                // the row's nearest pixel outwards (adding `scale` keeps their order), so none is larger than
                // at its ends, which are under `reach + 1` (above): the loop reads table steps `i` and `i + 1`
                // with `i + 1 < table.len()`; `to_lin` has 256 entries for a byte, `to_srgb` 4096 for an
                // index clamped to 0..=4095 (checked above).
                unsafe { self.draw_neon(src.as_ptr(), dst.as_mut_ptr(), n, dx, dy) };
                return;
            }
        }
        self.draw_ref(src, dst, dx, dy);
    }

    /// The reference for [`Row::draw`]: one pixel at a time.
    fn draw_ref(&self, src: &[u8], dst: &mut [u8], mut dx: f32, dy: f32) {
        let (g, [sr, sg, sb]) = (self.g, self.shifts);
        for (s, d) in src.as_chunks::<4>().0.iter().zip(d_chunks(dst)) {
            let r = (dx * dx + dy * dy).sqrt();
            dx += self.scale;
            // Linear between table steps: no rings from the steps.
            let (i, t) = (r as usize, r.fract());
            let (Some(p), Some(q)) = (self.table.get(i), self.table.get(i + 1)) else { continue };
            let [(p0, p1), (q0, q1)] = [p, q].map(|v| (v[0], v[1]));
            let (c, w) = (p0 + (q0 - p0) * t, p1 + (q1 - p1) * t);
            let px = u32::from_le_bytes(*s);
            let [lr, lg, lb] = LIGHT;
            let ch = |shift: u32, l: f32| g.srgb((g.lin((px >> shift) as u8) + l * c + w).min(1.0)) << shift;
            *d = (ch(sr, lr) | ch(sg, lg) | ch(sb, lb) | self.alpha).to_le_bytes();
        }
    }

    /// One pixel a step, its three channels in the lanes of a vector: the distance (square root), the table
    /// step and the share between it and the next (one load of both steps, one multiply-add for coloured and
    /// white together), the three channels read through the linear table, light added, clamped, and read back
    /// through the output table. The operations and their order are the reference's: the same bytes.
    ///
    /// # Safety
    /// `n` > 0; `src` readable and `dst` writable for `n` pixels (4 bytes each); every pixel's distance
    /// `sqrt((dx + k * scale)^2 + dy^2)`, truncated, is at most `table.len() - 2`; the channel shifts are at
    /// most 24; `to_srgb` holds 4096 bytes.
    #[cfg(target_arch = "aarch64")]
    unsafe fn draw_neon(&self, src: *const u8, dst: *mut u8, n: usize, dx: f32, dy: f32) {
        let [lr, lg, lb] = LIGHT;
        let light = [lr, lg, lb, 0.0f32];
        let [sr, sg, sb] = self.shifts;
        // SAFETY: the caller's contract; see the bounds named there for every load below.
        unsafe {
            core::arch::asm!(
                "ld1 {{v20.4s}}, [{light}]",     // the light's colour per channel lane
                "fmul s17, s17, s17",            // dy * dy
                "fmov v21.4s, #1.0",
                "movi v22.4s, #0",
                "mov {t:w}, #0xf000",            // 4095.0 = 0x457ff000
                "movk {t:w}, #0x457f, lsl #16",
                "dup v23.4s, {t:w}",
                "2:",
                "fmul s0, s16, s16",
                "fadd s0, s0, s17",
                "fsqrt s0, s0",                  // r
                "fadd s16, s16, s18",            // dx += scale
                "fcvtzu {i:w}, s0",              // the table step
                "frintz s1, s0",
                "fsub s1, s0, s1",               // the share of the next step
                "add {i}, {table}, {i}, lsl #3",
                "ldr q2, [{i}]",                 // [c0, w0, c1, w1]
                "ext v3.16b, v2.16b, v2.16b, #8",
                "fsub v3.4s, v3.4s, v2.4s",
                "dup v1.4s, v1.s[0]",
                "fmul v3.4s, v3.4s, v1.4s",
                "fadd v2.4s, v2.4s, v3.4s",      // [c, w, ..]
                "ldr {px:w}, [{src}], #4",
                "lsr {a:w}, {px:w}, {sr:w}",
                "and {a}, {a}, #0xff",
                "ldr s4, [{lin}, {a}, lsl #2]",  // red, linear (the other lanes zero)
                "lsr {a:w}, {px:w}, {sg:w}",
                "and {a}, {a}, #0xff",
                "add {a}, {lin}, {a}, lsl #2",
                "ld1 {{v4.s}}[1], [{a}]",
                "lsr {a:w}, {px:w}, {sb:w}",
                "and {a}, {a}, #0xff",
                "add {a}, {lin}, {a}, lsl #2",
                "ld1 {{v4.s}}[2], [{a}]",
                "dup v5.4s, v2.s[0]",
                "fmul v5.4s, v5.4s, v20.4s",     // l * c
                "fadd v4.4s, v4.4s, v5.4s",
                "dup v6.4s, v2.s[1]",
                "fadd v4.4s, v4.4s, v6.4s",      // + w
                "fminnm v4.4s, v4.4s, v21.4s",
                "fmaxnm v4.4s, v4.4s, v22.4s",
                "fmul v4.4s, v4.4s, v23.4s",
                "fcvtzu v4.4s, v4.4s",           // 0..=4095
                "umov {a:w}, v4.s[0]",
                "ldrb {a:w}, [{srgb}, {a}]",
                "lsl {px:w}, {a:w}, {sr:w}",
                "umov {a:w}, v4.s[1]",
                "ldrb {a:w}, [{srgb}, {a}]",
                "lsl {a:w}, {a:w}, {sg:w}",
                "orr {px:w}, {px:w}, {a:w}",
                "umov {a:w}, v4.s[2]",
                "ldrb {a:w}, [{srgb}, {a}]",
                "lsl {a:w}, {a:w}, {sb:w}",
                "orr {px:w}, {px:w}, {a:w}",
                "orr {px:w}, {px:w}, {alpha:w}",
                "str {px:w}, [{dst}], #4",
                "subs {n}, {n}, #1",
                "b.ne 2b",
                light = in(reg) light.as_ptr(),
                table = in(reg) self.table.as_ptr(),
                lin = in(reg) self.g.to_lin.as_ptr(),
                srgb = in(reg) self.g.to_srgb.as_ptr(),
                src = inout(reg) src => _,
                dst = inout(reg) dst => _,
                n = inout(reg) n => _,
                sr = in(reg) sr,
                sg = in(reg) sg,
                sb = in(reg) sb,
                alpha = in(reg) self.alpha,
                t = out(reg) _,
                i = out(reg) _,
                a = out(reg) _,
                px = out(reg) _,
                inout("v16") dx => _,
                inout("v17") dy => _,
                in("v18") self.scale,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _,
                out("v20") _, out("v21") _, out("v22") _, out("v23") _,
                options(nostack),
            );
        }
    }
}

fn d_chunks(d: &mut [u8]) -> impl Iterator<Item = &mut [u8; 4]> {
    d.as_chunks_mut::<4>().0.iter_mut()
}

/// The still scene (sky, halo, light at rest) in one buffer: the PIN screen's background.
pub fn still(m: &Mode, buf: &mut [u8], cx: f32, cy: f32) {
    scene(m, buf, cx, cy, &Pose::REST);
}

/// The sky with the light in `pose` at (cx, cy), in one buffer.
pub fn scene(m: &Mode, buf: &mut [u8], cx: f32, cy: f32, pose: &Pose) {
    let g = Gamma::new();
    base(m, &g, buf, cx, cy);
    let b = buf.to_vec();
    light(m, &g, &b, buf, cx, cy, pose);
}

/// The phone's boot logo (D73): the seed of light at its place, `m.stride * m.height` bytes in `m.format`.
pub fn logo(m: &Mode) -> Vec<u8> {
    let mut buf = vec![0u8; m.stride * m.height as usize];
    let (cx, cy) = light_at(m);
    scene(m, &mut buf, cx, cy, &Pose::SEED);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use display::Display;

    #[test]
    fn the_splash_blooms_then_breathes_and_rests_like_the_still_light() {
        assert_eq!(Pose::splash(0.0, true), Pose::SEED, "it blooms from the boot logo's seed");
        assert!(Pose::splash(0.5, true).scale > 1.0, "the bloom overshoots a little");
        let p = Pose::splash(0.7, true);
        assert!((p.scale - 1.0).abs() < 1e-5 && (p.glow - 1.0).abs() < 1e-5, "{p:?}");
        assert_eq!(Pose::splash(1.0, false), Pose::splash(1.7, true), "breathing continues without the bloom");
        let big = Pose::splash(3.1, false).ring.unwrap();
        assert!(big.0 > 80.0 && big.1 < 0.01, "a ring fades as it grows: {big:?}");
        let c = Pose::charging(0.0);
        assert!(c.ring.unwrap().1.abs() < 1e-6, "a charging ripple starts unseen at the ring: {c:?}");
        assert!(Pose::charging(1.2).ring.unwrap().0 < 50.0, "and flows in");
        // At the edge of the box nothing is left to draw: the box covers the light.
        for i in 0..400 {
            let t = i as f32 * 0.02;
            for p in [Pose::splash(t, true), Pose::charging(t)] {
                let (c, w) = inner(BOX, &p);
                assert!(c < 0.002 && w < 0.001, "{t}: {p:?}: {c} {w}");
            }
        }
    }

    #[test]
    fn frames_change_only_their_box_and_the_rest_pose_matches_the_still_image() {
        let mut mem = display::Memory::new(360, 780);
        let m = mem.mode();
        let g = Gamma::new();
        let (cx, cy) = (180.0, 300.0);
        let mut b = vec![0u8; m.stride * m.height as usize];
        base(&m, &g, &mut b, cx, cy);
        let mut frame = b.clone();
        light(&m, &g, &b, &mut frame, cx, cy, &Pose::splash(1.0, true));
        let (x0, y0, x1, y1) = light_box(&m, cx, cy);
        for y in [0, y0.saturating_sub(1), y1, 779] {
            for x in [0, 100, 359] {
                let at = y * m.stride + x * 4;
                assert_eq!(frame[at..at + 4], b[at..at + 4], "outside the box at {x},{y}");
            }
        }
        assert!(x0 > 0 && x1 < 360 && y0 > 0 && y1 < 780);
        let mut a = vec![0u8; b.len()];
        still(&m, &mut a, cx, cy);
        light(&m, &g, &b, &mut frame, cx, cy, &Pose::REST);
        assert_eq!(a, frame, "the splash at rest is the PIN screen's background");
        let at = 300 * m.stride + 180 * 4;
        assert_eq!(a[at..at + 3], [255, 255, 255], "the core");
        // LUMEN_FRAMES=file.png: a strip of the splash at moments of its first seconds, to look at.
        if let Ok(path) = std::env::var("LUMEN_FRAMES") {
            let times = [0.08f32, 0.25, 0.45, 0.7, 1.3, 2.0, 2.9, 3.6];
            let (bw, bh) = (200usize, 240usize);
            let mut strip = vec![0u8; bw * times.len() * bh * 4];
            for (k, t) in times.iter().enumerate() {
                light(&m, &g, &b, &mut frame, cx, cy, &Pose::splash(*t, true));
                mem.back().copy_from_slice(&frame);
                let px = mem.pixels();
                for y in 0..bh {
                    for x in 0..bw {
                        let (sx, sy) = (x + 80, y + 180);
                        let d = (y * bw * times.len() + k * bw + x) * 4;
                        strip[d..d + 4].copy_from_slice(&px[(sy * 360 + sx) * 4..(sy * 360 + sx) * 4 + 4]);
                    }
                }
            }
            std::fs::write(path, pngw::encode((bw * times.len()) as u32, bh as u32, &strip)).unwrap();
        }
        if let Ok(path) = std::env::var("LUMEN_SHOT") {
            mem.back().copy_from_slice(&a);
            std::fs::write(path, pngw::encode(360, 780, mem.pixels())).unwrap();
        }
    }

    /// The light worked out for every pixel of the box: what [`light`] must show.
    fn every_pixel(m: &Mode, g: &Gamma, base: &[u8], buf: &mut [u8], cx: f32, cy: f32, pose: &Pose) {
        let u = unit(m);
        let table: Vec<(f32, f32)> =
            (0..(BOX * 1.5 * STEPS) as usize + 2).map(|i| inner(i as f32 / STEPS, pose)).collect();
        let (x0, y0, x1, y1) = light_box(m, cx, cy);
        for y in y0..y1 {
            let dy = (y as f32 + 0.5 - cy) / u;
            for x in x0..x1 {
                let at = y * m.stride + x * 4;
                let dx = (x as f32 + 0.5 - cx) / u;
                let r = (dx * dx + dy * dy).sqrt() * STEPS;
                let (i, f) = (r as usize, r.fract());
                let (a, b) = (table[i], table[i + 1]);
                let (c, w) = (a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f);
                let s = unpack(m, g, base[at..at + 4].try_into().unwrap());
                buf[at..at + 4].copy_from_slice(&pack(
                    m,
                    g,
                    std::array::from_fn(|k| (s[k] + LIGHT[k] * c + w).min(1.0)),
                ));
            }
        }
    }

    /// D129: the sky's halo in NEON gives the reference's bytes, on every size, centre and pixel layout.
    #[test]
    fn the_sky_in_neon_is_the_reference_byte_for_byte() {
        use display::PixelFormat;
        let bgrx = PixelFormat { r: 16, g: 8, b: 0, a: None };
        for (w, h, cx, cy, format) in [
            (360, 780, 180.0, 108.0, PixelFormat::RGBA),
            (720, 1560, 360.0, 888.0, bgrx),
            (1080, 2400, 20.5, 2390.0, PixelFormat::RGBA),
            (97, 61, -40.0, 30.25, bgrx),
            (64, 64, 1e9, 3.0, PixelFormat::RGBA),
        ] {
            let mut m = display::Memory::new(w, h).mode();
            m.format = format;
            let g = Gamma::new();
            let (mut fast, mut slow) = (vec![3u8; m.stride * h as usize], vec![3u8; m.stride * h as usize]);
            base_with(&m, &g, &mut fast, cx, cy, true);
            base_with(&m, &g, &mut slow, cx, cy, false);
            assert!(fast == slow, "{w}x{h} at {cx},{cy} {format:?}");
        }
    }

    /// D129: the NEON row gives the reference's bytes, for every pose, pixel layout, row length and start.
    /// X1, the assembly's security audit: whenever a row is given to the NEON loop, every table step the loop
    /// reads (found here as the loop finds it: `dx` stepped by adding) is inside the table. Rows that end near
    /// the table's end, long rows and far ones (where adding drifts most) are what this looks for.
    #[test]
    fn a_row_given_to_the_neon_loop_reads_only_inside_the_table() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut given, mut refused) = (0, 0);
        for round in 0..200_000 {
            let n = 1 + (rnd() % 3000) as usize;
            let scale = [0.37f32, 1.0, 2.9, -1.3, 0.001, 7.77][(rnd() % 6) as usize];
            let len = 2 + (rnd() % 20_000) as usize;
            // Half of the rows end within two steps of the table's end, either side of it.
            let end = if round % 2 == 0 {
                len as f32 - 3.0 + (rnd() % 4000) as f32 / 1000.0
            } else {
                (rnd() % 30_000) as f32
            };
            let dy = (rnd() % 1000) as f32 / 1000.0 * end.max(0.0);
            let dx_end = (end * end - dy * dy).max(0.0).sqrt() * if scale < 0.0 { -1.0 } else { 1.0 };
            let dx = dx_end - scale * (n - 1) as f32;
            if !row_inside(n, dx, dy, scale, len) {
                refused += 1;
                continue;
            }
            given += 1;
            let mut x = dx;
            for k in 0..n {
                let r = (x * x + dy * dy).sqrt();
                assert!(
                    (r as usize) + 1 < len,
                    "round {round}: pixel {k} of {n} reads step {} of {len}",
                    r as usize + 1
                );
                x += scale;
            }
        }
        assert!(given > 10_000 && refused > 10_000, "{given} given, {refused} refused");
        // Broken numbers are never given.
        for bad in [f32::NAN, f32::INFINITY, -f32::INFINITY, 1e30] {
            assert!(!row_inside(8, bad, 0.0, 1.0, 100));
            assert!(!row_inside(8, 0.0, bad, 1.0, 100));
            assert!(!row_inside(8, 0.0, 0.0, bad, 100));
        }
        assert!(!row_inside(8, 0.0, 0.0, 1.0, 0));
    }

    #[test]
    fn the_light_in_neon_is_the_reference_byte_for_byte() {
        use display::PixelFormat;
        let bgrx = PixelFormat { r: 16, g: 8, b: 0, a: None };
        for (w, h, cx, cy, format) in [
            (360, 780, 180.0, 300.0, PixelFormat::RGBA),
            (720, 1560, 360.0, 888.0, bgrx),
            (360, 780, 3.3, 5.7, PixelFormat::RGBA),
            (97, 61, 90.1, 2.0, bgrx),
        ] {
            let mut m = display::Memory::new(w, h).mode();
            m.format = format;
            let g = Gamma::new();
            // A base of every byte value, not only the sky's.
            let mut seed = 0x9e37_79b9u32;
            let b: Vec<u8> = (0..m.stride * m.height as usize)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            for i in 0..60 {
                let p = if i % 2 == 0 { Pose::splash(i as f32 * 0.07, true) } else { Pose::charging(i as f32 * 0.05) };
                let (mut fast, mut slow) = (vec![1u8; b.len()], vec![1u8; b.len()]);
                light_with(&m, &g, &b, &mut fast, cx, cy, &p, true);
                light_with(&m, &g, &b, &mut slow, cx, cy, &p, false);
                assert!(fast == slow, "{p:?} at {w}x{h} {format:?}");
            }
        }
    }

    #[test]
    fn the_sky_from_the_halo_table_is_the_sky_worked_out_for_every_pixel() {
        for (w, h, cx, cy) in [(360, 780, 180.0, 108.0), (720, 1560, 360.0, 888.0), (1080, 2400, 20.5, 2390.0)] {
            let m = display::Memory::new(w, h).mode();
            let (g, u) = (Gamma::new(), unit(&m));
            let mut fast = vec![0u8; m.stride * m.height as usize];
            base(&m, &g, &mut fast, cx, cy);
            let mut worst = 0;
            for y in 0..h as usize {
                let t = y as f32 / h as f32;
                let (top, bot) = ([0.035f32, 0.05, 0.13], [0.10f32, 0.06, 0.24]);
                let sky: [f32; 3] = std::array::from_fn(|i| (top[i] + (bot[i] - top[i]) * t).powf(2.2));
                for x in 0..w as usize {
                    let (dx, dy) = ((x as f32 - cx) / u, (y as f32 - cy) / u);
                    let a = halo((dx * dx + dy * dy).sqrt());
                    let want = pack(&m, &g, std::array::from_fn(|i| sky[i] + LIGHT[i] * a));
                    let at = y * m.stride + x * 4;
                    worst = fast[at..at + 4].iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap().max(worst);
                }
            }
            assert!(worst <= 1, "{w}x{h}: a pixel is {worst} steps off");
        }
    }

    #[test]
    fn the_light_drawn_within_its_reach_is_the_light_drawn_everywhere() {
        for (w, h, cx, cy) in [(360, 780, 180.0, 300.0), (720, 1560, 360.0, 888.0), (360, 780, 30.3, 40.7)] {
            let m = display::Memory::new(w, h).mode();
            let g = Gamma::new();
            let mut b = vec![0u8; m.stride * m.height as usize];
            base(&m, &g, &mut b, cx, cy);
            let poses = [
                Pose::SEED,
                Pose::REST,
                Pose::splash(0.2, true),
                Pose::splash(1.0, true),
                Pose::splash(3.5, true),
                Pose::charging(0.6),
                Pose { scale: 0.0, glow: 0.0, ring: None },
            ];
            for p in poses {
                // A buffer that held another frame: the whole box is drawn again.
                let (mut fast, mut all) = (vec![7u8; b.len()], b.clone());
                light(&m, &g, &b, &mut fast, cx, cy, &p);
                every_pixel(&m, &g, &b, &mut all, cx, cy, &p);
                let (x0, y0, x1, y1) = light_box(&m, cx, cy);
                let mut worst = 0;
                for y in y0..y1 {
                    let row = y * m.stride + x0 * 4..y * m.stride + x1 * 4;
                    worst = fast[row.clone()]
                        .iter()
                        .zip(&all[row])
                        .map(|(a, b)| a.abs_diff(*b))
                        .max()
                        .unwrap_or(0)
                        .max(worst);
                }
                assert!(worst <= 1, "{p:?} at {w}x{h}: a pixel is {worst} steps off");
            }
        }
    }

    #[test]
    fn the_boot_logo_is_the_splash_at_its_start() {
        let m = display::Memory::new(360, 780).mode();
        let logo = logo(&m);
        let (cx, cy) = light_at(&m);
        assert_eq!((cx, cy), (180.0, 780.0 - 672.0));
        let mut first = vec![0u8; logo.len()];
        scene(&m, &mut first, cx, cy, &Pose::splash(0.0, true));
        assert_eq!(logo, first);
        let at = |x: usize, y: usize| y * m.stride + x * 4;
        let (core, sky) = (&logo[at(180, 108)..at(180, 108) + 3], &logo[at(10, 700)..at(10, 700) + 3]);
        assert!(core.iter().all(|&v| v > 200), "a seed of white light: {core:?}");
        assert!(sky.iter().all(|&v| v < 90), "night sky: {sky:?}");
        // LUMEN_LOGO=file.png: the logo at 720x1560, to look at.
        if let Ok(path) = std::env::var("LUMEN_LOGO") {
            let mut mem = display::Memory::new(720, 1560);
            let big = super::logo(&mem.mode());
            mem.back().copy_from_slice(&big);
            std::fs::write(path, pngw::encode(720, 1560, mem.pixels())).unwrap();
        }
        // A short screen keeps the light on it.
        assert_eq!(light_at(&display::Memory::new(360, 500).mode()).1, 40.0);
    }
}
