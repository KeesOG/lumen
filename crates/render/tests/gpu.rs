//! The GLES backend on the host's GPU (Mesa): what it draws, what it caches, and that a frame limited to its
//! damage gives the same pixels as a whole frame.

use gles::Context;
use render::gl::Gles;
use render::{Band, Glow, Mode, Paint, Rect, Renderer, Scene, Sky, damage};
use screen::{Screen, Want};

const W: u32 = 360;
const H: u32 = 640;

fn px(shot: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [shot[i], shot[i + 1], shot[i + 2], shot[i + 3]]
}

fn near(a: [u8; 4], b: [u8; 3], tol: u8) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= tol)
}

fn home(mode: Mode) -> (Scene, render::LayerId, render::LayerId) {
    let mut s = Scene::new(mode);
    let glow = Glow { at: [0.3, 0.2], color: [0.45, 0.25, 0.95], strength: 0.35, falloff: 9.0 };
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![glow] });
    let a =
        s.add([40.0, 100.0], [120.0, 120.0], Paint::Card { color: [1.0, 0.0, 0.0, 1.0], radius: 20.0, elevation: 8.0 });
    let b = s.add(
        [200.0, 100.0],
        [120.0, 120.0],
        Paint::Card { color: [0.0, 0.0, 1.0, 1.0], radius: 20.0, elevation: 8.0 },
    );
    (s, a, b)
}

fn draw(
    ctx: &Context,
    screen: &mut Screen,
    r: &mut Gles,
    s: &Scene,
    clip: Option<&[Rect]>,
) -> (render::FrameStats, Vec<u8>) {
    let target = screen.target(ctx);
    let st = r.frame(s, target, [W, H], screen.bgr(), clip).unwrap();
    screen.present(ctx).unwrap();
    (st, screen.shot().unwrap())
}

#[test]
fn layers_are_painted_once_and_composed() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, a, b) = home(Mode::Beautiful);

    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed, st.hidden), (3, 3, 0));
    assert!(near(px(&shot, 100, 160), [255, 0, 0], 40), "red card centre: {:?}", px(&shot, 100, 160));
    assert!(near(px(&shot, 260, 160), [0, 0, 255], 40), "blue card centre: {:?}", px(&shot, 260, 160));
    // The glow lights the backdrop near (0.3, 0.2) and fades far from it.
    assert!(px(&shot, 108, 400)[2] < px(&shot, 20, 128)[2] + 60);
    assert!(px(&shot, 350, 630)[0] < 10);
    // The shadow darkens below the card, not above it.
    let below = px(&shot, 100, 226);
    let above = px(&shot, 100, 96);
    assert!(below[0] + below[1] + below[2] <= above[0] + above[1] + above[2], "below {below:?} above {above:?}");

    // Moving and fading repaint nothing.
    s.place(a).unwrap().at = [40.0, 300.0];
    s.place(b).unwrap().opacity = 0.5;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 0);
    assert!(near(px(&shot, 100, 360), [255, 0, 0], 40));
    let half = px(&shot, 260, 160);
    assert!(half[2] > 90 && half[2] < 170, "half-faded blue: {half:?}");

    // A new paint repaints that one layer.
    s.set_paint(b, Paint::Card { color: [0.0, 1.0, 0.0, 1.0], radius: 20.0, elevation: 8.0 });
    let (st, _) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 1);
    s.remove(a);
    draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(r.cached(), 2);
}

#[test]
fn damage_frames_match_whole_frames() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, a, _) = home(Mode::Beautiful);
    draw(&ctx, &mut screen, &mut r, &s, None);
    let before = s.record();
    s.place(a).unwrap().at = [60.0, 130.0];
    let d = damage(&before, &s.record(), Rect::new(0.0, 0.0, W as f32, H as f32));
    assert_eq!(d.len(), 1);
    // The memory path keeps one target: its pixels outside the damage are the last frame's.
    let (st, partial) = draw(&ctx, &mut screen, &mut r, &s, Some(&d));
    assert!(st.composed >= 3, "backdrop + both cards touch the damage: {}", st.composed);
    let (_, whole) = draw(&ctx, &mut screen, &mut r, &s, None);
    let differing =
        partial.chunks(4).zip(whole.chunks(4)).filter(|(p, w)| (0..3).any(|i| p[i].abs_diff(w[i]) > 1)).count();
    assert_eq!(differing, 0);
}

#[test]
fn minimal_mode_has_no_shadows_or_glows() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (s, _, _) = home(Mode::Minimal);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(near(px(&shot, 108, 128 + 300), [0, 0, 0], 1), "backdrop without glows is black");
    assert!(near(px(&shot, 100, 226), [0, 0, 0], 1), "no shadow under the card");
    assert!(near(px(&shot, 100, 160), [255, 0, 0], 1), "flat card colour");
}

#[test]
fn shadow_layers_darken_below_and_fade() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.5; 3], bottom: [0.5; 3], glows: vec![] });
    let sh = s.add([100.0, 110.0], [100.0, 100.0], Paint::Shadow { radius: 16.0, blur: 10.0 });
    s.add([100.0, 100.0], [100.0, 100.0], Paint::Card { color: [1.0, 1.0, 1.0, 1.0], radius: 16.0, elevation: 0.0 });
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    let (below, far) = (px(&shot, 150, 214)[0], px(&shot, 150, 400)[0]);
    assert!(below + 20 < far, "shadow below the card: {below} vs backdrop {far}");
    assert!(near(px(&shot, 150, 150), [255, 255, 255], 2), "card over its shadow");
    s.place(sh).unwrap().opacity = 0.0;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 0);
    assert!(px(&shot, 150, 214)[0].abs_diff(far) <= 2, "faded out");
}

#[test]
fn layers_hidden_by_an_opaque_layer_are_skipped() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, _, _) = home(Mode::Beautiful);
    let (_, before) = draw(&ctx, &mut screen, &mut r, &s, None);
    // An opaque app window over the whole screen: everything under it is left out.
    let app = Paint::Card { color: [0.2, 0.6, 0.3, 1.0], radius: 0.0, elevation: 0.0 };
    let id = s.add([0.0, 0.0], [W as f32, H as f32], app);
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.composed, st.hidden), (1, 3));
    assert!(
        near(px(&shot, 100, 160), [51, 153, 77], 30),
        "the app, not the red card (gloss on top): {:?}",
        px(&shot, 100, 160)
    );
    // Fading it in or out hides nothing.
    s.place(id).unwrap().opacity = 0.0;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.hidden, 0);
    assert!(shot.iter().zip(&before).all(|(a, b)| a.abs_diff(*b) <= 1));
}

fn inter() -> render::FontRef {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/fonts/inter/Inter-Regular.ttf");
    render::FontRef::new(text::Font::new(std::fs::read(p).unwrap()).unwrap())
}

/// The box of pixels brighter than `min` in red: (x0, y0, x1, y1), or None.
fn ink(shot: &[u8], min: u8) -> Option<(usize, usize, usize, usize)> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for y in 0..H as usize {
        for x in 0..W as usize {
            if px(shot, x as u32, y as u32)[0] > min {
                b = Some(b.map_or((x, y, x, y), |(a, c, d, e)| (a.min(x), c.min(y), d.max(x), e.max(y))));
            }
        }
    }
    b
}

#[test]
fn text_layers_show_their_text_in_their_box() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    let label = |align| Paint::Text {
        text: "Lumen 12:45".into(),
        font: inter(),
        size: 32.0,
        color: [1.0, 1.0, 1.0, 1.0],
        align,
    };
    let t = s.add([40.0, 100.0], [300.0, 60.0], label(render::Align::Start));
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 2);
    let (x0, y0, x1, y1) = ink(&shot, 128).expect("text shows");
    assert!((40..46).contains(&x0), "starts at the box's left: {x0}");
    assert!(y0 >= 100 && y1 < 160, "inside the box: {y0}..{y1}");
    assert!(x1 > 180 && x1 < 260, "about 11 characters at 32 px: {x1}");
    // Glyph edges are antialiased: some pixels between ink and background.
    let mid = shot.chunks(4).filter(|p| p[0] > 30 && p[0] < 220).count();
    assert!(mid > 100, "{mid} partly covered pixels");
    // Moving repaints nothing; the ink moves with the layer.
    s.place(t).unwrap().at = [40.0, 300.0];
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 0);
    let (_, y0b, _, _) = ink(&shot, 128).unwrap();
    assert_eq!(y0b, y0 + 200);
    // Centred: the ink's middle is the box's middle.
    s.set_paint(t, label(render::Align::Center));
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 1);
    let (x0, _, x1, _) = ink(&shot, 128).unwrap();
    let centre = (x0 + x1) as f32 / 2.0;
    assert!((centre - 190.0).abs() < 4.0, "centred at {centre}");
}

#[test]
fn small_layers_share_pages_without_bleeding() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Minimal);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    let sq = |c: [f32; 3]| Paint::Card { color: [c[0], c[1], c[2], 1.0], radius: 0.0, elevation: 0.0 };
    // Painted next to each other in one page.
    let red = s.add([40.0, 200.0], [40.0, 40.0], sq([1.0, 0.0, 0.0]));
    let green = s.add([100.0, 20.0], [40.0, 40.0], sq([0.0, 1.0, 0.0]));
    let blue = s.add([180.0, 20.0], [40.0, 40.0], sq([0.0, 0.0, 1.0]));
    s.place(red).unwrap().scale = 3.0;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 4);
    assert!(near(px(&shot, 60, 220), [255, 0, 0], 2));
    assert!(near(px(&shot, 120, 40), [0, 255, 0], 2));
    assert!(near(px(&shot, 200, 40), [0, 0, 255], 2));
    // Magnified 3x, the red square's edges still sample nothing of its neighbours in the page.
    for i in 0..120 {
        for (x, y) in [(i, 181), (i, 298), (1, 180 + i), (118, 180 + i)] {
            let p = px(&shot, x, y);
            assert!(p[1] < 8 && p[2] < 8, "red edge at {x},{y}: {p:?}");
        }
    }

    // A resized layer moves to a new slot; a layer of the old size takes the old one; a removed layer's slot is
    // reused too. Every layer keeps its own pixels.
    s.place(green).unwrap().size = [60.0, 60.0];
    s.add([260.0, 20.0], [40.0, 40.0], sq([1.0, 1.0, 0.0]));
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 2);
    assert!(near(px(&shot, 155, 75), [0, 255, 0], 2), "resized green: {:?}", px(&shot, 155, 75));
    assert!(near(px(&shot, 280, 40), [255, 255, 0], 2));
    assert!(near(px(&shot, 200, 40), [0, 0, 255], 2), "blue kept: {:?}", px(&shot, 200, 40));
    s.remove(blue);
    s.add([20.0, 400.0], [40.0, 40.0], sq([0.0, 1.0, 1.0]));
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(near(px(&shot, 200, 40), [0, 0, 0], 2), "blue gone");
    assert!(near(px(&shot, 40, 420), [0, 255, 255], 2));
    assert!(near(px(&shot, 280, 40), [255, 255, 0], 2));
    assert!(near(px(&shot, 60, 220), [255, 0, 0], 2));
    assert_eq!(r.cached(), 5);
}

#[test]
fn transparent_layers_are_painted_ahead_and_soft_shadows_at_low_resolution_match() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.5; 3], bottom: [0.5; 3], glows: vec![] });
    draw(&ctx, &mut screen, &mut r, &s, None);
    // A soft shadow (blur 30: cached at 4 px per texel) appears at opacity 0: painted now, composed from the next frame.
    let (blur, at, size) = (30.0f32, [80.0f32, 200.0f32], [200.0f32, 160.0f32]);
    let sh = s.add(at, size, Paint::Shadow { radius: 12.0, blur });
    s.place(sh).unwrap().opacity = 0.0;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed), (1, 1), "painted ahead, only the backdrop composed");
    assert!(px(&shot, 180, 380)[0].abs_diff(128) <= 2, "nothing shown yet");
    s.place(sh).unwrap().opacity = 1.0;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed), (0, 2));
    // The low-resolution cache matches the shadow's exact formula across its whole falloff, below and beside.
    let smooth = |a: f32, b: f32, x: f32| {
        let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let expect = |d: f32| 255.0 * 0.5 * (1.0 - (1.0 - smooth(-blur * 0.5, blur * 1.8, d)) * 0.5);
    for d in [-20.0f32, -5.0, 0.0, 10.0, 25.0, 40.0, 55.0] {
        let below = px(&shot, 180, (at[1] + size[1] + d) as u32)[0] as f32;
        let beside = px(&shot, (at[0] + size[0] + d) as u32, 280)[0] as f32;
        // Pixel centres sit half a pixel past the integer distance.
        let e = expect(d + 0.5);
        assert!((below - e).abs() <= 3.0 && (beside - e).abs() <= 3.0, "at {d}: {below} / {beside}, exact {e:.1}");
    }
}

#[test]
fn big_cards_painted_as_edge_ring_and_flat_inside_show_no_seam() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    // Radius 20: the ring is the outer 20 px; inside it a flat fill with the card's vertical gloss.
    let (at, size, rgb) = ([40.0f32, 100.0f32], [300.0f32, 400.0f32], [0.2f32, 0.4, 0.6]);
    s.add(at, size, Paint::Card { color: [rgb[0], rgb[1], rgb[2], 1.0], radius: 20.0, elevation: 0.0 });
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    // Gloss is 0.10 at the top edge, 0 at the bottom, added into the room the colour has left (a light card is
    // not washed out); y counts down from the card's top in the shot.
    let face = |y: f32| rgb.map(|c| ((c + 0.10 * (1.0 - (y + 0.5) / size[1]) * (1.0 - c)) * 255.0).round() as u8);
    for (x, y) in [(60u32, 200u32), (190, 300), (300, 450), (190, 121), (190, 478), (61, 300), (318, 300)] {
        let want = face(y as f32 - at[1]);
        assert!(near(px(&shot, x, y), want, 2), "inside at {x},{y}: {:?}, want {want:?}", px(&shot, x, y));
    }
    // Across the ring's inner edge (20 px in) neighbouring pixels differ only by the gloss step: no seam.
    for (a, b) in [((190, 119), (190, 120)), ((190, 479), (190, 480)), ((59, 300), (60, 300)), ((319, 300), (320, 300))]
    {
        let (p, q) = (px(&shot, a.0, a.1), px(&shot, b.0, b.1));
        assert!((0..3).all(|i| p[i].abs_diff(q[i]) <= 1), "seam between {a:?} {p:?} and {b:?} {q:?}");
    }
}

/// What dims the screen (the lock's wallpaper, the room behind a sheet) is a wash: the same everywhere, to the
/// screen's edges. As a see-through card it had a lit frame 2 px wide at the edges and, from the card's sheen
/// kept in 8 bits, a faint line every few hundred rows (seen on the phone's lock screen).
#[test]
fn a_wash_dims_evenly_to_its_edges_and_a_cards_sheen_shows_no_bands() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let grey = Paint::Backdrop { top: [0.5; 3], bottom: [0.5; 3], glows: vec![] };
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], grey.clone());
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Wash { color: [0.0, 0.0, 0.0, 0.4] });
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    let mid = px(&shot, W / 2, H / 2);
    assert!(near(mid, [77, 77, 77], 2), "{mid:?}");
    for (x, y) in [(0, 0), (1, 300), (W - 1, 300), (180, 0), (180, 1), (180, H - 1), (W - 1, H - 1), (90, 500)] {
        assert_eq!(px(&shot, x, y), mid, "a wash is one colour, at {x},{y} too");
    }
    // The same dimming as a card: its sheen runs from top to bottom. A row's mean never steps from the row
    // above by more than the sheen itself climbs (well under one 8-bit level; unsmoothed it stepped by one).
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], grey);
    s.add(
        [-20.0, -20.0],
        [W as f32 + 40.0, H as f32 + 40.0],
        Paint::Card { color: [0.0, 0.0, 0.0, 0.4], radius: 0.0, elevation: 0.0 },
    );
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    let row = |y: u32| (0..W).map(|x| f64::from(px(&shot, x, y)[0])).sum::<f64>() / f64::from(W);
    let rows: Vec<f64> = (0..H).map(row).collect();
    assert!(rows[0] - rows[H as usize - 1] > 3.0, "the sheen is there: {} to {}", rows[0], rows[H as usize - 1]);
    let step = rows.windows(2).map(|w| (w[0] - w[1]).abs()).fold(0.0, f64::max);
    assert!(step < 0.35, "a band: rows step by {step}");
}

#[test]
fn a_clipped_layer_shows_only_inside_its_clip() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Minimal);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    let a =
        s.add([50.0, 100.0], [200.0, 200.0], Paint::Card { color: [1.0, 0.0, 0.0, 1.0], radius: 0.0, elevation: 0.0 });
    s.place(a).unwrap().clip = Some(Rect::new(0.0, 150.0, W as f32, 100.0));
    let mut history = render::History::default();
    let whole = Rect::new(0.0, 0.0, W as f32, H as f32);
    history.clip(&s, whole, 0);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(near(px(&shot, 150, 200), [255, 0, 0], 2), "inside the clip");
    for y in [120, 149, 250, 290] {
        assert!(near(px(&shot, 150, y), [0, 0, 0], 2), "cut at {y}: {:?}", px(&shot, 150, y));
    }
    // Scrolling the layer under its clip damages only the clip's part of it.
    s.place(a).unwrap().at = [50.0, 60.0];
    let d = history.clip(&s, whole, 1).expect("partial");
    assert_eq!(d, [Rect::new(50.0, 150.0, 200.0, 100.0)]);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, Some(&d));
    assert!(near(px(&shot, 150, 240), [255, 0, 0], 2));
    assert!(near(px(&shot, 150, 255), [0, 0, 0], 2));
}

#[test]
fn a_fading_group_is_painted_ahead_from_its_members_and_composed_as_one_layer() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    draw(&ctx, &mut screen, &mut r, &s, None);
    // A window (a card with a card inside, both opaque) arrives transparent, in a group not live yet.
    let g = s.add([40.0, 100.0], [280.0, 400.0], Paint::Group);
    let win =
        s.add([40.0, 100.0], [280.0, 400.0], Paint::Card { color: [0.0, 0.0, 1.0, 1.0], radius: 0.0, elevation: 0.0 });
    let row =
        s.add([60.0, 140.0], [240.0, 80.0], Paint::Card { color: [1.0, 0.0, 0.0, 1.0], radius: 0.0, elevation: 0.0 });
    for m in [win, row] {
        s.place(m).unwrap().group = Some(g);
    }
    s.place(g).unwrap().live = false;
    // The screen composed, the members painted and the group made are more than one frame can do (D36): the
    // members first (shown on their own), the group from them on the next frame, ahead.
    let (st, alone) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed, st.waiting), (2, 3, 1), "members");
    assert_eq!(r.waiting(), [g]);
    // Painted, at opacity and scale 1 (a leaving window on the frame of its removal): it shows exactly its members'
    // pixels, so it is composed in their place, one layer for both.
    let (st, instead) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed, st.waiting), (1, 2, 0), "group painted ahead, composed for its members");
    for (x, y) in [(180, 180), (180, 330), (50, 330), (39, 330), (180, 99)] {
        assert!(
            near(
                px(&instead, x, y),
                {
                    let a = px(&alone, x, y);
                    [a[0], a[1], a[2]]
                },
                1
            ),
            "{x},{y}: {:?} vs {:?}",
            px(&instead, x, y),
            px(&alone, x, y)
        );
    }
    // Live at half opacity: one layer over the backdrop. Members drawn separately at half opacity would show the
    // blue window through the red row; as one layer the row is red over black only.
    {
        let gl = s.place(g).unwrap();
        gl.live = true;
        gl.opacity = 0.5;
        gl.scale = 0.9;
    }
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed), (0, 2), "nothing repainted; backdrop and group");
    // (The backdrop's own light shows under the half-transparent group, alike in all three channels.)
    let mid = px(&shot, 180, 180);
    assert!(mid[0].abs_diff(128) <= 16 && mid[2].abs_diff(mid[1]) <= 2, "row through the group: {mid:?}");
    let win = px(&shot, 180, 330);
    assert!(win[2].abs_diff(128) <= 16 && win[0].abs_diff(win[1]) <= 2 && win[0] < 20, "window: {win:?}");
    // Scaled around the group's centre (180, 250): the window's left edge at 40 moves to 54.
    assert!(px(&shot, 50, 330)[2] < 30 && px(&shot, 58, 330)[2] > 110);
    // A member changing repaints it and the group.
    s.set_paint(row, Paint::Card { color: [0.0, 1.0, 0.0, 1.0], radius: 0.0, elevation: 0.0 });
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 2);
    assert!(px(&shot, 180, 180)[1] > 120 && px(&shot, 180, 180)[0] < 20);
    // At rest the group is no longer live: its members show on their own again.
    s.place(g).unwrap().live = false;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed), (0, 3));
    assert!(near(px(&shot, 180, 180), [0, 255, 0], 16) && near(px(&shot, 50, 330), [0, 0, 255], 16));
}

#[test]
fn a_hidden_window_is_painted_ahead_over_frames_within_the_budget_and_reported_waiting_until_ready() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    let (w, h) = (W as f32, H as f32);
    s.add([0.0, 0.0], [w, h], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    draw(&ctx, &mut screen, &mut r, &s, None);
    // A window as big as the screen, with four rows a quarter of it each: arriving in a group at opacity 0.
    let g = s.add([0.0, 0.0], [w, h], Paint::Group);
    let card = |c: [f32; 4]| Paint::Card { color: c, radius: 0.0, elevation: 0.0 };
    let mut members = vec![s.add([0.0, 0.0], [w, h], card([0.0, 0.0, 1.0, 1.0]))];
    for i in 0..4 {
        members.push(s.add([0.0, h * 0.25 * i as f32], [w, h * 0.25], card([1.0, 0.0, 0.0, 1.0])));
    }
    for &m in &members {
        s.place(m).unwrap().group = Some(g);
    }
    s.place(g).unwrap().opacity = 0.0;
    // Each frame composes the screen (0.375 of what it can do, 1.45) and paints ahead what fits beside that: the
    // window (1.045), three rows (0.295 each), the last row, then the group (the whole screen) on its own. Until
    // then the group is reported waiting, and nothing new is composed.
    let mut frames = vec![];
    loop {
        let (st, _) = draw(&ctx, &mut screen, &mut r, &s, None);
        assert_eq!(st.composed, 1, "only the backdrop shows");
        // The list also names the hidden layers still to paint; `waiting` counts the groups.
        assert_eq!(r.waiting().contains(&g), st.waiting == 1);
        frames.push((st.painted, st.waiting));
        if st.waiting == 0 {
            break;
        }
        assert!(frames.len() < 10);
    }
    assert_eq!(frames, [(1, 1), (3, 1), (1, 1), (1, 0)]);
    // Ready: it shows as one layer (covering the backdrop), nothing repainted.
    s.place(g).unwrap().opacity = 1.0;
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, st.composed, st.hidden), (0, 1, 1));
    let p = px(&shot, 180, 80);
    assert!(p[0] > 150 && p[2] < 60, "a row over the window: {p:?}");
}

#[test]
fn an_old_card_faded_over_its_new_colour_shows_the_colour_between_them() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let card = |c: [f32; 4]| Paint::Card { color: c, radius: 24.0, elevation: 0.0 };
    let (blue, red) = ([0.1, 0.2, 0.9, 1.0], [0.95, 0.3, 0.2, 1.0]);
    let mid: [f32; 4] = std::array::from_fn(|i| (blue[i] + red[i]) * 0.5);
    let scene = |layers: &[(Paint, f32)]| {
        let mut s = Scene::new(Mode::Beautiful);
        s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
        for (p, o) in layers {
            let id = s.add([40.0, 100.0], [280.0, 300.0], p.clone());
            s.place(id).unwrap().opacity = *o;
        }
        s
    };
    // The toolkit's colour change half-way (D32 (3)): new colour under, old over it at half opacity.
    // (A renderer each: the two scenes' layers have the same ids.)
    let (_, fading) = draw(&ctx, &mut screen, &mut r, &scene(&[(card(red), 1.0), (card(blue), 0.5)]), None);
    let mut r = Gles::new(&ctx).unwrap();
    let (_, direct) = draw(&ctx, &mut screen, &mut r, &scene(&[(card(mid), 1.0)]), None);
    // The same pixels across the card and its shading (within 3 levels: the sheen near its top adds a little light
    // too, which clips the same way). At its rim (1-2 px) the edge light, added on top of the
    // colour, clips where a channel is near full (red's 0.95) in the 8-bit cache, so the pair there falls short of
    // the halfway colour's light by up to 18 levels, for the length of the fade.
    let diff = |x, y| {
        let (a, b) = (px(&fading, x, y), px(&direct, x, y));
        (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap()
    };
    for (x, y) in [(180, 250), (300, 380), (100, 300), (250, 160)] {
        assert!(diff(x, y) <= 3, "inside at ({x}, {y}): {}", diff(x, y));
    }
    for (x, y) in [(41, 250), (319, 250), (180, 102), (60, 120)] {
        assert!(diff(x, y) <= 20, "rim at ({x}, {y}): {}", diff(x, y));
    }
}

#[test]
fn pixel_layers_show_their_pixels_top_row_first_and_a_new_frame_repaints() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let frame = |top: [u8; 4], bottom: [u8; 4], n: u64| {
        let (w, h) = (64u32, 48u32);
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for _ in 0..w {
                v.extend_from_slice(&if y < h / 2 { top } else { bottom });
            }
        }
        Paint::Pixels(render::Pixels { width: w, height: h, frame: n, memory: std::rc::Rc::new(v) })
    };
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    let id = s.add([50.0, 60.0], [64.0, 48.0], frame([255, 0, 0, 255], [0, 0, 255, 255], 1));
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 2);
    assert!(near(px(&shot, 80, 65), [255, 0, 0], 2), "top: {:?}", px(&shot, 80, 65));
    assert!(near(px(&shot, 80, 100), [0, 0, 255], 2), "bottom: {:?}", px(&shot, 80, 100));

    // The same frame again paints nothing; the next one repaints the layer.
    let (st, _) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 0);
    s.set_paint(id, frame([0, 255, 0, 255], [0, 255, 0, 255], 2));
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 1);
    assert!(near(px(&shot, 80, 65), [0, 255, 0], 2));

    // Memory too small for the size it claims draws nothing (the layer stays clear).
    let short = render::Pixels { width: 64, height: 48, frame: 3, memory: std::rc::Rc::new(vec![255u8; 100]) };
    s.set_paint(id, Paint::Pixels(short));
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(near(px(&shot, 80, 65), [0, 0, 0], 2), "short: {:?}", px(&shot, 80, 65));
}

/// Pixel memory that is a texture already (an imported dma-buf, D66), its rows wider than the frame.
#[derive(Debug)]
struct Texture(u32, u32);

// SAFETY: no bytes to read (an empty slice); the texture lives as long as the test's context.
unsafe impl render::PixelMemory for Texture {
    fn bytes(&self) -> (*const u8, usize) {
        (std::ptr::NonNull::<u8>::dangling().as_ptr(), 0)
    }
    fn texture(&self) -> Option<(u32, u32)> {
        Some((self.0, self.1))
    }
}

#[test]
fn pixel_memory_with_a_texture_is_composed_straight_from_it() {
    use gles::c;
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    // A texture 80 texels wide holding a frame 64 x 48 (a texture may be wider than its frame): red rows on top, blue below.
    let (row, w, h) = (80u32, 64u32, 48u32);
    let mut v: Vec<u8> = Vec::with_capacity((row * h * 4) as usize);
    for y in 0..h {
        for _ in 0..row {
            v.extend_from_slice(if y < h / 2 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
        }
    }
    let gl = &ctx.gl;
    let mut tex = 0;
    // SAFETY: GL calls on the current context; `v` holds row * h texels.
    unsafe {
        (gl.glGenTextures)(1, &mut tex);
        (gl.glBindTexture)(c::TEXTURE_2D, tex);
        (gl.glTexStorage2D)(c::TEXTURE_2D, 1, c::RGBA8, row as i32, h as i32);
        (gl.glTexSubImage2D)(
            c::TEXTURE_2D,
            0,
            0,
            0,
            row as i32,
            h as i32,
            c::RGBA,
            c::UNSIGNED_BYTE,
            v.as_ptr().cast(),
        );
        (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MIN_FILTER, c::LINEAR);
        (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MAG_FILTER, c::LINEAR);
    }
    let memory = std::rc::Rc::new(Texture(tex, row));
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Backdrop { top: [0.5; 3], bottom: [0.5; 3], glows: vec![] });
    let pixels = |n: u64| Paint::Pixels(render::Pixels { width: w, height: h, frame: n, memory: memory.clone() });
    let id = s.add([50.0, 60.0], [w as f32, h as f32], pixels(1));
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(near(px(&shot, 80, 65), [255, 0, 0], 2), "top: {:?}", px(&shot, 80, 65));
    assert!(near(px(&shot, 80, 100), [0, 0, 255], 2), "bottom: {:?}", px(&shot, 80, 100));
    // Only the frame's own columns show: the texture's last 16 texels stay outside the layer.
    assert!(near(px(&shot, 50 + 63, 65), [255, 0, 0], 2));
    assert!(
        near(px(&shot, 50 + 66, 65), [128, 128, 128], 2),
        "past the frame (the backdrop): {:?}",
        px(&shot, 50 + 66, 65)
    );

    // Back to copied pixels: the layer gets a cache of its own again; the texture is still the test's.
    let green = [0u8, 255, 0, 255].repeat((w * h) as usize);
    s.set_paint(id, Paint::Pixels(render::Pixels { width: w, height: h, frame: 2, memory: std::rc::Rc::new(green) }));
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(near(px(&shot, 80, 100), [0, 255, 0], 2), "copied: {:?}", px(&shot, 80, 100));
    s.set_paint(id, pixels(3));
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(near(px(&shot, 80, 100), [0, 0, 255], 2), "the texture again: {:?}", px(&shot, 80, 100));
}

#[test]
fn a_sky_fills_the_screen_to_its_edges_and_moves_with_its_paint() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    let dark = Glow { at: [0.5, 0.5], color: [0.0; 3], strength: 0.0, falloff: 1.0 };
    let band = Band { y: 0.5, phase: [0.0; 2], strength: 0.0, colors: [[0.0; 3]; 2] };
    let mut sky = Sky { top: [0.5; 3], bottom: [0.5; 3], glows: [dark; 4], band };
    let id = s.add([0.0, 0.0], [W as f32, H as f32], Paint::Sky(Box::new(sky.clone())));
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    // Painted a quarter size and scaled up: the edges are sky, no rim from the slot's border (dither: ±1).
    for (x, y) in [(0, 0), (W - 1, 0), (0, H - 1), (W - 1, H - 1), (0, H / 2), (W / 2, 0)] {
        assert!(near(px(&shot, x, y), [128, 128, 128], 2), "({x}, {y}): {:?}", px(&shot, x, y));
    }
    // A light shape in the middle shows; the paint changes, the frame repaints it.
    sky.glows[0] = Glow { at: [0.5, 0.5], color: [1.0, 1.0, 1.0], strength: 0.4, falloff: 20.0 };
    s.set_paint(id, Paint::Sky(Box::new(sky)));
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(st.painted, 1);
    assert!(px(&shot, W / 2, H / 2)[0] > 200, "{:?}", px(&shot, W / 2, H / 2));
    assert!(near(px(&shot, 0, 0), [128, 128, 128], 2));
}

#[test]
fn a_hidden_layer_waits_for_a_frame_with_room_and_is_painted_all_the_same_when_none_comes() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    let (w, h) = (W as f32, H as f32);
    let card = |c: [f32; 4]| Paint::Card { color: c, radius: 0.0, elevation: 0.0 };
    // Two layers as big as the screen show; a third (a page in its new colour, D36) is still transparent.
    s.add([0.0, 0.0], [w, h], Paint::Backdrop { top: [0.0; 3], bottom: [0.0; 3], glows: vec![] });
    s.add([0.0, 0.0], [w, h], card([0.0, 0.0, 1.0, 0.5]));
    draw(&ctx, &mut screen, &mut r, &s, None);
    let page = s.add([0.0, 0.0], [w, h], card([1.0, 0.0, 0.0, 1.0]));
    s.place(page).unwrap().opacity = 0.0;
    // While every frame composes both layers whole (something moves all over the screen), the page has no room:
    // it waits, reported as waiting, and nothing is painted.
    for _ in 0..30 {
        let (st, _) = draw(&ctx, &mut screen, &mut r, &s, None);
        assert_eq!((st.painted, r.waiting()), (0, &[page][..]));
    }
    // It has waited half a second: painted all the same.
    let (st, _) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!((st.painted, r.waiting().len()), (1, 0));
    // In a frame that composes little (nothing moves: only a corner is redrawn) a page is painted at once.
    let next = s.add([0.0, 0.0], [w, h], card([0.0, 1.0, 0.0, 1.0]));
    s.place(next).unwrap().opacity = 0.0;
    let corner = [Rect::new(0.0, 0.0, 40.0, 40.0)];
    let (st, _) = draw(&ctx, &mut screen, &mut r, &s, Some(&corner));
    assert_eq!((st.painted, r.waiting().len()), (1, 0));
    // The same quiet frame, but the toolkit has already used most of it (it built a new page): the page waits
    // for the next frame, which paints it.
    let third = s.add([0.0, 0.0], [w, h], card([0.0, 1.0, 1.0, 1.0]));
    s.place(third).unwrap().opacity = 0.0;
    r.used(9.0);
    let (st, _) = draw(&ctx, &mut screen, &mut r, &s, Some(&corner));
    assert_eq!((st.painted, r.waiting()), (0, &[third][..]));
    let (st, _) = draw(&ctx, &mut screen, &mut r, &s, Some(&corner));
    assert_eq!((st.painted, r.waiting().len()), (1, 0), "told for one frame only");
}

/// Two cards, a glass pane over their lower halves and the gap between them.
fn glassy(mode: Mode) -> (Scene, render::LayerId, render::LayerId) {
    let (mut s, a, _) = home(mode);
    let g = s.add(
        [20.0, 160.0],
        [320.0, 140.0],
        Paint::Glass { radius: 28.0, tint: [1.0, 1.0, 1.0, 0.1], blur: 12.0, bend: 10.0 },
    );
    (s, a, g)
}

#[test]
fn glass_shows_what_lies_behind_blurred_lit_from_the_light_and_kept_while_still() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, a, _) = glassy(Mode::Beautiful);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    // Behind the glass the red card shows through, softened and a little lighter (the tint).
    let red = px(&shot, 100, 200);
    assert!(red[0] > 150 && red[0] > red[2] + 80, "red through glass: {red:?}");
    assert!(red[1] > 10, "tinted, not the bare card: {red:?}");
    // The blur carries red past the card's edge into the gap, where without glass it is dark.
    let spill = px(&shot, 166, 200);
    let bare = px(&shot, 166, 120);
    assert!(spill[0] > bare[0] + 15, "blurred past the edge: glass {spill:?}, bare {bare:?}");
    // Light from above: the top rim is brighter than the bottom rim.
    let (top, bottom) = (px(&shot, 180, 161), px(&shot, 180, 298));
    let sum = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    assert!(sum(top) > sum(bottom) + 30, "top rim {top:?} bottom rim {bottom:?}");
    assert_eq!(r.backdrops_made(), 1);

    // Nothing moved: the backdrop is kept.
    draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(r.backdrops_made(), 1);
    // A card under it moves: made again, and a frame limited to the damage matches a whole frame.
    let before = s.record();
    s.place(a).unwrap().at = [60.0, 110.0];
    let d = damage(&before, &s.record(), Rect::new(0.0, 0.0, W as f32, H as f32));
    let (_, partial) = draw(&ctx, &mut screen, &mut r, &s, Some(&d));
    assert_eq!(r.backdrops_made(), 2);
    let (_, whole) = draw(&ctx, &mut screen, &mut r, &s, None);
    let differing =
        partial.chunks(4).zip(whole.chunks(4)).filter(|(p, w)| (0..3).any(|i| p[i].abs_diff(w[i]) > 1)).count();
    assert_eq!(differing, 0, "damage under glass redraws the whole pane");

    // A tilt moves the light: the pane is damaged and its rims change; its backdrop stays.
    let before = s.record();
    s.light = [0.0, 1.0];
    assert!(!damage(&before, &s.record(), Rect::new(0.0, 0.0, W as f32, H as f32)).is_empty(), "a tilt redraws glass");
    let (_, tilted) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(sum(px(&tilted, 180, 298)) > sum(px(&tilted, 180, 161)), "lit from below now");
    assert_eq!(r.backdrops_made(), 2);
    // The sheen slides with it over the face, inside the edge's band too: the upper part was brighter lit from
    // above, the lower part is brighter lit from below.
    let (up, down) = ((166, 185), (166, 268));
    assert!(sum(px(&whole, up.0, up.1)) > sum(px(&tilted, up.0, up.1)) + 8, "upper face");
    assert!(sum(px(&tilted, down.0, down.1)) > sum(px(&whole, down.0, down.1)) + 8, "lower face");
}

#[test]
fn glass_fading_in_a_group_stays_see_through() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, _, pane) = glassy(Mode::Beautiful);
    // The pane arrives in a group (the home fading in after an unlock), half faded in.
    let g = s.add([20.0, 160.0], [320.0, 140.0], Paint::Group);
    s.place(pane).unwrap().group = Some(g);
    draw(&ctx, &mut screen, &mut r, &s, None);
    s.place(g).unwrap().opacity = 0.5;
    draw(&ctx, &mut screen, &mut r, &s, None);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    // The red card under it shows through: not a near-white card over it.
    let p = px(&shot, 100, 200);
    assert!(p[0] > 150 && p[1] < 60 && p[2] < 60, "red through the fading pane: {p:?}");
}

#[test]
fn glass_on_glass_reads_the_outer_backdrop_and_makes_none_of_its_own() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, _, _) = glassy(Mode::Beautiful);
    // A tile on the pane, over the red card: one backdrop for both (each costs render passes on a tiled GPU).
    let tile = s.add(
        [60.0, 180.0],
        [80.0, 60.0],
        Paint::Glass { radius: 12.0, tint: [0.0, 0.0, 1.0, 0.3], blur: 12.0, bend: 4.0 },
    );
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(r.backdrops_made(), 1, "the tile reads the pane's backdrop");
    // Inside the tile: the red card through both tints, bluer than the pane beside it.
    let (inside, beside) = (px(&shot, 100, 210), px(&shot, 100, 270));
    assert!(inside[0] > 90, "red still shows through: {inside:?}");
    assert!(inside[2] > beside[2] + 30, "the tile's blue on top: tile {inside:?} pane {beside:?}");
    // Something between them over the tile: it makes its own.
    let between =
        s.add([70.0, 190.0], [20.0, 20.0], Paint::Card { color: [0.0, 1.0, 0.0, 1.0], radius: 0.0, elevation: 0.0 });
    s.order(&[between, tile]);
    draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(r.backdrops_made(), 2, "the pane's is kept (nothing under it changed), the tile makes its own");
}

#[test]
fn glass_in_minimal_mode_is_a_card_of_its_tint() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (s, _, _) = glassy(Mode::Minimal);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    let p = px(&shot, 100, 200);
    assert!(p[1] > 180 && p[2] > 180, "a light card over the red: {p:?}");
    assert_eq!(r.backdrops_made(), 0);
}

#[test]
fn a_glass_panes_cheap_middle_meets_its_edge_without_a_seam() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (s, _, _) = glassy(Mode::Beautiful);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    // The pane at [20, 160] 320 x 140, band 25, radius 28: its middle starts 33.4 px in (x 54, y 194), drawn by
    // the cheap shader; the pixel before it by the full one. Both must be the same picture.
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 3);
    for ((ax, ay), (bx, by)) in [((53, 230), (54, 230)), ((180, 193), (180, 194)), ((306, 230), (307, 230))] {
        let (a, b) = (px(&shot, ax, ay), px(&shot, bx, by));
        assert!(near(a, b), "seam at ({bx}, {by}): ring {a:?}, middle {b:?}");
    }
}

#[test]
fn what_an_opaque_glass_pane_hides_is_left_out_of_compose_but_still_shows_in_its_backdrop() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, _, _) = home(Mode::Beautiful);
    // A dim over the whole screen (blended: the GPU shades every pixel of it), then a green bar as wide as the
    // pane behind it (inside the pane's full-width band, outside the box inside its corners), then the pane.
    let dim = s.add(
        [0.0, 0.0],
        [W as f32, H as f32],
        Paint::Card { color: [0.0, 0.0, 0.0, 0.4], radius: 0.0, elevation: 0.0 },
    );
    let bar =
        s.add([22.0, 220.0], [316.0, 40.0], Paint::Card { color: [0.0, 1.0, 0.0, 1.0], radius: 0.0, elevation: 0.0 });
    let pane = s.add(
        [20.0, 160.0],
        [320.0, 140.0],
        Paint::Glass { radius: 28.0, tint: [1.0, 1.0, 1.0, 0.1], blur: 12.0, bend: 10.0 },
    );
    s.order(&[dim, bar, pane]);
    let (st, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert!(st.hidden >= 1, "the bar behind the pane is not composed: {st:?}");
    // The dim is drawn around the pane (cut: its middle is shaded only once, by the pane).
    let outside = px(&shot, 180, 100);
    let lower = px(&shot, 180, 400);
    assert!(outside.iter().zip(lower).all(|(a, b)| a.abs_diff(b) <= 40), "dim on both sides: {outside:?} {lower:?}");
    // The bar still shows through the pane, blurred: greener over it than beside it.
    let (over, beside) = (px(&shot, 180, 240), px(&shot, 180, 180));
    assert!(over[1] > beside[1] + 30 && over[1] > over[0], "green through the pane: over {over:?} beside {beside:?}");
}

#[test]
fn panes_made_in_one_frame_each_show_only_what_lies_behind_them() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, _, _) = home(Mode::Beautiful);
    // One pane over the red card, one over the blue: both made this frame, side by side in one atlas.
    let glass = Paint::Glass { radius: 12.0, tint: [1.0, 1.0, 1.0, 0.05], blur: 12.0, bend: 6.0 };
    s.add([30.0, 90.0], [140.0, 140.0], glass.clone());
    s.add([190.0, 90.0], [140.0, 140.0], glass);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    assert_eq!(r.backdrops_made(), 2);
    for (x, red) in [(100, true), (40, true), (160, true), (260, false), (200, false), (320, false)] {
        let p = px(&shot, x, 160);
        let (mine, other) = if red { (p[0], p[2]) } else { (p[2], p[0]) };
        assert!(mine > other + 60, "pane pixel ({x}, 160) shows the other pane's card: {p:?}");
    }
}

#[test]
fn a_pane_that_grows_keeps_its_textures_and_shows_the_same_as_one_made_at_that_size() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let (mut s, _, _) = home(Mode::Beautiful);
    let glass = Paint::Glass { radius: 16.0, tint: [1.0, 1.0, 1.0, 0.05], blur: 12.0, bend: 8.0 };
    // A big pane over the cards, gone again: its textures are kept, holding the cards.
    let big = s.add([10.0, 70.0], [340.0, 190.0], glass.clone());
    draw(&ctx, &mut screen, &mut r, &s, None);
    s.remove(big);
    draw(&ctx, &mut screen, &mut r, &s, None);
    // A panel pulled down from the top takes them, and grows a few pixels a frame. It reaches the screen's right
    // edge, which cuts its backdrop's region short there: the lens reads past the region's end.
    let pw = W as f32 - 20.0;
    let pane = s.add([20.0, 0.0], [pw, 100.0], glass);
    draw(&ctx, &mut screen, &mut r, &s, None);
    for h in [104.0, 108.0, 112.0] {
        s.resize(pane, [pw, h]);
        draw(&ctx, &mut screen, &mut r, &s, None);
    }
    assert_eq!(r.backdrop_textures_made(), 1, "a later pane and a pane growing a little reuse the textures");
    let (_, grown) = draw(&ctx, &mut screen, &mut r, &s, None);

    // The same scene drawn by a renderer that never saw the other panes: the part of the textures not in use
    // (the cards, from the big pane) is never read.
    let mut fresh = Gles::new(&ctx).unwrap();
    let (_, want) = draw(&ctx, &mut screen, &mut fresh, &s, None);
    let worst = grown.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    assert!(worst <= 2, "the pane reads outside what its backdrop holds: off by {worst}");
}

#[test]
fn a_pane_at_the_screen_edge_bends_what_lies_behind_it_as_at_its_other_edge() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Card { color: [0.9, 0.9, 0.9, 1.0], radius: 0.0, elevation: 0.0 });
    // Lit from straight above: the side edges get no rim and no wall, so both should look the same.
    s.light = [0.0, -1.0];
    let glass = Paint::Glass { radius: 16.0, tint: [1.0, 1.0, 1.0, 0.05], blur: 12.0, bend: 8.0 };
    // Flush with the right edge: its backdrop's region ends at the pane there, and the lens reads past it.
    s.add([W as f32 - 160.0, 200.0], [160.0, 200.0], glass);
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    for depth in [1, 3, 6] {
        let (left, right) = (px(&shot, W - 160 + depth, 300), px(&shot, W - 1 - depth, 300));
        let off = (0..3).map(|c| left[c].abs_diff(right[c])).max().unwrap_or(0);
        assert!(off <= 3, "{depth} px in: left {left:?}, right {right:?}");
    }
}

#[test]
fn straight_glass_edges_take_a_cheaper_shader_that_draws_the_same() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let (mut s, _, _) = home(Mode::Beautiful);
    // Lit at a slant: every edge faces it differently (rim, glow, wall all show).
    s.light = [0.6, -0.8];
    // A heavy frost (one lens read): the cheaper shader's case. Over the cards, so the lens has edges to bend.
    let glass = Paint::Glass { radius: 18.0, tint: [1.0, 1.0, 1.0, 0.08], blur: 32.0, bend: 14.0 };
    s.add([24.0, 60.0], [312.0, 220.0], glass);
    let mut shot = |edge: bool| {
        let mut r = Gles::new(&ctx).unwrap();
        r.edge_shader(edge);
        draw(&ctx, &mut screen, &mut r, &s, None).1
    };
    let (cheap, full) = (shot(true), shot(false));
    let worst = cheap.iter().zip(&full).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
    assert!(worst <= 1, "the straight-edge shader differs from the full one by {worst}");
    drop(shot);
    assert_ne!(cheap, shot_without_pane(&ctx, &mut screen), "the pane shows");
}

fn shot_without_pane(ctx: &Context, screen: &mut Screen) -> Vec<u8> {
    let (s, _, _) = home(Mode::Beautiful);
    let mut r = Gles::new(ctx).unwrap();
    draw(ctx, screen, &mut r, &s, None).1
}

#[test]
fn a_thin_bright_line_behind_frosted_glass_blurs_to_one_soft_hump_not_copies() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let mut s = Scene::new(Mode::Beautiful);
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Card { color: [0.0, 0.0, 0.0, 1.0], radius: 0.0, elevation: 0.0 });
    // A status bar's thin icon stroke: 3 px of white, at a place that is no multiple of the backdrop's texels.
    s.add([181.0, 0.0], [3.0, H as f32], Paint::Card { color: [1.0, 1.0, 1.0, 1.0], radius: 0.0, elevation: 0.0 });
    // The quick panel's frost, no lens, no tint: only the blur shows.
    let glass = Paint::Glass { radius: 0.0, tint: [0.0, 0.0, 0.0, 0.0], blur: 32.0, bend: 0.0 };
    s.add([40.0, 200.0], [280.0, 240.0], glass);
    s.light = [0.0, 0.0];
    let (_, shot) = draw(&ctx, &mut screen, &mut r, &s, None);
    let row: Vec<i32> = (60..300).map(|x| px(&shot, x, 320)[0] as i32).collect();
    let (peak, top) = row.iter().enumerate().max_by_key(|(_, v)| **v).map(|(i, v)| (i, *v)).unwrap();
    assert!(top > row[0] + 16 && top < 200, "a soft hump, neither gone nor sharp: {top} over {}", row[0]);
    // Falling away from the top on both sides (1 level of rounding allowed): one hump.
    for w in row[peak..]
        .windows(2)
        .chain(row[..=peak].windows(2).map(|w| [w[1], w[0]]).collect::<Vec<_>>().iter().map(|a| &a[..]))
    {
        assert!(w[1] <= w[0] + 1, "a second hump beside the first (copies): {row:?}");
    }
}

#[test]
fn the_simpler_glass_bends_nothing_and_switching_makes_the_backdrops_again() {
    let ctx = match Context::headless() {
        Ok(c) => c,
        Err(e) => return eprintln!("no host GL ({e}): skipped"),
    };
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).unwrap();
    let mut r = Gles::new(&ctx).unwrap();
    let scene = |bend: f32| {
        let (mut s, _, _) = home(Mode::Beautiful);
        s.add(
            [20.0, 80.0],
            [320.0, 200.0],
            Paint::Glass { radius: 16.0, tint: [1.0, 1.0, 1.0, 0.05], blur: 12.0, bend },
        );
        s
    };
    let (st, full) = draw(&ctx, &mut screen, &mut r, &scene(14.0), None);
    assert_eq!(st.glass, 1);
    let full: Vec<u8> = full.to_vec();
    r.set_glass_lite(true);
    let before = r.backdrops_made();
    let (_, lite) = draw(&ctx, &mut screen, &mut r, &scene(14.0), None);
    assert!(r.backdrops_made() > before, "the simpler glass makes its own backdrop");
    let lite: Vec<u8> = lite.to_vec();
    let (_, flat) = draw(&ctx, &mut screen, &mut r, &scene(0.0), None);
    let differ = |a: &[u8], b: &[u8]| a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 2).count();
    assert_eq!(differ(&lite, &flat), 0, "the simpler glass draws a bent pane as an unbent one");
    assert!(differ(&lite, &full) > 1000, "and differs from the full glass");
}
