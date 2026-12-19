//! Phone: an installed app (A3) on the app SDK (D49). A dial pad: the number grows as it is typed, the green key
//! calls. Calls need the telephony service (M4, next); until it runs the app says so instead of pretending.

use lumenapp::{Align, App, Event, Layout, Node, ROOT};

/// The pad: each key's digit and the letters under it.
const PAD: [[(&str, &str); 3]; 4] = [
    [("1", ""), ("2", "ABC"), ("3", "DEF")],
    [("4", "GHI"), ("5", "JKL"), ("6", "MNO")],
    [("7", "PQRS"), ("8", "TUV"), ("9", "WXYZ")],
    [("*", ""), ("0", "+"), ("#", "")],
];
/// A key's side (units): round keys, well above the 48-unit touch minimum.
const KEY: f32 = 76.0;
const GAP: f32 = 26.0;
const CALL: u32 = 100;
const DELETE: u32 = 101;
/// The longest number typed.
const MAX: usize = 24;
const GREEN: u32 = 0x34c7_59ff;
const KEY_FILL: u32 = 0xffff_ff24;
const DIM: u32 = 0xffff_ffa0;

fn main() {
    if let Err(e) = run() {
        eprintln!("phone: {e}");
        std::process::exit(1);
    }
}

/// A row of three key-wide cells, centred.
fn pad_row(app: &mut App, parent: Node) -> std::io::Result<Node> {
    let r = app.node(parent)?;
    app.layout(
        r,
        Layout {
            axis: 1,
            cross: 1,
            main: 1,
            width_kind: 2,
            width: 1.0,
            height_kind: 1,
            height: KEY,
            spacing: GAP,
            ..Default::default()
        },
    )?;
    Ok(r)
}

/// A round key-sized cell.
fn cell(app: &mut App, parent: Node) -> std::io::Result<Node> {
    let k = app.node(parent)?;
    app.layout(
        k,
        Layout { cross: 1, main: 1, width_kind: 1, width: KEY, height_kind: 1, height: KEY, ..Default::default() },
    )?;
    Ok(k)
}

fn run() -> std::io::Result<()> {
    let mut app = App::connect("phone")?;
    let col = app.column(ROOT)?;
    app.layout(
        col,
        Layout {
            cross: 3,
            width_kind: 2,
            width: 1.0,
            height_kind: 2,
            height: 1.0,
            padding: [20.0, 0.0, 20.0, 30.0],
            spacing: 18.0,
            ..Default::default()
        },
    )?;
    // The number and a note under it, at the bottom of the room the pad leaves.
    let top = app.node(col)?;
    app.layout(
        top,
        Layout {
            cross: 3,
            main: 2,
            width_kind: 2,
            width: 1.0,
            height_kind: 2,
            height: 1.0,
            spacing: 8.0,
            padding: [0.0, 0.0, 0.0, 14.0],
            ..Default::default()
        },
    )?;
    let number = app.node(top)?;
    app.layout(number, Layout { width_kind: 2, width: 1.0, ..Default::default() })?;
    let note = app.node(top)?;
    app.layout(note, Layout { width_kind: 2, width: 1.0, ..Default::default() })?;
    for (r, line) in PAD.iter().enumerate() {
        let row = pad_row(&mut app, col)?;
        for (c, &(digit, letters)) in line.iter().enumerate() {
            let k = cell(&mut app, row)?;
            app.layout(
                k,
                Layout {
                    cross: 1,
                    main: 1,
                    width_kind: 1,
                    width: KEY,
                    height_kind: 1,
                    height: KEY,
                    spacing: 0.0,
                    ..Default::default()
                },
            )?;
            app.fill(k, KEY_FILL, KEY / 2.0, 0.0)?;
            app.on_tap(k, (r * 3 + c) as u32 + 1)?;
            let d = app.node(k)?;
            app.label(d, digit, if digit == "*" { 38.0 } else { 32.0 }, lumenapp::WHITE, false)?;
            if !letters.is_empty() {
                let l = app.node(k)?;
                app.label(l, letters, 10.0, DIM, true)?;
            }
        }
    }
    // The call key in the middle; delete to its right once there is something to delete.
    let row = pad_row(&mut app, col)?;
    let _left = cell(&mut app, row)?;
    let call = cell(&mut app, row)?;
    app.fill(call, GREEN, KEY / 2.0, 3.0)?;
    app.on_tap(call, CALL)?;
    let cl = app.node(call)?;
    app.label(cl, "Call", 19.0, lumenapp::WHITE, true)?;
    let del = cell(&mut app, row)?;
    app.on_tap(del, DELETE)?;
    let dl = app.node(del)?;

    let mut typed = String::new();
    let mut said = "";
    loop {
        let size = if typed.len() > 13 { 30.0 } else { 40.0 };
        app.label_aligned(number, &typed, size, lumenapp::WHITE, false, Align::Center)?;
        app.label_aligned(note, said, 14.0, DIM, false, Align::Center)?;
        app.label(dl, if typed.is_empty() { "" } else { "Delete" }, 15.0, lumenapp::WHITE, true)?;
        app.commit()?;
        match app.wait()? {
            Event::Tapped(CALL) if typed.is_empty() => said = "Type a number first",
            Event::Tapped(CALL) => said = "No mobile network service yet: calls come next",
            Event::Tapped(DELETE) => {
                typed.pop();
                said = "";
            }
            Event::Tapped(t) => {
                let key = (t as usize).checked_sub(1).and_then(|i| PAD.get(i / 3)?.get(i % 3));
                if let Some(&(digit, _)) = key
                    && typed.len() < MAX
                {
                    typed.push_str(digit);
                    said = "";
                }
            }
            Event::Close => return Ok(()),
            _ => {}
        }
    }
}
