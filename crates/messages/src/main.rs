//! Messages: an installed app (A3) on the app SDK (D49). The conversations (none until the telephony service runs,
//! M4) and a new message: who to, from a number pad. Typing the text needs a keyboard for apps (the app protocol has
//! no text field yet); until then the compose screen says so.

use lumenapp::{Align, App, Event, Layout, Node, ROOT};

const NEW: u32 = 100;
const CANCEL: u32 = 101;
const DELETE: u32 = 102;
const SEND: u32 = 103;
/// Number pad keys: tags 1 to 12.
const PAD: [[&str; 3]; 4] = [["1", "2", "3"], ["4", "5", "6"], ["7", "8", "9"], ["+", "0", "#"]];
const MAX: usize = 24;
const BLUE: u32 = 0x2f86_f2ff;
const CARD: u32 = 0xffff_ff1c;
const KEY_FILL: u32 = 0xffff_ff24;
const DIM: u32 = 0xffff_ffa0;
const FAINT: u32 = 0xffff_ff60;

fn main() {
    if let Err(e) = run() {
        eprintln!("messages: {e}");
        std::process::exit(1);
    }
}

/// A node with a fixed height that stretches across.
fn band(app: &mut App, parent: Node, height: f32) -> std::io::Result<Node> {
    let n = app.node(parent)?;
    app.layout(
        n,
        Layout {
            axis: 1,
            cross: 1,
            main: 1,
            width_kind: 2,
            width: 1.0,
            height_kind: 1,
            height,
            spacing: 12.0,
            ..Default::default()
        },
    )?;
    Ok(n)
}

/// A rounded button with a label.
fn button(app: &mut App, parent: Node, text: &str, fill: u32, tag: u32, grow: bool) -> std::io::Result<Node> {
    let b = app.node(parent)?;
    let (width_kind, width) = if grow { (2, 1.0) } else { (0, 0.0) };
    app.layout(
        b,
        Layout {
            cross: 1,
            main: 1,
            width_kind,
            width,
            height_kind: 2,
            height: 1.0,
            padding: [22.0, 0.0, 22.0, 0.0],
            ..Default::default()
        },
    )?;
    app.fill(b, fill, 26.0, 0.0)?;
    app.on_tap(b, tag)?;
    let l = app.node(b)?;
    app.label(l, text, 17.0, lumenapp::WHITE, true)?;
    Ok(b)
}

/// A text line across its parent.
fn line(app: &mut App, parent: Node, text: &str, size: f32, colour: u32, semibold: bool) -> std::io::Result<Node> {
    let n = app.node(parent)?;
    app.layout(n, Layout { width_kind: 2, width: 1.0, ..Default::default() })?;
    app.label_aligned(n, text, size, colour, semibold, Align::Center)?;
    Ok(n)
}

/// The conversation list: none yet.
fn list(app: &mut App, root: Node) -> std::io::Result<()> {
    let empty = app.node(root)?;
    app.layout(
        empty,
        Layout {
            cross: 3,
            main: 1,
            width_kind: 2,
            width: 1.0,
            height_kind: 2,
            height: 1.0,
            spacing: 10.0,
            padding: [30.0, 0.0, 30.0, 0.0],
            ..Default::default()
        },
    )?;
    line(app, empty, "No messages yet", 24.0, lumenapp::WHITE, true)?;
    line(app, empty, "Texts you send and get show up here once the mobile network service runs.", 15.0, DIM, false)?;
    let bar = band(app, root, 56.0)?;
    button(app, bar, "New message", BLUE, NEW, true)?;
    Ok(())
}

/// A new message: who to (the number pad), the text (not yet: no keyboard for apps), send.
fn compose(app: &mut App, root: Node) -> std::io::Result<(Node, Node, Node)> {
    let to = app.node(root)?;
    app.layout(
        to,
        Layout {
            axis: 1,
            cross: 1,
            width_kind: 2,
            width: 1.0,
            height_kind: 1,
            height: 60.0,
            spacing: 12.0,
            padding: [18.0, 0.0, 12.0, 0.0],
            ..Default::default()
        },
    )?;
    app.fill(to, CARD, 18.0, 0.0)?;
    let label = app.node(to)?;
    app.label(label, "To", 17.0, DIM, true)?;
    let number = app.node(to)?;
    app.layout(number, Layout { width_kind: 2, width: 1.0, ..Default::default() })?;
    let del = app.node(to)?;
    app.layout(
        del,
        Layout { cross: 1, main: 1, width_kind: 1, width: 80.0, height_kind: 2, height: 1.0, ..Default::default() },
    )?;
    app.on_tap(del, DELETE)?;
    let dl = app.node(del)?;
    app.label(dl, "Delete", 15.0, lumenapp::WHITE, true)?;
    let text = app.node(root)?;
    app.layout(
        text,
        Layout {
            cross: 3,
            main: 1,
            width_kind: 2,
            width: 1.0,
            height_kind: 2,
            height: 1.0,
            padding: [18.0, 12.0, 18.0, 12.0],
            ..Default::default()
        },
    )?;
    app.fill(text, CARD, 18.0, 0.0)?;
    let hint =
        line(app, text, "Typing a message needs the keyboard for apps: it comes with texting.", 15.0, FAINT, false)?;
    for (r, keys) in PAD.iter().enumerate() {
        let row = band(app, root, 56.0)?;
        for (c, k) in keys.iter().enumerate() {
            let b = app.node(row)?;
            app.layout(
                b,
                Layout {
                    cross: 1,
                    main: 1,
                    width_kind: 2,
                    width: 1.0,
                    height_kind: 2,
                    height: 1.0,
                    ..Default::default()
                },
            )?;
            app.fill(b, KEY_FILL, 20.0, 0.0)?;
            app.on_tap(b, (r * 3 + c) as u32 + 1)?;
            let l = app.node(b)?;
            app.label(l, k, 26.0, lumenapp::WHITE, false)?;
        }
    }
    let bar = band(app, root, 56.0)?;
    button(app, bar, "Cancel", KEY_FILL, CANCEL, true)?;
    let send = button(app, bar, "Send", BLUE, SEND, true)?;
    Ok((number, send, hint))
}

fn run() -> std::io::Result<()> {
    let mut app = App::connect("messages")?;
    let mut screen: Option<Node> = None;
    let mut composing: Option<(Node, Node, Node)> = None;
    let mut to = String::new();
    let mut note = "";
    let mut rebuild = true;
    loop {
        if rebuild {
            if let Some(s) = screen.take() {
                app.remove(s)?;
            }
            let root = app.column(ROOT)?;
            app.layout(
                root,
                Layout {
                    cross: 3,
                    width_kind: 2,
                    width: 1.0,
                    height_kind: 2,
                    height: 1.0,
                    padding: [18.0, 6.0, 18.0, 26.0],
                    spacing: 12.0,
                    ..Default::default()
                },
            )?;
            composing = if composing.is_some() { Some(compose(&mut app, root)?) } else { None };
            if composing.is_none() {
                list(&mut app, root)?;
            }
            screen = Some(root);
            rebuild = false;
        }
        if let Some((number, send, hint)) = composing {
            let shown = if to.is_empty() { "a phone number" } else { &to };
            let colour = if to.is_empty() { FAINT } else { lumenapp::WHITE };
            app.label(number, shown, 20.0, colour, false)?;
            app.look(send, if to.is_empty() { 0.45 } else { 1.0 }, 1.0)?;
            let (hint_text, hint_colour) = if note.is_empty() {
                ("Typing a message needs the keyboard for apps: it comes with texting.", FAINT)
            } else {
                (note, DIM)
            };
            app.label_aligned(hint, hint_text, 15.0, hint_colour, false, Align::Center)?;
        }
        app.commit()?;
        match app.wait()? {
            Event::Tapped(NEW) => {
                composing = Some((ROOT, ROOT, ROOT));
                to.clear();
                rebuild = true;
            }
            Event::Tapped(CANCEL) => {
                composing = None;
                note = "";
                rebuild = true;
            }
            Event::Tapped(DELETE) => {
                to.pop();
                note = "";
            }
            Event::Tapped(SEND) if !to.is_empty() => note = "No mobile network service yet: texts come next",
            Event::Tapped(t) => {
                let key = (t as usize).checked_sub(1).and_then(|i| PAD.get(i / 3)?.get(i % 3));
                if let Some(k) = key
                    && to.len() < MAX
                    && composing.is_some()
                {
                    to.push_str(k);
                    note = "";
                }
            }
            Event::Close => return Ok(()),
            _ => {}
        }
    }
}
