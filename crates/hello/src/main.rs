//! The first Lumen app (D49 (1)): a counter. It runs in its own sandbox and reaches the system only through the
//! connection it is handed; the system draws and animates what it describes.

use lumenapp::{App, Event, Layout, ROOT};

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
    let title = app.node(col)?;
    app.label(title, "Hello from an app", 30.0, lumenapp::WHITE, true)?;
    let note = app.text(col, "A separate process in its own sandbox, drawn by the system.", 15.0)?;
    app.look(note, 0.75, 1.0)?;
    let count = app.text(col, "Tapped 0 times", 44.0)?;
    let add = app.button(col, "Add one", 1)?;
    let reset = app.button(col, "Reset", 2)?;
    let _ = (add, reset);
    app.commit()?;
    let mut n = 0u32;
    loop {
        match app.wait()? {
            Event::Tapped(1) => n = n.saturating_add(1),
            Event::Tapped(2) => n = 0,
            Event::Tapped(_) | Event::Granted { .. } | Event::Denied(_) | Event::Surface(_) | Event::Frame(_) => {
                continue;
            }
            Event::Close => return Ok(()),
        }
        let s = if n == 1 { "Tapped once".to_string() } else { format!("Tapped {n} times") };
        app.set_text(count, &s, 44.0)?;
        // The count grows a little with each tap: the system animates the change.
        app.look(count, 1.0, 1.0 + (n.min(10) as f32) * 0.03)?;
        app.commit()?;
    }
}
