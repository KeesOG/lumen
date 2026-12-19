//! Calculator: an installed app (A3) on the app SDK (D49). The display at the top, twenty keys below; the waiting
//! operation's key stays lit until the next number starts.

mod calc;

use calc::{Calc, Key, Op};
use lumenapp::{Align, App, Event, Layout, Node, ROOT};

/// How a key looks: a digit, an editing key, an operation.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    Digit,
    Edit,
    Op,
}

/// The keys, row by row: the label, what it does, its width in columns, its look.
const ROWS: [&[(&str, Key, f32, Look)]; 5] = [
    &[
        ("AC", Key::Clear, 1.0, Look::Edit),
        ("±", Key::Sign, 1.0, Look::Edit),
        ("%", Key::Percent, 1.0, Look::Edit),
        ("÷", Key::Op(Op::Div), 1.0, Look::Op),
    ],
    &[
        ("7", Key::Digit(7), 1.0, Look::Digit),
        ("8", Key::Digit(8), 1.0, Look::Digit),
        ("9", Key::Digit(9), 1.0, Look::Digit),
        ("×", Key::Op(Op::Mul), 1.0, Look::Op),
    ],
    &[
        ("4", Key::Digit(4), 1.0, Look::Digit),
        ("5", Key::Digit(5), 1.0, Look::Digit),
        ("6", Key::Digit(6), 1.0, Look::Digit),
        ("−", Key::Op(Op::Sub), 1.0, Look::Op),
    ],
    &[
        ("1", Key::Digit(1), 1.0, Look::Digit),
        ("2", Key::Digit(2), 1.0, Look::Digit),
        ("3", Key::Digit(3), 1.0, Look::Digit),
        ("+", Key::Op(Op::Add), 1.0, Look::Op),
    ],
    &[("0", Key::Digit(0), 2.0, Look::Digit), (".", Key::Point, 1.0, Look::Digit), ("=", Key::Equals, 1.0, Look::Op)],
];

const ORANGE: u32 = 0xff9f_0aff;
const ORANGE_LIT: u32 = 0xffd6_9eff;
const DIGIT: u32 = 0xffff_ff24;
const EDIT: u32 = 0xffff_ff4a;
const GAP: f32 = 12.0;
/// A key's height (units): well above the 48-unit touch minimum.
const KEY: f32 = 70.0;

fn main() {
    if let Err(e) = run() {
        eprintln!("calculator: {e}");
        std::process::exit(1);
    }
}

/// Each key's node, tag and look, to relight the operation keys.
struct Keys(Vec<(Node, Node, Key, Look)>);

fn key_colour(k: Key, look: Look, lit: Option<Op>) -> (u32, u32) {
    match look {
        Look::Op if matches!(k, Key::Op(o) if Some(o) == lit) => (ORANGE_LIT, 0xff9f_0aff),
        Look::Op => (ORANGE, lumenapp::WHITE),
        Look::Edit => (EDIT, lumenapp::WHITE),
        Look::Digit => (DIGIT, lumenapp::WHITE),
    }
}

/// The display's text size: smaller as the number grows, so it always fits.
fn display_size(s: &str) -> f32 {
    match s.chars().count() {
        0..=6 => 76.0,
        7..=8 => 62.0,
        9..=10 => 52.0,
        _ => 42.0,
    }
}

fn run() -> std::io::Result<()> {
    let mut app = App::connect("calculator")?;
    let col = app.column(ROOT)?;
    app.layout(
        col,
        Layout {
            cross: 3,
            width_kind: 2,
            width: 1.0,
            height_kind: 2,
            height: 1.0,
            padding: [18.0, 8.0, 18.0, 24.0],
            spacing: GAP,
            ..Default::default()
        },
    )?;
    // The display: the number, right-aligned, at the bottom of the room the keys leave.
    let screen = app.node(col)?;
    app.layout(
        screen,
        Layout {
            cross: 3,
            main: 2,
            width_kind: 2,
            width: 1.0,
            height_kind: 2,
            height: 1.0,
            padding: [8.0, 0.0, 8.0, 10.0],
            ..Default::default()
        },
    )?;
    let shown = app.node(screen)?;
    app.layout(shown, Layout { width_kind: 2, width: 1.0, ..Default::default() })?;
    // Key widths from the room: four columns and three gaps across.
    let (w, _) = app.size();
    let column = ((w - 36.0 - 3.0 * GAP) / 4.0).max(48.0);
    let mut keys = Keys(vec![]);
    for row in ROWS {
        let line = app.row(col, GAP)?;
        app.layout(
            line,
            Layout {
                axis: 1,
                cross: 3,
                main: 1,
                width_kind: 2,
                width: 1.0,
                height_kind: 1,
                height: KEY,
                spacing: GAP,
                ..Default::default()
            },
        )?;
        for &(_, k, span, look) in row {
            let b = app.node(line)?;
            // A wide key covers its columns and the gaps between them.
            let width = column * span + GAP * (span - 1.0);
            app.layout(
                b,
                Layout { cross: 1, main: 1, width_kind: 1, width, height_kind: 2, height: 1.0, ..Default::default() },
            )?;
            app.on_tap(b, keys.0.len() as u32 + 1)?;
            let l = app.node(b)?;
            keys.0.push((b, l, k, look));
        }
    }
    let mut calc = Calc::new();
    draw(&mut app, &calc, shown, &keys)?;
    loop {
        match app.wait()? {
            Event::Tapped(tag) => {
                let at = (tag as usize).checked_sub(1).and_then(|i| keys.0.get(i));
                if let Some(&(_, _, k, _)) = at {
                    calc.press(k);
                }
            }
            Event::Close => return Ok(()),
            _ => continue,
        }
        draw(&mut app, &calc, shown, &keys)?;
    }
}

/// Shows the display and each key's look for `calc`.
fn draw(app: &mut App, calc: &Calc, shown: Node, keys: &Keys) -> std::io::Result<()> {
    let d = calc.display();
    app.label_aligned(shown, d, display_size(d), lumenapp::WHITE, false, Align::End)?;
    for (i, &(b, l, k, look)) in keys.0.iter().enumerate() {
        let (bg, fg) = key_colour(k, look, calc.waiting());
        app.fill(b, bg, KEY / 2.0, 0.0)?;
        let name = ROWS.iter().flat_map(|r| r.iter()).nth(i).map_or("", |r| r.0);
        let name = if k == Key::Clear && !calc.all_clear() { "C" } else { name };
        let size = if look == Look::Op { 34.0 } else { 30.0 };
        app.label(l, name, size, fg, look != Look::Digit)?;
    }
    app.commit()
}
