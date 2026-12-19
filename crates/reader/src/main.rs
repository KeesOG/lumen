//! A sample app (D64): reads a file the user picks. It never names a path. It asks, the system shows its own
//! picker, and only the file the user taps is handed over, open for reading. It remembers the last file's name
//! in its own data folder.

use lumenapp::{App, Event, Layout, ROOT, data};
use std::io::Read;

/// The most text shown (bytes).
const SHOW: u64 = 2048;

fn main() {
    if let Err(e) = run() {
        eprintln!("reader: {e}");
        std::process::exit(1);
    }
}

fn run() -> std::io::Result<()> {
    let mut app = App::connect("reader")?;
    let col = app.column(ROOT)?; // node 1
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
    let title = app.node(col)?; // 2
    app.label(title, "Reader", 30.0, lumenapp::WHITE, true)?;
    let last = data::read("last", 256).ok().flatten().map(|b| String::from_utf8_lossy(&b).into_owned());
    let hint = match &last {
        Some(n) => format!("Last read: {n}"),
        None => "Pick a file: only that one is handed to this app.".into(),
    };
    let note = app.text(col, &hint, 15.0)?; // 3
    app.look(note, 0.75, 1.0)?;
    let body = app.text(col, "", 15.0)?; // 4
    app.button(col, "Open a file", 1)?; // 5 (the shell's --pick script taps it)
    app.commit()?;
    let mut asks = 0u32;
    loop {
        match app.wait()? {
            Event::Tapped(1) => {
                asks += 1;
                app.ask_file(asks, "Reader shows the text of the file you choose.")?;
            }
            Event::Granted { file, name, .. } => {
                let mut bytes = vec![];
                file.take(SHOW).read_to_end(&mut bytes)?;
                let text = String::from_utf8_lossy(&bytes);
                app.set_text(note, &name, 17.0)?;
                app.set_text(body, &text, 15.0)?;
                app.commit()?;
                let _ = data::write("last", name.as_bytes());
            }
            Event::Denied(_) => {
                app.set_text(note, "Nothing was picked.", 15.0)?;
                app.commit()?;
            }
            Event::Tapped(_) | Event::Surface(_) | Event::Frame(_) => {}
            Event::Close => return Ok(()),
        }
    }
}
