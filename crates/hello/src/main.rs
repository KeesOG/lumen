//! The first Lumen app (D49 (1)): a counter. It runs in its own sandbox and reaches the system only through the
//! connection it is handed; the system draws and animates what it describes.

use lumenapp::{Align, App, Event, Layout, ROOT, Role, TextRole};

/// What a tap on "Add" adds, by the step chosen.
const STEPS: [u32; 3] = [1, 2, 5];

fn main() {
    if let Err(e) = run() {
        eprintln!("hello: {e}");
        std::process::exit(1);
    }
}

fn run() -> std::io::Result<()> {
    let mut app = App::connect("hello")?;
    let col = app.column(ROOT)?;
    app.layout(
        col,
        Layout {
            cross: 3,
            padding: [24.0, 28.0, 24.0, 24.0],
            spacing: 14.0,
            height_kind: 2,
            height: 1.0,
            ..Default::default()
        },
    )?;
    // Everything names the system style (D110): the user's theme and text size apply with no code here.
    app.styled(col, "Hello from an app", TextRole::Title)?;
    let note = app.node(col)?;
    let about = "A separate process in its own sandbox, drawn by the system in the user's style.";
    app.label_style(note, about, TextRole::Body, Role::OnSurfaceDim, Align::Start)?;
    // The count is this app's picture: a size of its own, in the system's text colour.
    let count = app.text(col, "Tapped 0 times", 44.0)?;
    app.accent_button(col, "Add", 1)?;
    // How much a tap adds: three choices side by side, the one in use drawn selected by the system.
    let steps_row = app.row(col, 10.0)?;
    let mut steps = vec![];
    for (i, k) in STEPS.iter().enumerate() {
        let b = app.button(steps_row, &format!("+{k}"), 10 + i as u32)?;
        app.layout(
            b,
            Layout { cross: 1, main: 1, height_kind: 1, height: 56.0, width_kind: 2, width: 1.0, ..Default::default() },
        )?;
        steps.push(b);
    }
    // Reset does nothing at 0: the system shows it out of reach and lets no tap through.
    let reset = app.button(col, "Reset", 2)?;
    let (mut n, mut step) = (0u32, 0usize);
    let show_state = |app: &mut App, n: u32, step: usize| -> std::io::Result<()> {
        for (i, b) in steps.iter().enumerate() {
            app.state(*b, false, i == step)?;
        }
        app.state(reset, n == 0, false)
    };
    show_state(&mut app, n, step)?;
    app.commit()?;
    loop {
        match app.wait()? {
            Event::Tapped(1) => n = n.saturating_add(STEPS.get(step).copied().unwrap_or(1)),
            Event::Tapped(2) => n = 0,
            Event::Tapped(t @ 10..=12) => step = (t - 10) as usize,
            Event::Tapped(_) | Event::Granted { .. } | Event::Denied(_) | Event::Surface(_) | Event::Frame(_) => {
                continue;
            }
            Event::Close => return Ok(()),
        }
        let s = if n == 1 { "Tapped once".to_string() } else { format!("Tapped {n} times") };
        app.set_text(count, &s, 44.0)?;
        // The count grows a little with each tap: the system animates the change.
        app.look(count, 1.0, 1.0 + (n.min(10) as f32) * 0.01)?;
        show_state(&mut app, n, step)?;
        app.commit()?;
    }
}
