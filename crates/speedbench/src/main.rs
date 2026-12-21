//! Speed audit (docs/SPEED.md): times Lumen's processor-heavy parts on the machine it runs on, one line each:
//! the best of several runs (the least disturbed one), and a rate where one makes sense. Host: `cargo run
//! --release -p speedbench`; phone: `cargo xtask run speedbench`. Dev only.

use std::hint::black_box;
use std::time::Instant;

/// Best time of `runs` runs of `f`, in milliseconds.
fn best(runs: usize, mut f: impl FnMut()) -> f64 {
    (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1e3
        })
        .fold(f64::INFINITY, f64::min)
}

fn line(name: &str, ms: f64, note: String) {
    println!("{name:<34} {ms:>9.3} ms  {note}");
}

/// The kernel's SHA-256 (AF_ALG "hash"): what this chip's own instructions do, as the kernel uses them.
fn kernel_sha256(data: &[u8]) -> Option<[u8; 32]> {
    #[repr(C)]
    struct SockaddrAlg {
        family: u16,
        kind: [u8; 14],
        feat: u32,
        mask: u32,
        name: [u8; 64],
    }
    unsafe extern "C" {
        fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
        fn bind(fd: i32, addr: *const SockaddrAlg, len: u32) -> i32;
        fn accept(fd: i32, addr: *mut u8, len: *mut u32) -> i32;
        fn send(fd: i32, buf: *const u8, len: usize, flags: i32) -> isize;
        fn read(fd: i32, buf: *mut std::ffi::c_void, len: usize) -> isize;
        fn close(fd: i32) -> i32;
    }
    const AF_ALG: i32 = 38;
    const SOCK_SEQPACKET: i32 = 5;
    const MSG_MORE: i32 = 0x8000;
    let mut addr = SockaddrAlg { family: AF_ALG as u16, kind: [0; 14], feat: 0, mask: 0, name: [0; 64] };
    addr.kind[..4].copy_from_slice(b"hash");
    addr.name[..6].copy_from_slice(b"sha256");
    let mut out = [0u8; 32];
    // SAFETY: plain socket calls with a valid address structure and buffers of the stated lengths; every
    // descriptor opened here is closed here.
    unsafe {
        let s = socket(AF_ALG, SOCK_SEQPACKET, 0);
        if s < 0 {
            return None;
        }
        if bind(s, &raw const addr, size_of::<SockaddrAlg>() as u32) != 0 {
            close(s);
            return None;
        }
        let op = accept(s, std::ptr::null_mut(), std::ptr::null_mut());
        if op < 0 {
            close(s);
            return None;
        }
        let mut ok = true;
        for (i, part) in data.chunks(64 * 1024).enumerate() {
            let more = if (i + 1) * 64 * 1024 < data.len() { MSG_MORE } else { 0 };
            ok &= send(op, part.as_ptr(), part.len(), more) == part.len() as isize;
        }
        ok &= read(op, out.as_mut_ptr().cast(), 32) == 32;
        close(op);
        close(s);
        ok.then_some(out)
    }
}

fn main() {
    println!(
        "speedbench on {} ({} cores)",
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(0, |n| n.get())
    );
    let mib = 1024 * 1024;

    // Memory: the floor under every copy and fill (a 720x1560 frame is 4.3 MiB).
    let frame = 720 * 1560 * 4;
    let src = vec![7u8; frame];
    let mut dst = vec![0u8; frame];
    let t = best(20, || dst.copy_from_slice(black_box(&src)));
    line("copy one frame (4.3 MiB)", t, format!("{:.0} MiB/s", frame as f64 / mib as f64 / t * 1e3));
    let t = best(20, || black_box(&mut dst).fill(0x20));
    line("fill one frame", t, format!("{:.0} MiB/s", frame as f64 / mib as f64 / t * 1e3));

    // Hashing: app images, the boot image and updates are checked with SHA-256.
    let data = vec![0x5au8; 8 * mib];
    let mut d = [0u8; 32];
    let t = best(5, || d = crypto::sha256(black_box(&data)));
    line("SHA-256, Lumen (libcrux), 8 MiB", t, format!("{:.0} MiB/s", 8.0 / t * 1e3));
    let mut k = None;
    let tk = best(5, || k = kernel_sha256(black_box(&data)));
    match k {
        Some(k) if k == d => {
            line("SHA-256, the kernel's, 8 MiB", tk, format!("{:.0} MiB/s, {:.1}x", 8.0 / tk * 1e3, t / tk))
        }
        Some(_) => println!("SHA-256, the kernel's: a different digest"),
        None => println!("SHA-256, the kernel's: not offered (AF_ALG)"),
    }

    // Signatures: every app install and system image is one hybrid check (D16).
    let secret = [9u8; 32];
    let public = crypto::ed25519_public(&secret);
    let msg = vec![1u8; 4096];
    if let Some(sig) = crypto::ed25519_sign(&msg, &secret) {
        let t = best(10, || assert!(crypto::ed25519_verify(black_box(&msg), &public, &sig)));
        line("Ed25519 verify", t, String::new());
    }
    let (sk, vk) = crypto::mldsa87_keypair([3u8; 32]);
    if let Some(sig) = crypto::mldsa87_sign(&sk, &msg, b"bench", [4u8; 32]) {
        let t = best(10, || assert!(crypto::mldsa87_verify(black_box(&vk), &msg, b"bench", &sig)));
        line("ML-DSA-87 verify", t, format!("signature {} bytes", sig.len()));
    }

    // The PIN stretch: Argon2id on 64 MiB, one pass (the phone uses 1/16 of RAM, at most 128 MiB).
    let m_kib = 64 * 1024;
    if let Ok(params) = argon2::Params::new(m_kib, 1, 1, Some(32)) {
        let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
        let mut memory = vec![argon2::Block::default(); m_kib as usize];
        let mut out = [0u8; 32];
        let t = best(3, || {
            let _ = a.hash_password_into_with_memory(b"123456", b"saltsaltsaltsalt", &mut out, &mut memory);
        });
        line("Argon2id, 64 MiB, 1 pass", t, format!("{:.0} MiB/s", 64.0 / t * 1e3));
    }

    // Text: every glyph is drawn once per size on the processor; every string is laid out.
    let font = text::Font::new(include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf").to_vec()).expect("font");
    let chars: Vec<u16> = (' '..='~').map(|c| font.glyph(c)).collect();
    for size in [26.0f32, 58.0] {
        let mut px = 0usize;
        let t = best(10, || {
            px = chars.iter().map(|g| text::rasterize(&font, *g, size, 0.0).data.len()).sum();
        });
        line(
            &format!("draw 95 glyphs at {size} px"),
            t,
            format!("{:.1} us a glyph, {:.0} ns a pixel", t * 1e3 / 95.0, t * 1e6 / px as f64),
        );
    }
    // Living type (D127): the same glyphs from the variable font, at rest and moved along both axes (each point
    // moved by `gvar`, the untouched ones inferred). This is what a frame of a moving weight costs per glyph.
    if let Ok(var) = text::Font::new(include_bytes!("../../../data/fonts/inter/InterVariable.ttf").to_vec()) {
        let moved = var.with(&[(*b"wght", 650.0), (*b"opsz", 20.0)]);
        for (name, f) in [("at rest", &var), ("moved", &moved)] {
            let chars: Vec<u16> = (' '..='~').map(|c| f.glyph(c)).collect();
            let t = best(10, || {
                black_box(chars.iter().map(|g| text::rasterize(f, *g, 36.0, 0.0).data.len()).sum::<usize>());
            });
            line(&format!("variable font {name}, 95 at 36 px"), t, format!("{:.1} us a glyph", t * 1e3 / 95.0));
        }
    }
    // The glyph's running sum (D129): 64 x 64 cells, the reference and the NEON one.
    let acc: Vec<f32> = (0..64 * 64).map(|i| ((i * 7919) % 2001) as f32 / 1000.0 - 1.0).collect();
    let mut cov = vec![0u8; acc.len()];
    let slow = best(200, || text::raster::coverage_for_bench(black_box(&acc), &mut cov, false));
    let fast = best(200, || text::raster::coverage_for_bench(black_box(&acc), &mut cov, true));
    line("glyph coverage sum, 64x64, Rust", slow, String::new());
    line("glyph coverage sum, 64x64, NEON", fast, format!("{:.1}x", slow / fast));
    // Where a glyph's time goes: reading the outline from the font, and adding its edges to the cells.
    struct Count(usize);
    impl text::Outline for Count {
        fn move_to(&mut self, _: f32, _: f32) {
            self.0 += 1;
        }
        fn line_to(&mut self, _: f32, _: f32) {
            self.0 += 1;
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
            self.0 += 1;
        }
        fn close(&mut self) {}
    }
    let mut segs = 0;
    let t = best(20, || {
        let mut c = Count(0);
        for g in &chars {
            font.outline(*g, &mut c);
        }
        segs = c.0;
    });
    line("read 95 outlines from the font", t, format!("{segs} segments, {:.0} ns each", t * 1e6 / segs.max(1) as f64));
    let para = "The key to your data can be tied to a secret inside this phone's chip. A thief who copies the \
                storage then cannot try PINs on a fast computer: every guess has to run on this phone.";
    let t = best(50, || {
        black_box(text::layout(&font, black_box(para), 26.0, 600.0));
    });
    line("lay out a paragraph (190 chars)", t, format!("{:.0} ns a character", t * 1e6 / para.len() as f64));
    let t = best(50, || {
        black_box(
            text::Font::new(black_box(include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf").to_vec())).is_ok(),
        );
    });
    line("open a font", t, String::new());

    // The start-up light (init draws it on the processor, before the GPU is up): one frame, 720x1560.
    let m = display::Mode { width: 720, height: 1560, stride: 720 * 4, format: display::PixelFormat::RGBA, buffers: 1 };
    let mut buf = vec![0u8; m.stride * m.height as usize];
    let (cx, cy) = (360.0, 400.0);
    let t = best(3, || glow::still(&m, &mut buf, cx, cy));
    line("start-up light, the whole picture", t, String::new());
    let g = glow::Gamma::default();
    // The sky with its halo alone (the first picture's larger part), the reference loop and the NEON one.
    let slow = best(5, || glow::base_with(&m, &g, black_box(&mut buf), cx, cy, false));
    let fast = best(5, || glow::base_with(&m, &g, black_box(&mut buf), cx, cy, true));
    line("sky with halo, Rust", slow, String::new());
    line("sky with halo, NEON", fast, format!("{:.1}x", slow / fast));
    glow::still(&m, &mut buf, cx, cy);
    let base = buf.clone();
    // One frame of the light, the reference loop and the NEON one (D129): blooming, and the ripple far out
    // (the widest it gets).
    for (name, pose) in
        [("blooming", glow::Pose::splash(0.4, true)), ("ripple far out", glow::Pose::splash(glow::BLOOM + 2.6, true))]
    {
        let slow = best(20, || glow::light_with(&m, &g, black_box(&base), &mut buf, cx, cy, &pose, false));
        let fast = best(20, || glow::light_with(&m, &g, black_box(&base), &mut buf, cx, cy, &pose, true));
        line(&format!("start-up light, {name}, Rust"), slow, "a 60 Hz frame is 16.7 ms".into());
        line(&format!("start-up light, {name}, NEON"), fast, format!("{:.1}x", slow / fast));
    }

    // The toolkit (X1): the home screen's view built, laid out and diffed after a change of state; a frame in
    // which only springs move; the quick panel following a finger (a rebuild every frame).
    if let Ok(mut ui) = shell::new_ui(720.0, 1560.0, 2.0, render::Mode::Beautiful) {
        use shell::home::Msg;
        let mut now = 1_000_000_000u64;
        let mut step = |ui: &mut ui::Ui<shell::home::Home>| {
            now += 16_666_667;
            ui.frame(now)
        };
        step(&mut ui);
        let t = best(50, || {
            ui.with(|_| {});
            step(&mut ui);
        });
        line("toolkit: home rebuilt, nothing changed", t, format!("{} layers", ui.scene.layers().count()));
        ui.send(Msg::SettingsOpen);
        let t = best(1, || {
            step(&mut ui);
        });
        line("toolkit: Settings opens (first frame)", t, format!("{} layers", ui.scene.layers().count()));
        let t = best(30, || {
            step(&mut ui);
        });
        line("toolkit: a frame of its springs", t, String::new());
        for _ in 0..120 {
            step(&mut ui);
        }
        let t = best(50, || {
            ui.with(|_| {});
            step(&mut ui);
        });
        line("toolkit: Settings rebuilt, nothing changed", t, String::new());
        let mut hist = render::History::default();
        let screen = render::Rect::new(0.0, 0.0, 720.0, 1560.0);
        let t = best(50, || {
            black_box(hist.clip(&ui.scene, screen, 1));
        });
        line("renderer: what changed (record + damage)", t, String::new());
    }

    // An app icon drawn at a tile's size (D86): once per icon at the shell's start.
    let icon = "lumen-icon 1\nback 34c759 1f9e48\nfill ffffffcc\ncircle 24 24 10\nring 24 24 16 3\n\
        rect 10 12 28 20 6\nline 12 12 36 36 4\npath M 10 10 L 20 10 Q 30 10 30 20 C 30 30 20 38 10 38 Z\n";
    if let Ok(icon) = lumicon::Icon::parse(icon.as_bytes()) {
        let slow = best(20, || {
            black_box(lumicon::draw_with(&icon, 104, 11.0, [40, 40, 40, 255], false));
        });
        let fast = best(20, || {
            black_box(lumicon::draw_with(&icon, 104, 11.0, [40, 40, 40, 255], true));
        });
        line("app icon, 104 px, 6 shapes, Rust", slow, String::new());
        line("app icon, 104 px, 6 shapes, NEON", fast, format!("{:.1}x", slow / fast));
    }

    // A screenshot's PNG (dev tools only; here as the measure of a plain byte loop).
    let t = best(3, || {
        black_box(pngw::encode(720, 1560, black_box(&buf)).len());
    });
    line("PNG of one frame", t, String::new());
}
