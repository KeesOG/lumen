//! Draws the system style (D110) as one picture: a column per accent, dark above light, every kind of token in
//! each panel. `cargo run -p stylesheet -- OUT.png [--high] [--text SCALE] [--round MULTIPLE] [--theme FILE]`.
//! A dev tool (the proof of K1 step 1, and the way to look at a theme file before shipping it).

use gles::Context;
use render::{Mode, Renderer, gl::Gles};
use screen::{Screen, Want};
use style::{Choices, Elevation, Radius, Role, Space, Style, TextRole, Theme};
use ui::{App, Cross, FontRef, Fonts, Main, Size, Ui, View, column, row, spacer, stack, styled};

const INTER: &[u8] = include_bytes!("../../../data/fonts/inter/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../../../data/fonts/inter/Inter-SemiBold.ttf");

/// A panel's size in units, and pixels per unit.
const PANEL: (f32, f32) = (360.0, 900.0);
const UNIT: f32 = 1.5;
/// The accents shown beside the theme's own: hue (degrees) and name.
const ACCENTS: [(Option<f32>, &str); 3] =
    [(None, "theme accent"), (Some(152.0), "green 152°"), (Some(45.0), "amber 45°")];

struct Sheet {
    fonts: Fonts,
    /// The panels: title and style, a row of them per mode.
    panels: Vec<Vec<(String, Style)>>,
}

impl App for Sheet {
    type Msg = ();
    fn update(&mut self, _: ()) {}
    fn view(&self) -> View<()> {
        column(self.panels.iter().map(|r| row(r.iter().map(|(t, s)| self.panel(t, s)).collect())).collect())
    }
}

impl Sheet {
    fn panel(&self, title: &str, s: &Style) -> View<()> {
        let f = &self.fonts;
        let t = |text: &str, role: TextRole, color: Role| styled(text, f, s.text(role), s.color(color));
        let sp = |x: Space| s.space(x);
        let pill = |text: &str, fill: Role, on: Role| {
            row(vec![t(text, TextRole::Label, on)])
                .cross(Cross::Center)
                .main(Main::Center)
                .height(Size::Fixed(style::TOUCH_MIN))
                .width(Size::Auto)
                .padding_each(sp(Space::Xl), 0.0, sp(Space::Xl), 0.0)
                .fill(s.color(fill), s.radius(Radius::Full), 0.0)
        };
        let chip = |text: &str, fill: Role, on: Role| {
            row(vec![t(text, TextRole::Caption, on)])
                .cross(Cross::Center)
                .width(Size::Auto)
                .padding_each(sp(Space::M), sp(Space::S), sp(Space::M), sp(Space::S))
                .fill(s.color(fill), s.radius(Radius::S), 0.0)
        };
        let line = || spacer().height(Size::Fixed(1.0)).fill(s.color(Role::Outline), 0.0, 0.0);
        let contrast = |a: Role, b: Role| format!("{:.1}", style::contrast(s.color(a), s.color(b)));

        let card = column(vec![
            t("Surface", TextRole::Subheading, Role::OnSurface),
            t("Text on a surface: what rows and paragraphs are set in.", TextRole::Body, Role::OnSurface),
            t(
                &format!("Second rank, {}:1 here", contrast(Role::OnSurfaceDim, Role::Surface)),
                TextRole::Caption,
                Role::OnSurfaceDim,
            ),
            row(vec![t("A hint in a sunken field", TextRole::Body, Role::OnSurfaceFaint)])
                .cross(Cross::Center)
                .height(Size::Fixed(style::TOUCH_MIN))
                .padding_each(sp(Space::M), 0.0, sp(Space::M), 0.0)
                .fill(s.color(Role::SurfaceSunken), s.radius(Radius::S), 0.0),
        ])
        .spacing(sp(Space::S))
        .padding(sp(Space::L))
        .fill(s.color(Role::Surface), s.radius(Radius::L), s.elevation(Elevation::Low));

        let buttons = row(vec![
            pill("Continue", Role::Accent, Role::OnAccent),
            pill("Later", Role::AccentSoft, Role::OnAccentSoft),
            row(vec![t("Skip", TextRole::Label, Role::Accent)])
                .cross(Cross::Center)
                .height(Size::Fixed(style::TOUCH_MIN))
                .width(Size::Auto),
        ])
        .spacing(sp(Space::M))
        .cross(Cross::Center);

        let chips = row(vec![
            chip("Saved", Role::Positive, Role::OnPositive),
            chip("Low battery", Role::Warning, Role::OnWarning),
            chip("Delete", Role::Danger, Role::OnDanger),
        ])
        .spacing(sp(Space::S));

        let raised = column(vec![
            t("Raised", TextRole::Heading, Role::OnSurface),
            line(),
            row(vec![
                t("Joined", TextRole::Body, Role::Positive),
                t("Weak signal", TextRole::Body, Role::Warning),
                t("Wrong PIN", TextRole::Body, Role::Danger),
            ])
            .spacing(sp(Space::L)),
        ])
        .spacing(sp(Space::M))
        .padding(sp(Space::L))
        .fill(s.color(Role::SurfaceRaised), s.radius(Radius::Xl), s.elevation(Elevation::High));

        let scale = column(
            TextRole::ALL
                .iter()
                .map(|&r| {
                    let st = s.text(r);
                    t(&format!("{} {:.0} / {}", r.name(), st.size, st.weight), r, Role::OnSurface)
                })
                .collect(),
        )
        .spacing(sp(Space::Xxs));

        let radii = row(Radius::ALL
            .iter()
            .map(|&r| {
                stack(vec![t(r.name(), TextRole::Small, Role::OnAccentSoft)])
                    .cross(Cross::Center)
                    .main(Main::Center)
                    .size(44.0, 44.0)
                    .fill(s.color(Role::AccentSoft), s.radius(r), 0.0)
            })
            .collect())
        .spacing(sp(Space::S));

        // Over the wallpaper (the home sky's deep blue stands in for it).
        let glass = row(vec![
            chip("Glass", Role::Glass, Role::OnGlass),
            chip("Strong", Role::GlassStrong, Role::OnGlass),
            t("On glass, dim", TextRole::Caption, Role::OnGlassDim),
        ])
        .spacing(sp(Space::S))
        .cross(Cross::Center)
        .padding(sp(Space::M))
        .fill([0.085, 0.06, 0.19, 1.0], s.radius(Radius::M), 0.0);

        column(vec![
            column(vec![
                t(title, TextRole::Title, Role::OnSurface),
                t(
                    &format!(
                        "text {}:1 · accent {}:1 · on accent {}:1",
                        contrast(Role::OnSurface, Role::Background),
                        contrast(Role::Accent, Role::Background),
                        contrast(Role::OnAccent, Role::Accent)
                    ),
                    TextRole::Caption,
                    Role::OnSurfaceDim,
                ),
            ])
            .spacing(sp(Space::Xs)),
            card,
            buttons,
            chips,
            raised,
            scale,
            radii,
            glass,
        ])
        .spacing(sp(Space::L))
        .padding(sp(Space::L))
        .size(PANEL.0, PANEL.1)
        .fill(s.color(Role::Background), 0.0, 0.0)
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let (mut out, mut theme, mut base) = (None, Theme::default(), Choices::default());
    while let Some(a) = args.next() {
        let mut number = |what: &str| args.next().and_then(|v| v.parse::<f32>().ok()).ok_or(format!("{what} NUMBER"));
        match a.as_str() {
            "--high" => base.high_contrast = true,
            "--text" => base.text_scale = number("--text")?,
            "--round" => base.roundness = number("--round")?,
            "--theme" => {
                let path = args.next().ok_or("--theme FILE")?;
                let bytes = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
                theme = Theme::read(&bytes).map_err(|e| format!("{path}: {e}"))?;
            }
            _ if out.is_none() && !a.starts_with('-') => out = Some(a),
            _ => return Err(format!("unknown option {a}")),
        }
    }
    let out = out.ok_or("usage: stylesheet OUT.png [--high] [--text SCALE] [--round MULTIPLE] [--theme FILE]")?;

    let mut panels = vec![];
    for dark in [true, false] {
        let mut line = vec![];
        for (hue, name) in ACCENTS {
            let s = theme.resolve(&Choices { dark, accent: hue, ..base }, None);
            let bad = s.unreadable();
            if !bad.is_empty() {
                return Err(format!("{name}, dark {dark}: unreadable pairs {bad:?}"));
            }
            line.push((format!("{} · {name}", if dark { "Dark" } else { "Light" }), s));
        }
        panels.push(line);
    }
    let fonts = Fonts {
        regular: FontRef::new(text::Font::new(INTER.to_vec())?),
        semibold: FontRef::new(text::Font::new(INTER_SEMIBOLD.to_vec())?),
    };
    let (w, h) = ((PANEL.0 * UNIT * ACCENTS.len() as f32) as u32, (PANEL.1 * UNIT * 2.0) as u32);

    let ctx = Context::headless()?;
    let mut screen = Screen::open(&ctx, Want::Memory(w, h))?;
    let mut r = Gles::new(&ctx)?;
    let mut ui = Ui::new(Sheet { fonts, panels }, [w as f32, h as f32], UNIT, Mode::Beautiful);
    // Frames until everything has arrived and rests (what arrives fades in).
    let mut now = 1_000_000_000u64;
    for n in 0.. {
        let moving = ui.frame(now);
        let fbo = screen.target(&ctx);
        r.frame(&ui.scene, fbo, [w, h], screen.bgr(), None)?;
        ui.waiting(r.waiting());
        screen.present(&ctx)?;
        if !moving && n > 2 {
            break;
        }
        if n > 600 {
            return Err("the sheet never came to rest".into());
        }
        now += 16_666_667;
    }
    let mut rgba = screen.shot()?;
    if screen.bgr() {
        rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    }
    std::fs::write(&out, pngw::encode(w, h, &rgba)).map_err(|e| format!("{out}: {e}"))?;
    println!("stylesheet {out}: {w}x{h}, {} panels", ACCENTS.len() * 2);
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("stylesheet: {e}");
        std::process::exit(1);
    }
}
