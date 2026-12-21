use super::*;

fn choices(dark: bool, high: bool, hue: Option<f32>) -> Choices {
    Choices { dark, high_contrast: high, accent: hue, ..Choices::default() }
}

/// Every hue a user can choose, both modes, both contrasts: every text pair is readable. This is what lets an
/// app name a role and not think about the theme.
#[test]
fn every_accent_is_readable() {
    let t = Theme::default();
    for hue in 0..360 {
        for (dark, high) in [(false, false), (false, true), (true, false), (true, true)] {
            let s = t.resolve(&choices(dark, high, Some(hue as f32)), None);
            assert_eq!(s.unreadable(), vec![], "hue {hue} dark {dark} high {high}");
        }
    }
}

/// The dark style is the look the shell had in its own constants (a blue-violet near-black), within a little.
#[test]
fn dark_is_the_shell_look() {
    let s = Style::default();
    let near = |r: Role, want: [f32; 3]| {
        let c = s.color(r);
        assert!(c.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.035), "{}: {c:?} vs {want:?}", r.name());
    };
    near(Role::Background, [0.07, 0.07, 0.11]);
    near(Role::SurfaceRaised, [0.13, 0.13, 0.19]);
    assert_eq!(s.color(Role::Glass), [1.0, 1.0, 1.0, 0.1]);
    assert_eq!(s.color(Role::OnGlassDim), [1.0, 1.0, 1.0, 0.65]);
    assert_eq!(s.spring(Motion::Spatial), Spring { response: 0.38, damping: 0.86 });
}

#[test]
fn light_and_dark_differ_and_modes_order_surfaces() {
    let t = Theme::default();
    let (l, d) = (t.resolve(&choices(false, false, None), None), t.resolve(&choices(true, false, None), None));
    let lum = |s: &Style, r| color::luminance(s.color(r));
    assert!(lum(&l, Role::Surface) > 0.8 && lum(&d, Role::Surface) < 0.05);
    // Raised is lighter than the page in both modes; sunken darker.
    for s in [&l, &d] {
        assert!(lum(s, Role::SurfaceRaised) > lum(s, Role::Background));
        assert!(lum(s, Role::SurfaceSunken) < lum(s, Role::Background));
    }
}

#[test]
fn access_choices() {
    let t = Theme::default();
    let s = t.resolve(&Choices { text_scale: 1.5, roundness: 0.5, reduced_motion: true, ..Choices::default() }, None);
    assert_eq!(s.text(TextRole::Body).size, 22.5);
    assert_eq!(s.radius(Radius::M), 7.0);
    assert_eq!(s.radius(Radius::Full), FULL);
    assert_eq!(s.spring(Motion::SpatialSlow), REDUCED);
    assert_eq!(s.spring(Motion::Effects), Spring { response: 0.25, damping: 1.0 });
    // Out of range and not-a-number choices are brought back, never passed on.
    let s = t.resolve(
        &Choices { text_scale: 9.0, roundness: f32::NAN, accent: Some(f32::INFINITY), ..Choices::default() },
        None,
    );
    assert_eq!(s.text(TextRole::Body).size, 30.0);
    assert_eq!(s.radius(Radius::M), 14.0);
    assert_eq!(s, t.resolve(&Choices { text_scale: 2.0, ..Choices::default() }, None));
    // High contrast gives more of it.
    let (n, h) = (Style::default(), t.resolve(&choices(true, true, None), None));
    let k = |s: &Style| contrast(s.color(Role::OnSurfaceDim), s.color(Role::SurfaceRaised));
    assert!(k(&h) >= 7.0 && k(&n) >= 4.5 && k(&h) > k(&n));
}

const GOOD: &str = "lumen-style 1
# A green theme.
accent.hue 150
accent.chroma 0.14
neutral.hue 150.5
neutral.chroma 0.02

color.dark.surface #20242b
color.dark.scrim #00000080
color.light.outline =on_surface_faint
text.body 16 500 1.5
space.m 10
radius.l 22
elevation.high 20
spring.spatial 0.3 0.9
";

#[test]
fn a_file_changes_the_theme() {
    let t = Theme::read(GOOD.as_bytes()).unwrap();
    assert_eq!((t.accent, t.neutral), (Tint { hue: 150.0, chroma: 0.14 }, Tint { hue: 150.5, chroma: 0.02 }));
    let (d, l) = (t.resolve(&choices(true, false, None), None), t.resolve(&choices(false, false, None), None));
    let hex = |c: Color| c.map(|v| (v * 255.0).round() as u8);
    assert_eq!(hex(d.color(Role::Surface)), [0x20, 0x24, 0x2b, 0xff]);
    assert_eq!(hex(d.color(Role::Scrim)), [0, 0, 0, 0x80]);
    assert_ne!(hex(l.color(Role::Surface)), [0x20, 0x24, 0x2b, 0xff]);
    assert_eq!(l.color(Role::Outline), l.color(Role::OnSurfaceFaint));
    assert_ne!(d.color(Role::Outline), d.color(Role::OnSurfaceFaint));
    assert_eq!(d.text(TextRole::Body), TextStyle { size: 16.0, weight: 500, line: 1.5 });
    assert_eq!((d.space(Space::M), d.radius(Radius::L), d.elevation(Elevation::High)), (10.0, 22.0, 20.0));
    assert_eq!(d.spring(Motion::Spatial), Spring { response: 0.3, damping: 0.9 });
    // The accent is green in both modes: more green than red or blue.
    for s in [&d, &l] {
        let [r, g, b, _] = s.color(Role::Accent);
        assert!(g > r && g > b);
        assert_eq!(s.unreadable(), vec![]);
    }
}

#[test]
fn broken_files_are_refused() {
    let line = |body: &str| format!("lumen-style 1\n{body}\n");
    let cases: &[(String, u32, What)] = &[
        (String::new(), 1, What::Head),
        ("lumen-style 2\n".into(), 1, What::Head),
        ("lumen-style 1 \n".into(), 1, What::Head),
        (line("accent.hue 150\r"), 0, What::Byte),
        (line("accent.hue\t150"), 0, What::Byte),
        (line("# caf\u{e9}"), 0, What::Byte),
        (line("accent.tone 1"), 2, What::Key),
        (line("accent 1"), 2, What::Key),
        (line("accent.hue.more 1"), 2, What::Key),
        (line("colour.dark.surface #000000"), 2, What::Key),
        (line("color.dusk.surface #000000"), 2, What::Key),
        (line("color.dark #000000"), 2, What::Key),
        (line("color.dark.paper #000000"), 2, What::Key),
        (line("radius.full 12"), 2, What::Key),
        (line("accent.hue"), 2, What::Count),
        (line("accent.hue 1 2"), 2, What::Count),
        (line("text.body 15 400"), 2, What::Count),
        (line("spring.spatial 0.3"), 2, What::Count),
        (line("accent.hue -1"), 2, What::Number),
        (line("accent.hue 1e2"), 2, What::Number),
        (line("accent.hue nan"), 2, What::Number),
        (line("accent.hue inf"), 2, What::Number),
        (line("accent.hue 1."), 2, What::Number),
        (line("accent.hue .5"), 2, What::Number),
        (line("accent.hue 1.2345"), 2, What::Number),
        (line("accent.hue 12345"), 2, What::Number),
        (line("accent.hue +1"), 2, What::Number),
        (line("text.body 15 400.5 1.4"), 2, What::Number),
        (line("accent.hue 361"), 2, What::Range),
        (line("accent.chroma 0.5"), 2, What::Range),
        (line("text.body 7 400 1.4"), 2, What::Range),
        (line("text.body 15 950 1.4"), 2, What::Range),
        (line("text.body 15 400 3"), 2, What::Range),
        (line("space.m 500"), 2, What::Range),
        (line("spring.spatial 0.3 0.1"), 2, What::Range),
        (line("color.dark.surface 202020"), 2, What::Color),
        (line("color.dark.surface #2020"), 2, What::Color),
        (line("color.dark.surface #20202g"), 2, What::Color),
        (line("color.dark.surface #+02020"), 2, What::Color),
        (line("color.dark.surface =paper"), 2, What::Color),
        (line("space.m 1\n\nspace.m 2"), 4, What::Twice),
        (line("color.dark.surface =accent\ncolor.dark.accent =surface"), 0, What::Ring),
        (line("color.light.surface =surface"), 0, What::Ring),
        (line(&"a".repeat(161)), 2, What::LineTooLong),
        ("lumen-style 1\n".to_string() + &"# x\n".repeat(5000), 0, What::TooLong),
    ];
    for (file, at, what) in cases {
        let e = Sheet::read(file.as_bytes()).expect_err(file);
        assert_eq!((e.line, e.what), (*at, *what), "{file:?}: {e}");
    }
    assert_eq!(Sheet::read(&[0xff, 0xfe]).unwrap_err().what, What::Byte);
    // The same alias in the two modes is no ring, and a chain that ends is fine.
    let ok = line("color.dark.surface =background\ncolor.light.background =surface\ncolor.dark.outline =surface");
    assert!(Sheet::read(ok.as_bytes()).is_ok());
}

/// Cut anywhere, or with any byte changed: read or refused, never a panic; what is read resolves to a readable
/// style whatever the user chose.
#[test]
fn damaged_files_never_panic() {
    let good = GOOD.as_bytes();
    let mut tried = 0;
    let mut look = |bytes: &[u8]| {
        tried += 1;
        if let Ok(sheet) = Sheet::read(bytes) {
            for (dark, high) in [(false, false), (true, true)] {
                let s = Theme::default().resolve(&choices(dark, high, Some(tried as f32)), Some(&sheet));
                assert_eq!(s.unreadable(), vec![], "{:?}", String::from_utf8_lossy(bytes));
            }
        }
    };
    for cut in 0..=good.len() {
        look(good.get(..cut).unwrap());
    }
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..4000 {
        let mut b = good.to_vec();
        for _ in 0..1 + next() % 3 {
            let at = (next() % b.len() as u64) as usize;
            b[at] = match next() % 4 {
                0 => (next() % 256) as u8,
                1 => b"#=.0123456789abcdef \n"[(next() % 21) as usize],
                2 => b' ',
                _ => b'\n',
            };
        }
        look(&b);
    }
}

#[test]
fn unreadable_colours_are_refused_or_dropped() {
    // Grey text set by hand on the dark surfaces: 4.5:1 is not reached.
    let low = "lumen-style 1\ncolor.dark.on_surface #555566\n";
    let e = Theme::read(low.as_bytes()).unwrap_err();
    let What::Unreadable(u) = e.what else { panic!("{e}") };
    assert!(u.dark && u.text == Role::OnSurface && u.contrast < 4.5 && u.needs == 4.5, "{e}");
    assert!(e.to_string().contains("on_surface on "), "{e}");
    // A translucent text colour cannot be checked: refused too.
    assert!(Theme::read(b"lumen-style 1\ncolor.dark.on_surface #ffffff80\n").is_err());
    // An alias is checked as the colour it gives.
    assert!(Theme::read(b"lumen-style 1\ncolor.light.on_accent =accent\n").is_err());

    // As an app's sheet it is dropped, not shown: the app gets the system's colour for that role.
    let sheet = Sheet::read(low.as_bytes()).unwrap();
    let s = Theme::default().resolve(&Choices::default(), Some(&sheet));
    assert_eq!(s.color(Role::OnSurface), Style::default().color(Role::OnSurface));

    // A brand colour that reads at 4.5:1 and not at 7:1 is kept, and gives way when the user asks for high
    // contrast: the access choice wins (D110 (5)).
    let brand = Sheet::read(b"lumen-style 1\ncolor.dark.accent #8f9bff\ncolor.dark.on_accent #000000\n").unwrap();
    let t = Theme::default();
    let usual = t.resolve(&Choices::default(), Some(&brand));
    assert_eq!(usual.color(Role::Accent).map(|v| (v * 255.0).round() as u8), [0x8f, 0x9b, 0xff, 0xff]);
    let high = t.resolve(&choices(true, true, None), Some(&brand));
    assert_eq!(high.color(Role::Accent), t.resolve(&choices(true, true, None), None).color(Role::Accent));
    assert_eq!(high.unreadable(), vec![]);
}

#[test]
fn an_app_accent_wins_over_the_users() {
    let app = Sheet::read(b"lumen-style 1\naccent.hue 30\n").unwrap();
    let t = Theme::default();
    let user = choices(true, false, Some(200.0));
    let (with, without) = (t.resolve(&user, Some(&app)), t.resolve(&user, None));
    assert_eq!(with.color(Role::Accent), t.resolve(&choices(true, false, Some(30.0)), None).color(Role::Accent));
    assert_ne!(with.color(Role::Accent), without.color(Role::Accent));
    // Nothing else of the system's moved.
    assert_eq!(with.color(Role::Surface), without.color(Role::Surface));
}

#[test]
fn token_names_and_numbers() {
    for (i, r) in Role::ALL.iter().enumerate() {
        assert_eq!((Role::from_name(r.name()), Role::from_u8(i as u8)), (Some(*r), Some(*r)));
    }
    assert_eq!((Role::from_u8(Role::COUNT as u8), Role::from_name("")), (None, None));
    assert_eq!(Motion::from_name("effects_slow"), Some(Motion::EffectsSlow));
    assert!(Motion::Spatial.is_spatial() && !Motion::Effects.is_spatial());
}

#[test]
fn a_motion_is_felt_as_its_spring_moves_and_effects_are_not() {
    let s = Style::default();
    let p = |m| s.pulse(m).map(|p| (p.ms, (p.strength * 100.0).round() as u32));
    assert_eq!(p(Motion::SpatialFast), Some((13, 47)));
    assert_eq!(p(Motion::Spatial), Some((19, 69)));
    assert_eq!(p(Motion::SpatialSlow), Some((28, 100)));
    assert_eq!((p(Motion::EffectsFast), p(Motion::Effects), p(Motion::EffectsSlow)), (None, None, None));
    // Reduced motion: every spatial spring is the short one, and so is what is felt.
    let calm = Theme::default().resolve(&Choices { reduced_motion: true, ..Choices::default() }, None);
    assert_eq!(calm.pulse(Motion::SpatialSlow).map(|p| p.ms), Some(8));
}

#[test]
fn a_colours_hue_is_the_one_it_was_made_with() {
    for h in (0..360).step_by(15) {
        let got = color::hue(color::oklch(0.7, 0.1, h as f32)).unwrap();
        let off = (got - h as f32 + 180.0).rem_euclid(360.0) - 180.0;
        assert!(off.abs() < 1.0, "{h}: {got}");
    }
    // A grey has no hue; nothing made of numbers that are not colours has one either.
    for grey in [[0.0; 4], [0.5, 0.5, 0.5, 1.0], [1.0; 4], [f32::NAN; 4]] {
        assert_eq!(color::hue(grey), None);
    }
}
