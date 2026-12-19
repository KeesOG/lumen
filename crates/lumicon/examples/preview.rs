//! Dev tool: draws icon files side by side into a PNG on a dark backdrop (`cargo run -p lumicon --example preview
//! -- out.png size icon...`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (out, px, files) = match args.as_slice() {
        [out, px, files @ ..] if !files.is_empty() => (out, px.parse::<u32>().expect("size"), files),
        _ => return eprintln!("usage: preview out.png size icon..."),
    };
    let gap = px / 4;
    let (w, h) = ((px + gap) * files.len() as u32 + gap, px + 2 * gap);
    let mut img = vec![0u8; (w * h * 4) as usize];
    for p in img.chunks_mut(4) {
        p.copy_from_slice(&[24, 22, 48, 255]);
    }
    for (n, f) in files.iter().enumerate() {
        let icon = lumicon::Icon::parse(&std::fs::read(f).expect("read")).unwrap_or_else(|e| panic!("{f}: {e}"));
        let pix = lumicon::draw(&icon, px, 13.6, [90, 90, 120, 255]);
        let x0 = gap + n as u32 * (px + gap);
        for y in 0..px {
            for x in 0..px {
                let s = ((y * px + x) * 4) as usize;
                let d = (((y + gap) * w + x0 + x) * 4) as usize;
                let a = u32::from(pix[s + 3]);
                for i in 0..3 {
                    img[d + i] = (u32::from(pix[s + i]) + u32::from(img[d + i]) * (255 - a) / 255) as u8;
                }
            }
        }
    }
    std::fs::write(out, pngw::encode(w, h, &img)).expect("write");
}
