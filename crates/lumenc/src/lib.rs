//! The C ABI of a Lumen app (D49 (4)), declared in `sdk/include/lumen/lumen.h`: what every SDK (Rust, C, others
//! later) is built on, so the wire format (D40) stays private to this crate and can change behind it.
//!
//! Rules of the ABI: every function takes the `lumen_app` from [`lumen_connect`] (NULL is refused, never touched);
//! calls return 0 or a node id on success and -1 / 0 on failure; strings are pointer + length (no NUL needed);
//! nothing returned needs freeing except the app itself ([`lumen_free`]). One app per thread at a time.

pub mod data;

use appproto::{Conn, Got, Msg};
use std::os::fd::{FromRawFd, OwnedFd};

/// The descriptor the system hands every app its connection on.
pub const CONNECTION_FD: i32 = 3;

pub struct LumenApp {
    conn: Conn,
    next_id: u32,
    frame: u32,
    width: f32,
    height: f32,
    /// The last granted file's name (for showing).
    granted: String,
    /// Pixels per unit.
    unit: f32,
    /// Own surfaces (D65), by node.
    surfaces: std::collections::HashMap<u32, Surface>,
}

/// A surface's two buffers, mapped here, and which of them are the app's to draw into.
struct Surface {
    width: u32,
    height: u32,
    /// Bytes from one row to the next (at least `width * 4`).
    pitch: u32,
    bufs: [lsys::Mapping; 2],
    mine: [bool; 2],
    /// Signals when the system's GPU no longer reads a buffer given back (D66): waited for before drawing into it.
    fences: [Option<OwnedFd>; 2],
    /// The buffer [`lumen_frame`] last handed out.
    drawing: Option<u8>,
}

/// A Buffers message's row pitch (0: `width * 4`) and the bytes a buffer must hold, or None when they make no sense
/// (a pitch shorter than a row, or sizes that overflow).
fn buffer_size(width: u32, height: u32, pitch: u32) -> Option<(u32, usize)> {
    let row = width.checked_mul(4)?;
    let pitch = if pitch == 0 { row } else { pitch };
    if pitch < row || width == 0 || height == 0 {
        return None;
    }
    Some((pitch, (pitch as usize).checked_mul(height as usize)?))
}

/// Maps a buffer the system sent: `len` bytes it must hold (it is sealed so it cannot shrink after this check).
fn map_buffer(fd: Option<OwnedFd>, len: usize) -> Option<lsys::Mapping> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::from(fd?);
    let size = f.seek(SeekFrom::End(0)).ok()?;
    if size < len as u64 {
        return None;
    }
    lsys::Mapping::shared(std::os::fd::AsRawFd::as_raw_fd(&f), len).ok()
}

/// How a node stacks its children and how big it is (`lumen_layout` in C). Codes as in schema/app.schema.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub axis: u8,
    pub cross: u8,
    pub main: u8,
    pub width_kind: u8,
    pub height_kind: u8,
    pub scroll: u8,
    pub width: f32,
    pub height: f32,
    /// Left, top, right, bottom.
    pub padding: [f32; 4],
    pub spacing: f32,
}

/// An event (`lumen_event` in C).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// [`EVENT_TAPPED`], [`EVENT_CLOSE`], [`EVENT_GRANTED`] or [`EVENT_DENIED`].
    pub kind: u32,
    /// The tap's tag; for Granted and Denied, the ask's number.
    pub tag: u32,
    /// Granted: the file, open for reading, now the app's to close; otherwise -1.
    pub fd: i32,
}

pub const EVENT_TAPPED: u32 = 1;
pub const EVENT_CLOSE: u32 = 2;
pub const EVENT_GRANTED: u32 = 3;
pub const EVENT_DENIED: u32 = 4;
/// A surface's buffers arrived (`tag`: the node): [`lumen_frame`] gives one to draw into.
pub const EVENT_SURFACE: u32 = 5;
/// A presented frame is on screen (`tag`: the node): draw the next.
pub const EVENT_FRAME: u32 = 6;

/// [`lumen_ask`]'s kinds (schema/app.schema `Ask`).
pub const ASK_FILE: u8 = 1;

fn is_socket(fd: i32) -> bool {
    unsafe extern "C" {
        fn fstat(fd: i32, st: *mut u8) -> i32;
    }
    // `struct stat` is at most 144 bytes on Linux targets; st_mode is the u32 at byte 16 (arm64, asm-generic) or 24
    // (x86_64).
    let mut st = [0u8; 256];
    // SAFETY: the buffer is larger than any `struct stat`.
    if unsafe { fstat(fd, st.as_mut_ptr()) } != 0 {
        return false;
    }
    let at = if cfg!(target_arch = "x86_64") { 24 } else { 16 };
    let mode = st.get(at..at + 4).and_then(|w| w.try_into().ok()).map_or(0, u32::from_le_bytes);
    mode & 0o170000 == 0o140000
}

/// # Safety
/// `p` is NULL or points at `len` readable bytes.
unsafe fn text(p: *const u8, len: usize) -> Option<String> {
    if p.is_null() {
        return (len == 0).then(String::new);
    }
    // SAFETY: the caller's promise above.
    let b = unsafe { std::slice::from_raw_parts(p, len) };
    std::str::from_utf8(b).ok().map(str::to_string)
}

fn app<'a>(a: *mut LumenApp) -> Option<&'a mut LumenApp> {
    // SAFETY: a non-NULL pointer is one lumen_connect returned and lumen_free has not freed (the ABI's rule).
    unsafe { a.as_mut() }
}

fn status(r: std::io::Result<()>) -> i32 {
    if r.is_ok() { 0 } else { -1 }
}

/// Connects to the system on the descriptor it handed this process, introduced by `name` (UTF-8, `len` bytes).
/// NULL when the process was not started by the system or the system refused it.
///
/// # Safety
/// `name` points at `len` readable bytes (or is NULL with `len` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_connect(name: *const u8, len: usize) -> *mut LumenApp {
    // A syscall the app's filter refuses is logged by number before the app ends (D38).
    lsys::sandbox::report_violations();
    // SAFETY: the caller's promise.
    let Some(name) = (unsafe { text(name, len) }) else { return std::ptr::null_mut() };
    if !is_socket(CONNECTION_FD) {
        return std::ptr::null_mut();
    }
    // SAFETY: the system installed this descriptor before exec (a socket, checked above); nothing else owns it.
    let conn = Conn::from_fd(unsafe { OwnedFd::from_raw_fd(CONNECTION_FD) });
    if conn.send(&Msg::Hello(appproto::Hello { protocol: appproto::PROTOCOL, name })).is_err() {
        return std::ptr::null_mut();
    }
    loop {
        match conn.recv(true) {
            Ok(Got::Msg(Msg::Welcome(w))) => {
                let a = LumenApp {
                    conn,
                    next_id: 1,
                    frame: 0,
                    width: w.width,
                    height: w.height,
                    granted: String::new(),
                    unit: if w.unit.is_finite() && w.unit > 0.0 { w.unit } else { 1.0 },
                    surfaces: Default::default(),
                };
                return Box::into_raw(Box::new(a));
            }
            Ok(Got::Msg(_) | Got::Nothing) => {}
            _ => return std::ptr::null_mut(),
        }
    }
}

/// Ends the connection and frees the app.
///
/// # Safety
/// `a` is NULL or from [`lumen_connect`], not freed before; not used after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_free(a: *mut LumenApp) {
    if !a.is_null() {
        // SAFETY: the caller's promise: a Box from lumen_connect, freed once.
        drop(unsafe { Box::from_raw(a) });
    }
}

/// The app's room in units (from the system's welcome); 0 for NULL.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_width(a: *mut LumenApp) -> f32 {
    app(a).map_or(0.0, |a| a.width)
}

#[unsafe(no_mangle)]
pub extern "C" fn lumen_height(a: *mut LumenApp) -> f32 {
    app(a).map_or(0.0, |a| a.height)
}

/// A new node at the end of `parent`'s children (0: the root); its id, or 0 on failure.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_node(a: *mut LumenApp, parent: u32) -> u32 {
    let Some(a) = app(a) else { return 0 };
    let id = a.next_id;
    let Some(next) = id.checked_add(1) else { return 0 };
    if a.conn.send(&Msg::Node(appproto::Node { id, parent, index: u32::MAX })).is_err() {
        return 0;
    }
    a.next_id = next;
    id
}

/// The node and everything under it go.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_remove(a: *mut LumenApp, id: u32) -> i32 {
    app(a).map_or(-1, |a| status(a.conn.send(&Msg::Remove(appproto::Remove { id }))))
}

/// # Safety
/// `l` is NULL (refused) or points at a `lumen_layout`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_set_layout(a: *mut LumenApp, id: u32, l: *const Layout) -> i32 {
    // SAFETY: the caller's promise.
    let (Some(a), Some(l)) = (app(a), unsafe { l.as_ref() }) else { return -1 };
    let m = appproto::Layout {
        id,
        axis: l.axis,
        cross: l.cross,
        main: l.main,
        width_kind: l.width_kind,
        width: l.width,
        height_kind: l.height_kind,
        height: l.height,
        padding: l.padding.to_vec(),
        spacing: l.spacing,
        scroll: l.scroll != 0,
    };
    status(a.conn.send(&Msg::Layout(m)))
}

/// A rounded card (colour 0xRRGGBBAA) behind the node's children.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_set_fill(a: *mut LumenApp, id: u32, color: u32, radius: f32, elevation: f32) -> i32 {
    app(a).map_or(-1, |a| {
        status(a.conn.send(&Msg::Fill(appproto::Fill { id, color, radius, elevation, ..Default::default() })))
    })
}

/// The colour as the wire takes it (0xRRGGBBAA).
fn packed(c: style::Color) -> u32 {
    c.iter().fold(0u32, |n, v| n << 8 | (v.clamp(0.0, 1.0) * 255.0).round() as u32)
}

/// What a system that does not know a token draws instead: Lumen's own dark style.
fn fallback() -> &'static style::Style {
    static STYLE: std::sync::OnceLock<style::Style> = std::sync::OnceLock::new();
    STYLE.get_or_init(style::Style::default)
}

/// A rounded card in the system style (D110): a colour role, a radius token and an elevation token
/// (`LUMEN_ROLE_*`, `LUMEN_RADIUS_*`, `LUMEN_ELEVATION_*`). The system resolves them and restyles the node when the
/// user changes the style. -1: not a token.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_set_fill_style(a: *mut LumenApp, id: u32, role: u8, radius: u8, elevation: u8) -> i32 {
    let (Some(r), Some(rad), Some(e)) =
        (style::Role::from_u8(role), style::Radius::from_u8(radius), style::Elevation::from_u8(elevation))
    else {
        return -1;
    };
    let f = fallback();
    lumen_set_fill_mixed(a, id, packed(f.color(r)), f.radius(rad), f.elevation(e), role, radius, elevation)
}

/// A token as the wire takes it: `LUMEN_RAW` is 0 (the raw value), token n is n + 1. None: neither.
fn wire<T>(token: u8, from: fn(u8) -> Option<T>) -> Option<u8> {
    if token == RAW { Some(0) } else { from(token).and(token.checked_add(1)) }
}

/// In place of a token: the raw value beside it is what is drawn (`LUMEN_RAW` in C).
pub const RAW: u8 = 255;

/// A card with raw values and tokens mixed (D88): each of `role`, `radius_role`, `elevation_role` is a token or
/// `LUMEN_RAW`; where it is a token, the raw value beside it is only what a system that does not know the token
/// draws. -1: not a token.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_set_fill_mixed(
    a: *mut LumenApp,
    id: u32,
    color: u32,
    radius: f32,
    elevation: f32,
    role: u8,
    radius_role: u8,
    elevation_role: u8,
) -> i32 {
    let (Some(role), Some(radius_role), Some(elevation_role)) = (
        wire(role, style::Role::from_u8),
        wire(radius_role, style::Radius::from_u8),
        wire(elevation_role, style::Elevation::from_u8),
    ) else {
        return -1;
    };
    let fill = appproto::Fill { id, color, radius, elevation, role, radius_role, elevation_role };
    app(a).map_or(-1, |a| status(a.conn.send(&Msg::Fill(fill))))
}

/// The node's text (UTF-8, `len` bytes): size in units, colour 0xRRGGBBAA, align 0 start / 1 centre / 2 end, weight
/// 0 regular / 1 semibold.
///
/// # Safety
/// `s` points at `len` readable bytes (or is NULL with `len` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_set_label(
    a: *mut LumenApp,
    id: u32,
    s: *const u8,
    len: usize,
    size: f32,
    color: u32,
    align: u8,
    weight: u8,
) -> i32 {
    // SAFETY: the caller's promise.
    let (Some(a), Some(text)) = (app(a), unsafe { text(s, len) }) else { return -1 };
    status(a.conn.send(&Msg::Label(appproto::Label { id, text, size, color, align, weight, ..Default::default() })))
}

/// The node's text in the system style (D110): a text style (`LUMEN_TEXT_*`: its size follows the user's text
/// size) and a colour role. -1: not a token.
///
/// # Safety
/// `s` points at `len` readable bytes (or is NULL with `len` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_set_label_style(
    a: *mut LumenApp,
    id: u32,
    s: *const u8,
    len: usize,
    text_style: u8,
    role: u8,
    align: u8,
) -> i32 {
    let (Some(t), Some(r)) = (style::TextRole::from_u8(text_style), style::Role::from_u8(role)) else { return -1 };
    let (f, st) = (fallback(), fallback().text(t));
    let (color, weight) = (packed(f.color(r)), u8::from(st.weight >= 550));
    // SAFETY: the caller's promise, passed on.
    unsafe { lumen_set_label_mixed(a, id, s, len, st.size, color, align, weight, text_style, role) }
}

/// The node's text with raw values and tokens mixed (D88): `text_style` and `role` are tokens or `LUMEN_RAW`
/// (then `size` and `weight`, or `color`, are drawn). -1: not a token.
///
/// # Safety
/// `s` points at `len` readable bytes (or is NULL with `len` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_set_label_mixed(
    a: *mut LumenApp,
    id: u32,
    s: *const u8,
    len: usize,
    size: f32,
    color: u32,
    align: u8,
    weight: u8,
    text_style: u8,
    role: u8,
) -> i32 {
    let (Some(style), Some(role)) = (wire(text_style, style::TextRole::from_u8), wire(role, style::Role::from_u8))
    else {
        return -1;
    };
    // SAFETY: the caller's promise.
    let (Some(a), Some(text)) = (app(a), unsafe { text(s, len) }) else { return -1 };
    status(a.conn.send(&Msg::Label(appproto::Label { id, text, size, color, align, weight, role, style })))
}

/// A tap on the node sends a Tapped event with `tag` (0: none).
#[unsafe(no_mangle)]
pub extern "C" fn lumen_set_tap(a: *mut LumenApp, id: u32, tag: u32) -> i32 {
    app(a).map_or(-1, |a| status(a.conn.send(&Msg::Tap(appproto::Tap { id, tag }))))
}

/// Opacity (0–1) and scale; the system animates to them.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_set_look(a: *mut LumenApp, id: u32, opacity: f32, scale: f32) -> i32 {
    app(a).map_or(-1, |a| status(a.conn.send(&Msg::Look(appproto::Look { id, opacity, scale, spring: 0 }))))
}

/// The node's state (K1 step 2): disabled (dimmed, no taps reach it or its children) and selected (the accent's
/// soft card), drawn by the system the same in every app.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_set_state(a: *mut LumenApp, id: u32, disabled: bool, selected: bool) -> i32 {
    app(a).map_or(-1, |a| status(a.conn.send(&Msg::State(appproto::State { id, disabled, selected }))))
}

/// Opacity and scale, and how changes of this node and its children move: a spring token (`LUMEN_SPRING_*`).
/// -1: not a token.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_set_look_spring(a: *mut LumenApp, id: u32, opacity: f32, scale: f32, spring: u8) -> i32 {
    if style::Motion::from_u8(spring).is_none() {
        return -1;
    }
    let look = appproto::Look { id, opacity, scale, spring: spring.saturating_add(1) };
    app(a).map_or(-1, |a| status(a.conn.send(&Msg::Look(look))))
}

/// Shows everything sent since the last commit, at once.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_commit(a: *mut LumenApp) -> i32 {
    let Some(a) = app(a) else { return -1 };
    a.frame = a.frame.wrapping_add(1);
    status(a.conn.send(&Msg::Commit(appproto::Commit { frame: a.frame })))
}

/// Waits for the next event. 0 and `*e` filled, or -1 (the connection failed: end).
///
/// # Safety
/// `e` is NULL (refused) or points at a writable `lumen_event`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_wait(a: *mut LumenApp, e: *mut Event) -> i32 {
    // SAFETY: the caller's promise.
    let (Some(a), Some(e)) = (app(a), unsafe { e.as_mut() }) else { return -1 };
    loop {
        match a.conn.recv(true) {
            Ok(Got::Msg(Msg::Tapped(t))) => *e = Event { kind: EVENT_TAPPED, tag: t.tag, fd: -1 },
            Ok(Got::Msg(Msg::Close(_)) | Got::Closed) => *e = Event { kind: EVENT_CLOSE, tag: 0, fd: -1 },
            // The descriptor came in SCM_RIGHTS, installed by the kernel for us (never a number the peer wrote).
            Ok(Got::Msg(Msg::Granted(g))) => {
                let Some(file) = g.file else {
                    *e = Event { kind: EVENT_DENIED, tag: g.ask, fd: -1 };
                    return 0;
                };
                a.granted = g.name;
                *e = Event { kind: EVENT_GRANTED, tag: g.ask, fd: std::os::fd::IntoRawFd::into_raw_fd(file) };
            }
            Ok(Got::Msg(Msg::Denied(d))) => *e = Event { kind: EVENT_DENIED, tag: d.ask, fd: -1 },
            Ok(Got::Msg(Msg::Buffers(b))) => {
                let Some((pitch, len)) = buffer_size(b.width, b.height, b.pitch) else { continue };
                let (Some(x), Some(y)) = (map_buffer(b.first, len), map_buffer(b.second, len)) else { continue };
                let (width, height) = (b.width, b.height);
                let s = Surface {
                    width,
                    height,
                    pitch,
                    bufs: [x, y],
                    mine: [true; 2],
                    fences: [None, None],
                    drawing: None,
                };
                a.surfaces.insert(b.id, s);
                *e = Event { kind: EVENT_SURFACE, tag: b.id, fd: -1 };
            }
            Ok(Got::Msg(Msg::Released(r))) => {
                let b = usize::from(r.buffer);
                let Some(s) = a.surfaces.get_mut(&r.id).filter(|_| b < 2) else { continue };
                s.mine[b & 1] = true;
                s.fences[b & 1] = r.fence;
                *e = Event { kind: EVENT_FRAME, tag: r.id, fd: -1 };
            }
            Ok(_) => continue,
            Err(_) => return -1,
        }
        return 0;
    }
}

/// Pixels per unit on this screen: a surface of `w` units is `w * lumen_unit` pixels wide.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_unit(a: *mut LumenApp) -> f32 {
    app(a).map_or(1.0, |a| a.unit)
}

/// Asks for node `id` to show pixels the app draws itself, `width` x `height` (D65); 0 x 0 stops it. The node's box
/// becomes that size. The buffers come as [`EVENT_SURFACE`].
#[unsafe(no_mangle)]
pub extern "C" fn lumen_surface(a: *mut LumenApp, id: u32, width: u32, height: u32) -> i32 {
    let Some(a) = app(a) else { return -1 };
    if width == 0 || height == 0 {
        a.surfaces.remove(&id);
    }
    status(a.conn.send(&Msg::Surface(appproto::Surface { id, width, height })))
}

/// A buffer of node `id`'s surface to draw the next frame into (RGBA8 premultiplied, rows top first, `*stride`
/// bytes from one row to the next, `*width * 4` of them pixels), or NULL when the system holds both (wait for
/// [`EVENT_FRAME`]). Valid until [`lumen_present`]. May wait until the system's GPU has finished reading it.
///
/// # Safety
/// `width`, `height` and `stride` are NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_frame(
    a: *mut LumenApp,
    id: u32,
    width: *mut u32,
    height: *mut u32,
    stride: *mut u32,
) -> *mut u8 {
    let Some(s) = app(a).and_then(|a| a.surfaces.get_mut(&id)) else { return std::ptr::null_mut() };
    let Some(b) = s.drawing.or_else(|| s.mine.iter().position(|m| *m).map(|b| b as u8)) else {
        return std::ptr::null_mut();
    };
    s.drawing = Some(b);
    // The GPU may still read this buffer for frames the screen already showed: wait for it (a fence the kernel
    // gave us; a broken one only means a torn frame of our own).
    if let Some(f) = s.fences[usize::from(b) & 1].take() {
        let mut p = [lsys::PollFd { fd: std::os::fd::AsRawFd::as_raw_fd(&f), events: lsys::POLLIN, revents: 0 }];
        let _ = lsys::poll(&mut p, -1);
    }
    // SAFETY: the caller's promise.
    unsafe {
        if let Some(w) = width.as_mut() {
            *w = s.width;
        }
        if let Some(h) = height.as_mut() {
            *h = s.height;
        }
        if let Some(r) = stride.as_mut() {
            *r = s.pitch;
        }
    }
    s.bufs[usize::from(b)].as_ptr()
}

/// Shows the frame drawn into [`lumen_frame`]'s buffer from the next screen frame on.
#[unsafe(no_mangle)]
pub extern "C" fn lumen_present(a: *mut LumenApp, id: u32) -> i32 {
    let Some(a) = app(a) else { return -1 };
    let Some(s) = a.surfaces.get_mut(&id) else { return -1 };
    let Some(b) = s.drawing.take() else { return -1 };
    s.mine[usize::from(b)] = false;
    status(a.conn.send(&Msg::Present(appproto::Present { id, buffer: b })))
}

/// The app's own data folder's descriptor (D64), or -1 when the system handed it none (apps not installed).
#[unsafe(no_mangle)]
pub extern "C" fn lumen_data_dir() -> i32 {
    data::dir().map_or(-1, |_| data::DATA_FD)
}

fn name_arg<'a>(name: *const u8, len: usize) -> Option<&'a str> {
    if name.is_null() {
        return None;
    }
    // SAFETY: the caller's promise (lumen.h): `name` points at `len` readable bytes.
    std::str::from_utf8(unsafe { std::slice::from_raw_parts(name, len) }).ok()
}

/// Reads file `name` of the app's data folder into `buf` (at most `cap` bytes): its length, -1 when there is no such
/// file, -2 on any other failure (bigger than `cap` included).
///
/// # Safety
/// `name` points at `name_len` bytes; `buf` at `cap` writable bytes (or is NULL with `cap` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_data_read(name: *const u8, name_len: usize, buf: *mut u8, cap: usize) -> i64 {
    let Some(n) = name_arg(name, name_len) else { return -2 };
    match data::read(n, cap) {
        Ok(None) => -1,
        Ok(Some(bytes)) if buf.is_null() && !bytes.is_empty() => -2,
        Ok(Some(bytes)) => {
            if !bytes.is_empty() {
                // SAFETY: bytes.len() <= cap (data::read's limit); the caller's promise covers cap bytes at buf.
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, bytes.len()) };
            }
            i64::try_from(bytes.len()).unwrap_or(-2)
        }
        Err(_) => -2,
    }
}

/// Replaces file `name` of the app's data folder with `len` bytes at `data`, whole (old or new after a crash): 0, or
/// -1 on failure.
///
/// # Safety
/// `name` points at `name_len` bytes; `data` at `len` readable bytes (or is NULL with `len` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_data_write(name: *const u8, name_len: usize, data: *const u8, len: usize) -> i32 {
    let Some(n) = name_arg(name, name_len) else { return -1 };
    let bytes: &[u8] = if len == 0 {
        &[]
    } else if data.is_null() {
        return -1;
    } else {
        // SAFETY: the caller's promise: `len` readable bytes at `data`.
        unsafe { std::slice::from_raw_parts(data, len) }
    };
    if data::write(n, bytes).is_ok() { 0 } else { -1 }
}

/// Asks for something outside the app (D40, D64): kind 1 ([`ASK_FILE`]) is a file the user picks. `why` is shown
/// above the picker. The answer comes later through [`lumen_wait`] as Granted or Denied with this `ask` number.
///
/// # Safety
/// `why` points at `len` readable bytes (or is NULL with `len` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_ask(a: *mut LumenApp, ask: u32, kind: u8, why: *const u8, len: usize) -> i32 {
    // SAFETY: the caller's promise.
    let (Some(a), Some(why)) = (app(a), unsafe { text(why, len) }) else { return -1 };
    status(a.conn.send(&Msg::Ask(appproto::Ask { ask, kind, why })))
}

/// The last granted file's name into `buf` (at most `cap` bytes, cut at a character): its length, -1 for NULL.
///
/// # Safety
/// `buf` points at `cap` writable bytes (or is NULL with `cap` 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lumen_granted_name(a: *mut LumenApp, buf: *mut u8, cap: usize) -> i64 {
    let Some(a) = app(a) else { return -1 };
    let mut n = a.granted.len().min(cap);
    while !a.granted.is_char_boundary(n) {
        n -= 1;
    }
    if n > 0 {
        if buf.is_null() {
            return -1;
        }
        // SAFETY: n <= cap; the caller's promise covers cap bytes at buf.
        unsafe { std::ptr::copy_nonoverlapping(a.granted.as_ptr(), buf, n) };
    }
    n as i64
}

#[cfg(test)]
mod tests {
    /// The C header's token numbers are the tokens' places in the style crate.
    #[test]
    fn header_tokens_match_the_style() {
        let h = include_str!("../../../sdk/include/lumen/lumen.h");
        let check = |prefix: &str, names: Vec<&str>| {
            let got: Vec<(String, usize)> = h
                .lines()
                .filter_map(|l| l.strip_prefix("#define ")?.strip_prefix(prefix))
                .filter_map(|l| l.split_once(' '))
                .map(|(n, v)| (n.to_lowercase(), v.trim().parse().unwrap()))
                .collect();
            let want: Vec<(String, usize)> = names.iter().enumerate().map(|(i, n)| (n.to_string(), i)).collect();
            assert_eq!(got, want, "{prefix}");
        };
        check("LUMEN_ROLE_", style::Role::ALL.iter().map(|t| t.name()).collect());
        check("LUMEN_TEXT_", style::TextRole::ALL.iter().map(|t| t.name()).collect());
        check("LUMEN_RADIUS_", style::Radius::ALL.iter().map(|t| t.name()).collect());
        check("LUMEN_ELEVATION_", style::Elevation::ALL.iter().map(|t| t.name()).collect());
        check("LUMEN_SPRING_", style::Motion::ALL.iter().map(|t| t.name()).collect());
        assert_eq!(super::packed([1.0, 0.5, 0.0, 1.0]), 0xff80_00ff);
    }

    use super::*;

    #[test]
    fn buffer_sizes_from_the_system_are_checked() {
        assert_eq!(buffer_size(720, 10, 0), Some((2880, 28800)), "0: rows of width * 4");
        assert_eq!(buffer_size(720, 10, 2944), Some((2944, 29440)));
        assert_eq!(buffer_size(720, 10, 2879), None, "shorter than a row");
        assert_eq!(buffer_size(0, 10, 0), None);
        assert_eq!(buffer_size(10, 0, 64), None);
        assert_eq!(buffer_size(u32::MAX, 2, 0), None, "row overflows");
        assert_eq!(buffer_size(1 << 30, 1, 0), None, "row overflows");
    }

    #[test]
    fn null_is_refused_everywhere() {
        let n = std::ptr::null_mut();
        assert_eq!(lumen_node(n, 0), 0);
        assert_eq!(lumen_commit(n), -1);
        assert_eq!(lumen_set_tap(n, 1, 1), -1);
        // SAFETY: NULL pointers are part of the ABI.
        unsafe {
            assert_eq!(lumen_set_layout(n, 1, std::ptr::null()), -1);
            assert_eq!(lumen_wait(n, std::ptr::null_mut()), -1);
            assert_eq!(lumen_set_label(n, 1, std::ptr::null(), 0, 1.0, 0, 0, 0), -1);
            lumen_free(n);
        }
        assert_eq!(lumen_width(n), 0.0);
    }

    #[test]
    fn layout_matches_its_c_declaration() {
        // sdk/include/lumen/lumen.h: six u8 (+ 2 to align), width, height, padding[4], spacing: 8 + 7 * 4 bytes.
        assert_eq!(std::mem::size_of::<Layout>(), 36);
        assert_eq!(std::mem::offset_of!(Layout, width), 8);
        assert_eq!(std::mem::offset_of!(Layout, padding), 16);
        // lumen_event: kind, tag, fd.
        assert_eq!(std::mem::size_of::<Event>(), 12);
        assert_eq!(std::mem::offset_of!(Event, fd), 8);
    }

    #[test]
    fn text_must_be_utf8() {
        let bad = [0xffu8, 0xfe];
        // SAFETY: live buffers of the given lengths.
        unsafe {
            assert!(text(bad.as_ptr(), 2).is_none());
            assert_eq!(text(b"ok".as_ptr(), 2).as_deref(), Some("ok"));
            assert_eq!(text(std::ptr::null(), 0).as_deref(), Some(""));
            assert!(text(std::ptr::null(), 3).is_none());
        }
    }
}
