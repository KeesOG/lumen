//! Text speed on the host, same output before and after a change: `cargo run --release -p text --example textbench`.

use std::time::Instant;
fn main() {
    let data = std::fs::read("data/fonts/inter/Inter-Regular.ttf").unwrap();
    let font = text::Font::new(data).unwrap();
    let para =
        "The quick brown fox jumps over the lazy dog. Office affine ffi fl — 0123456789 ÀÉÎÕÜ ß ¿¡ «quotes» ".repeat(4);
    let t = Instant::now();
    let mut n = 0usize;
    for _ in 0..200 {
        let l = text::layout(&font, &para, 17.0, 320.0);
        n += l.lines.len();
    }
    let tl = t.elapsed() / 200;
    let ids: Vec<u16> = para.chars().map(|c| font.glyph(c)).collect();
    let t = Instant::now();
    let mut sum = 0u64;
    for size in [12.0f32, 17.0, 24.0, 48.0, 96.0] {
        for q in 0..4 {
            for &g in &ids {
                let b = text::rasterize(&font, g, size, q as f32 / 4.0);
                sum += b.data.iter().map(|&v| v as u64).sum::<u64>();
            }
        }
    }
    let tr = t.elapsed();
    println!("layout {:?}/para ({n} lines)  raster {:?} all  sum {sum}", tl, tr);
}
