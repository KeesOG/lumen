//! Writing a Lumen app in Rust (D49 (4)): a safe layer over the C ABI every SDK shares (`lumenc`,
//! sdk/include/lumen/lumen.h). Connect, build the UI as a tree of nodes, commit, then answer events. The system keeps
//! the tree, lays it out, animates every change and turns touches into [`Event`]s, so an app only says what changed
//! (D49 (3)); a slow app never makes the screen stutter.
//!
//! ```no_run
//! let mut app = lumenapp::App::connect("hello")?;
//! let col = app.column(lumenapp::ROOT)?;
//! let label = app.text(col, "Count: 0", 34.0)?;
//! app.button(col, "Add one", 1)?;
//! app.commit()?;
//! let mut n = 0;
//! while let lumenapp::Event::Tapped(1) = app.wait()? {
//!     n += 1;
//!     app.set_text(label, &format!("Count: {n}"), 34.0)?;
//!     app.commit()?;
//! }
//! # Ok::<(), std::io::Error>(())
//! ```

use std::io;

pub use lumenc::Layout;

/// The system style's tokens (D110): an app names them, the system gives the values of the user's style and
/// restyles the app when the user changes it.
pub use style::{Elevation, Motion, Radius, Role, Space, TextRole};

/// The app's own data folder (D64; installed apps only): kept across restarts and reboots, removed at uninstall.
/// `data::read(name, max)` and `data::write(name, bytes)`: plain names, whole files (old or new after a crash).
pub use lumenc::data;

/// A node of the app's tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node(pub u32);

/// Where a label's lines sit across its node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start = 0,
    Center = 1,
    End = 2,
}

/// The app's root: everything else hangs under it.
pub const ROOT: Node = Node(0);

#[derive(Debug)]
pub enum Event {
    /// A node with this tap tag was tapped.
    Tapped(u32),
    /// The window was closed: end.
    Close,
    /// An ask was answered with this file (open for reading) and its name.
    Granted { ask: u32, file: std::fs::File, name: String },
    /// An ask was turned down.
    Denied(u32),
    /// A surface's buffers arrived: [`App::frame`] gives one to draw into.
    Surface(Node),
    /// The surface's last frame is on screen: draw the next (once per screen frame).
    Frame(Node),
}

/// A buffer of a surface to draw one frame into: RGBA8 premultiplied, rows top first, `width * 4` bytes each.
pub struct Frame<'a> {
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next in `pixels` (at least `width * 4`; the rest of a row is not shown).
    pub stride: u32,
    pub pixels: &'a mut [u8],
}

pub const WHITE: u32 = 0xffff_ffff;

/// The app's connection to the system.
pub struct App(*mut lumenc::LumenApp);

fn ok(r: i32) -> io::Result<()> {
    if r == 0 { Ok(()) } else { Err(io::Error::other("the connection to the system failed")) }
}

impl Drop for App {
    fn drop(&mut self) {
        // SAFETY: from lumen_connect, freed only here.
        unsafe { lumenc::lumen_free(self.0) }
    }
}

impl App {
    /// The connection the system handed this app, introduced by `name`.
    pub fn connect(name: &str) -> io::Result<App> {
        // SAFETY: a live string of that length.
        let a = unsafe { lumenc::lumen_connect(name.as_ptr(), name.len()) };
        if a.is_null() {
            return Err(io::Error::other("no connection: apps are started by the system"));
        }
        Ok(App(a))
    }

    /// The app's room, in units.
    pub fn size(&self) -> (f32, f32) {
        (lumenc::lumen_width(self.0), lumenc::lumen_height(self.0))
    }

    /// A new node at the end of `parent`'s children.
    pub fn node(&mut self, parent: Node) -> io::Result<Node> {
        match lumenc::lumen_node(self.0, parent.0) {
            0 => Err(io::Error::other("no node")),
            id => Ok(Node(id)),
        }
    }

    pub fn remove(&mut self, n: Node) -> io::Result<()> {
        ok(lumenc::lumen_remove(self.0, n.0))
    }

    pub fn layout(&mut self, n: Node, l: Layout) -> io::Result<()> {
        // SAFETY: a live Layout.
        ok(unsafe { lumenc::lumen_set_layout(self.0, n.0, &l) })
    }

    pub fn fill(&mut self, n: Node, color: u32, radius: f32, elevation: f32) -> io::Result<()> {
        ok(lumenc::lumen_set_fill(self.0, n.0, color, radius, elevation))
    }

    pub fn label(&mut self, n: Node, text: &str, size: f32, color: u32, semibold: bool) -> io::Result<()> {
        self.label_aligned(n, text, size, color, semibold, Align::Start)
    }

    /// A label whose lines sit at the start, centre or end of the node's width.
    pub fn label_aligned(
        &mut self,
        n: Node,
        text: &str,
        size: f32,
        color: u32,
        semibold: bool,
        align: Align,
    ) -> io::Result<()> {
        // SAFETY: a live string of that length.
        ok(unsafe {
            lumenc::lumen_set_label(
                self.0,
                n.0,
                text.as_ptr(),
                text.len(),
                size,
                color,
                align as u8,
                u8::from(semibold),
            )
        })
    }

    /// A card in the system style: it follows the user's theme (dark or light, accent, contrast, roundness).
    pub fn fill_style(&mut self, n: Node, role: Role, radius: Radius, elevation: Elevation) -> io::Result<()> {
        ok(lumenc::lumen_set_fill_style(self.0, n.0, role as u8, radius as u8, elevation as u8))
    }

    /// Text in a text style and a colour role of the system style: it follows the user's theme and text size.
    pub fn label_style(&mut self, n: Node, text: &str, style: TextRole, role: Role, align: Align) -> io::Result<()> {
        // SAFETY: a live string of that length.
        ok(unsafe {
            lumenc::lumen_set_label_style(self.0, n.0, text.as_ptr(), text.len(), style as u8, role as u8, align as u8)
        })
    }

    /// Opacity and scale, with the spring that moves changes of this node and its children.
    pub fn look_spring(&mut self, n: Node, opacity: f32, scale: f32, spring: Motion) -> io::Result<()> {
        ok(lumenc::lumen_set_look_spring(self.0, n.0, opacity, scale, spring as u8))
    }

    /// Disabled (dimmed, no taps reach it or its children) and selected (the accent's soft card): the system
    /// draws both, the same in every app.
    pub fn state(&mut self, n: Node, disabled: bool, selected: bool) -> io::Result<()> {
        ok(lumenc::lumen_set_state(self.0, n.0, disabled, selected))
    }

    pub fn on_tap(&mut self, n: Node, tag: u32) -> io::Result<()> {
        ok(lumenc::lumen_set_tap(self.0, n.0, tag))
    }

    pub fn look(&mut self, n: Node, opacity: f32, scale: f32) -> io::Result<()> {
        ok(lumenc::lumen_set_look(self.0, n.0, opacity, scale))
    }

    /// Shows everything sent since the last commit, at once.
    pub fn commit(&mut self) -> io::Result<()> {
        ok(lumenc::lumen_commit(self.0))
    }

    /// Waits for the next event.
    pub fn wait(&mut self) -> io::Result<Event> {
        let mut e = lumenc::Event::default();
        // SAFETY: a live, writable event.
        ok(unsafe { lumenc::lumen_wait(self.0, &mut e) })?;
        Ok(match e.kind {
            lumenc::EVENT_TAPPED => Event::Tapped(e.tag),
            lumenc::EVENT_GRANTED if e.fd >= 0 => {
                // SAFETY: lumen_wait hands over a descriptor the kernel installed for us, owned by nobody else.
                let file = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(e.fd) };
                let mut buf = vec![0u8; 256];
                // SAFETY: a live buffer of buf.len() bytes.
                let n = unsafe { lumenc::lumen_granted_name(self.0, buf.as_mut_ptr(), buf.len()) };
                buf.truncate(usize::try_from(n).unwrap_or(0));
                Event::Granted { ask: e.tag, file, name: String::from_utf8_lossy(&buf).into_owned() }
            }
            lumenc::EVENT_GRANTED | lumenc::EVENT_DENIED => Event::Denied(e.tag),
            lumenc::EVENT_SURFACE => Event::Surface(Node(e.tag)),
            lumenc::EVENT_FRAME => Event::Frame(Node(e.tag)),
            _ => Event::Close,
        })
    }

    /// Asks the user for a file (D64: they pick it, and only it is handed over); `why` is shown above the picker.
    /// The answer is a later [`Event::Granted`] or [`Event::Denied`] with this `ask`.
    pub fn ask_file(&mut self, ask: u32, why: &str) -> io::Result<()> {
        // SAFETY: `why` is live for the call.
        ok(unsafe { lumenc::lumen_ask(self.0, ask, lumenc::ASK_FILE, why.as_ptr(), why.len()) })
    }

    /// Pixels per unit on this screen.
    pub fn unit(&self) -> f32 {
        lumenc::lumen_unit(self.0)
    }

    /// Makes `n` show pixels the app draws itself (D65), `width` x `height`; its box becomes that size. The buffers
    /// come as [`Event::Surface`].
    pub fn surface(&mut self, n: Node, width: u32, height: u32) -> io::Result<()> {
        ok(lumenc::lumen_surface(self.0, n.0, width, height))
    }

    /// A buffer to draw `n`'s next frame into, or None while the system holds both (wait for [`Event::Frame`]).
    pub fn frame(&mut self, n: Node) -> Option<Frame<'_>> {
        let (mut width, mut height, mut stride) = (0, 0, 0);
        // SAFETY: live, writable sizes.
        let p = unsafe { lumenc::lumen_frame(self.0, n.0, &mut width, &mut height, &mut stride) };
        if p.is_null() {
            return None;
        }
        // SAFETY: lumen_frame hands out a mapping of stride * height bytes (checked when it was mapped), the app's
        // alone until present; the borrow of self keeps it from being handed out twice.
        let pixels = unsafe { std::slice::from_raw_parts_mut(p, stride as usize * height as usize) };
        Some(Frame { width, height, stride, pixels })
    }

    /// Shows the frame drawn into [`App::frame`]'s buffer from the next screen frame on.
    pub fn present(&mut self, n: Node) -> io::Result<()> {
        ok(lumenc::lumen_present(self.0, n.0))
    }

    // ---- small helpers over the nodes ----

    /// A column under `parent` that fills it.
    pub fn column(&mut self, parent: Node) -> io::Result<Node> {
        let n = self.node(parent)?;
        self.layout(
            n,
            Layout { cross: 3, width_kind: 2, width: 1.0, height_kind: 2, height: 1.0, ..Default::default() },
        )?;
        Ok(n)
    }

    /// A row under `parent` as wide as it, its children side by side `spacing` apart.
    pub fn row(&mut self, parent: Node, spacing: f32) -> io::Result<Node> {
        let n = self.node(parent)?;
        self.layout(n, Layout { axis: 1, cross: 3, width_kind: 2, width: 1.0, spacing, ..Default::default() })?;
        Ok(n)
    }

    /// A line of text at a size of the app's own choosing (units), in the system's text colour.
    pub fn text(&mut self, parent: Node, text: &str, size: f32) -> io::Result<Node> {
        let n = self.node(parent)?;
        self.set_text(n, text, size)?;
        Ok(n)
    }

    pub fn set_text(&mut self, n: Node, text: &str, size: f32) -> io::Result<()> {
        self.sized(n, text, size, Role::OnSurface)
    }

    /// Text at a raw size in a colour role (the size is the app's, the colour follows the style).
    fn sized(&mut self, n: Node, text: &str, size: f32, role: Role) -> io::Result<()> {
        // The raw colour beside the role is what a system without the role would draw: white, as before.
        // SAFETY: a live string of that length.
        ok(unsafe {
            lumenc::lumen_set_label_mixed(
                self.0,
                n.0,
                text.as_ptr(),
                text.len(),
                size,
                WHITE,
                Align::Start as u8,
                0,
                lumenc::RAW,
                role as u8,
            )
        })
    }

    /// A line of text in a text style of the system (it follows the user's text size), in the text colour.
    pub fn styled(&mut self, parent: Node, text: &str, style: TextRole) -> io::Result<Node> {
        let n = self.node(parent)?;
        self.label_style(n, text, style, Role::OnSurface, Align::Start)?;
        Ok(n)
    }

    /// A button in the system style that sends `tag` when tapped (56 units tall: above the 48-unit touch
    /// minimum): a quiet pane with the label on it.
    pub fn button(&mut self, parent: Node, text: &str, tag: u32) -> io::Result<Node> {
        let b = self.node(parent)?;
        self.layout(b, Layout { cross: 1, main: 1, height_kind: 1, height: 56.0, ..Default::default() })?;
        self.fill_style(b, Role::Surface, Radius::L, Elevation::Low)?;
        self.on_tap(b, tag)?;
        let l = self.node(b)?;
        self.label_style(l, text, TextRole::Subheading, Role::OnSurface, Align::Center)?;
        Ok(b)
    }

    /// The main button of a screen: filled with the user's accent.
    pub fn accent_button(&mut self, parent: Node, text: &str, tag: u32) -> io::Result<Node> {
        let b = self.node(parent)?;
        self.layout(b, Layout { cross: 1, main: 1, height_kind: 1, height: 56.0, ..Default::default() })?;
        self.fill_style(b, Role::Accent, Radius::Full, Elevation::None)?;
        self.on_tap(b, tag)?;
        let l = self.node(b)?;
        self.label_style(l, text, TextRole::Subheading, Role::OnAccent, Align::Center)?;
        Ok(b)
    }
}
