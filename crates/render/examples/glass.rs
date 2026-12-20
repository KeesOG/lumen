//! Dev tool: living glass (D121) over sharp content, rendered on the host's GPU into a PNG, to look at the blur,
//! the lens at the edge and the lit rim. `cargo run -p render --example glass -- OUT.png [LIGHT_X LIGHT_Y]`

use gles::Context;
use render::gl::Gles;
use render::{Align, FontRef, Mode, Paint, Renderer, Scene, Sky};
use screen::{Screen, Want};

const W: u32 = 720;
const H: u32 = 900;

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let out = args.next().ok_or("usage: glass OUT.png [LIGHT_X LIGHT_Y]")?;
    let light: Vec<f32> = args.filter_map(|a| a.parse().ok()).collect();
    let ctx = Context::headless()?;
    let mut screen = Screen::open(&ctx, Want::Memory(W, H)).map_err(|e| e.to_string())?;
    let mut r = Gles::new(&ctx)?;
    let mut s = Scene::new(Mode::Beautiful);
    if let [x, y] = light[..] {
        s.light = [x, y];
    }
    let glow = |at, color, strength, falloff| render::Glow { at, color, strength, falloff };
    let sky = Sky {
        top: [0.10, 0.05, 0.30],
        bottom: [0.02, 0.03, 0.10],
        glows: [
            glow([0.3, 0.2], [0.5, 0.2, 0.9], 0.5, 6.0),
            glow([0.8, 0.5], [0.9, 0.2, 0.5], 0.4, 8.0),
            glow([0.2, 0.9], [0.1, 0.5, 0.6], 0.4, 6.0),
            glow([0.9, 0.9], [0.1, 0.2, 0.8], 0.4, 6.0),
        ],
        band: render::Band { y: 0.6, phase: [0.0, 1.0], strength: 0.5, colors: [[0.1, 0.5, 0.8], [0.4, 0.3, 0.9]] },
    };
    s.add([0.0, 0.0], [W as f32, H as f32], Paint::Sky(Box::new(sky)));
    // Sharp things behind: coloured stripes, tiles and lines of text.
    let colours = [[0.95, 0.3, 0.3, 1.0], [0.3, 0.8, 0.4, 1.0], [0.3, 0.5, 1.0, 1.0], [1.0, 0.8, 0.2, 1.0]];
    for i in 0..12 {
        let c = colours[i % 4];
        s.add([30.0 + i as f32 * 56.0, 120.0], [28.0, 420.0], Paint::Card { color: c, radius: 6.0, elevation: 0.0 });
    }
    let font = FontRef::new(
        text::Font::new(std::fs::read("data/fonts/inter/Inter-Regular.ttf").map_err(|e| e.to_string())?)
            .map_err(|e| format!("{e:?}"))?,
    );
    for (i, line) in ["Living light", "glass that bends", "what lies behind it"].iter().enumerate() {
        let paint = Paint::Text {
            text: line.to_string(),
            font: font.clone(),
            size: 64.0,
            color: [1.0; 4],
            align: Align::Start,
        };
        s.add([40.0, 580.0 + i as f32 * 80.0], [660.0, 80.0], paint);
    }
    // The panes: a big one over stripes and text, a pill over the stripes' ends.
    let tint = [1.0, 1.0, 1.0, 0.12];
    s.add([60.0, 360.0], [600.0, 300.0], Paint::Glass { radius: 48.0, tint, blur: 18.0, bend: 14.0 });
    s.add([120.0, 60.0], [480.0, 110.0], Paint::Glass { radius: 55.0, tint, blur: 10.0, bend: 18.0 });
    let target = screen.target(&ctx);
    // Twice: the first frame may paint text ahead.
    for _ in 0..3 {
        r.frame(&s, target, [W, H], screen.bgr(), None)?;
    }
    screen.present(&ctx).map_err(|e| e.to_string())?;
    let shot = screen.shot().map_err(|e| e.to_string())?;
    std::fs::write(&out, pngw::encode(W, H, &shot)).map_err(|e| e.to_string())?;
    println!("glass: wrote {out}");
    Ok(())
}
