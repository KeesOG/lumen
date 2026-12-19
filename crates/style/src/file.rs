//! The theme file: Lumen's own line format, read strictly. A theme file is foreign bytes (it comes in an app's
//! `.lum`, or from a user): nothing here indexes, unwraps or trusts a length, and anything not understood is an
//! error with its line, never skipped.
//!
//! ```text
//! lumen-style 1
//! # A comment. One setting a line: a key, then its values, separated by spaces.
//! accent.hue 150                    degrees, 0 to 360
//! accent.chroma 0.14                0 to 0.4
//! neutral.hue 150
//! neutral.chroma 0.02
//! color.dark.surface #20242b        a role in one mode: #rrggbb or #rrggbbaa
//! color.light.outline =on_surface_faint     or another role's colour
//! text.body 15 400 1.4              size (units), weight, line height (multiple of the size)
//! space.m 12
//! radius.l 18
//! elevation.high 18
//! spring.spatial 0.38 0.86          response (s), damping ratio
//! ```

// AUDIT S22: this module reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use crate::{Elevation, Motion, Radius, Role, Set, Space, Spring, TextRole, TextStyle, Theme, Unreadable};

/// A theme file is at most this long (bytes).
pub const MAX_FILE: usize = 16 * 1024;
/// A line is at most this long (bytes).
const MAX_LINE: usize = 160;
const HEAD: &str = "lumen-style 1";

/// Why a theme file was refused: the line (1 is the first; 0: the file as a whole) and what is wrong with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Error {
    pub line: u32,
    pub what: What,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    /// Longer than [`MAX_FILE`].
    TooLong,
    /// A byte that is not printable ASCII or a line feed.
    Byte,
    LineTooLong,
    /// The first line is not `lumen-style 1`.
    Head,
    /// A key this version does not know.
    Key,
    /// Too few or too many values for the key.
    Count,
    /// Not a plain decimal number (up to 4 digits, up to 3 after the point).
    Number,
    /// A number outside what the key allows.
    Range,
    /// Not `#rrggbb`, `#rrggbbaa` or `=role`.
    Color,
    /// The key was set already.
    Twice,
    /// Colour aliases that lead back to themselves.
    Ring,
    /// The colours leave text unreadable.
    Unreadable(Unreadable),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 {
            write!(f, "line {}: ", self.line)?;
        }
        match self.what {
            What::TooLong => write!(f, "the file is longer than {MAX_FILE} bytes"),
            What::Byte => write!(f, "a byte that is not plain text"),
            What::LineTooLong => write!(f, "the line is longer than {MAX_LINE} bytes"),
            What::Head => write!(f, "the first line must be `{HEAD}`"),
            What::Key => write!(f, "unknown key"),
            What::Count => write!(f, "wrong number of values"),
            What::Number => write!(f, "not a plain number"),
            What::Range => write!(f, "the number is out of range"),
            What::Color => write!(f, "not a colour (#rrggbb, #rrggbbaa or =role)"),
            What::Twice => write!(f, "set twice"),
            What::Ring => write!(f, "colour aliases lead back to themselves"),
            What::Unreadable(u) => write!(
                f,
                "{} on {} ({}) has contrast {:.2}, needs {:.1}",
                u.text.name(),
                u.on.name(),
                if u.dark { "dark" } else { "light" },
                u.contrast,
                u.needs
            ),
        }
    }
}

impl std::error::Error for Error {}

/// One setting of a file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Setting {
    /// accent (true) or neutral; hue (true) or chroma.
    Tint {
        accent: bool,
        hue: bool,
        value: f32,
    },
    Color {
        dark: bool,
        role: Role,
        set: Set,
    },
    Text(TextRole, TextStyle),
    Space(Space, f32),
    Radius(Radius, f32),
    Elevation(Elevation, f32),
    Spring(Motion, Spring),
}

impl Setting {
    /// What it sets, to find a key set twice: (kind, which, mode).
    fn slot(&self) -> (u8, u8, u8) {
        match *self {
            Setting::Tint { accent, hue, .. } => (0, accent as u8, hue as u8),
            Setting::Color { dark, role, .. } => (1, role as u8, dark as u8),
            Setting::Text(t, _) => (2, t as u8, 0),
            Setting::Space(s, _) => (3, s as u8, 0),
            Setting::Radius(r, _) => (4, r as u8, 0),
            Setting::Elevation(e, _) => (5, e as u8, 0),
            Setting::Spring(m, _) => (6, m as u8, 0),
        }
    }
}

/// A read theme file: settings to lay over a theme.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Sheet(Vec<Setting>);

/// A plain decimal: 1 to 4 digits, then optionally a point and 1 to 3 digits. No sign, exponent, `inf` or `nan`.
fn number(s: &str) -> Option<f32> {
    let (whole, part) = match s.split_once('.') {
        Some((w, p)) => (w, p),
        None => (s, ""),
    };
    let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    let plain = (1..=4).contains(&whole.len()) && digits(whole) && part.len() <= 3 && digits(part);
    if !plain || (part.is_empty() && s.contains('.')) {
        return None;
    }
    let value = |t: &str| t.chars().try_fold(0u32, |n, c| n.checked_mul(10)?.checked_add(c.to_digit(10)?));
    let scale = [1.0, 10.0, 100.0, 1000.0].get(part.len()).copied()?;
    Some(value(whole)? as f32 + value(part)? as f32 / scale)
}

/// A number of the key's range.
fn ranged(s: &str, lo: f32, hi: f32) -> Result<f32, What> {
    let v = number(s).ok_or(What::Number)?;
    if (lo..=hi).contains(&v) { Ok(v) } else { Err(What::Range) }
}

/// `#rrggbb`, `#rrggbbaa` or `=role`.
fn color(s: &str) -> Option<Set> {
    if let Some(name) = s.strip_prefix('=') {
        return Role::from_name(name).map(Set::Alias);
    }
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    let mut c = [1.0f32; 4];
    for (slot, pair) in c.iter_mut().zip(hex.as_bytes().chunks(2)) {
        let mut v = 0u32;
        for b in pair {
            v = v.checked_mul(16)?.checked_add(char::from(*b).to_digit(16)?)?;
        }
        *slot = v as f32 / 255.0;
    }
    Some(Set::Value(c))
}

/// The values of a line, exactly `N` of them.
fn values<'a, const N: usize>(mut rest: impl Iterator<Item = &'a str>) -> Result<[&'a str; N], What> {
    let mut out = [""; N];
    for slot in out.iter_mut() {
        *slot = rest.next().ok_or(What::Count)?;
    }
    if rest.next().is_some() { Err(What::Count) } else { Ok(out) }
}

fn setting<'a>(key: &str, rest: impl Iterator<Item = &'a str>) -> Result<Setting, What> {
    let mut parts = key.split('.');
    let (kind, name, last) = (parts.next().unwrap_or(""), parts.next().ok_or(What::Key)?, parts.next());
    if parts.next().is_some() || (last.is_some() != (kind == "color")) {
        return Err(What::Key);
    }
    Ok(match kind {
        "accent" | "neutral" => {
            let [v] = values(rest)?;
            let hue = match name {
                "hue" => true,
                "chroma" => false,
                _ => return Err(What::Key),
            };
            let value = if hue { ranged(v, 0.0, 360.0)? } else { ranged(v, 0.0, 0.4)? };
            Setting::Tint { accent: kind == "accent", hue, value }
        }
        "color" => {
            let dark = match name {
                "dark" => true,
                "light" => false,
                _ => return Err(What::Key),
            };
            let role = last.and_then(Role::from_name).ok_or(What::Key)?;
            let [v] = values(rest)?;
            Setting::Color { dark, role, set: color(v).ok_or(What::Color)? }
        }
        "text" => {
            let role = TextRole::from_name(name).ok_or(What::Key)?;
            let [size, weight, line] = values(rest)?;
            let weight = ranged(weight, 100.0, 900.0)?;
            if weight.fract() != 0.0 {
                return Err(What::Number);
            }
            Setting::Text(
                role,
                TextStyle { size: ranged(size, 8.0, 200.0)?, weight: weight as u16, line: ranged(line, 1.0, 2.0)? },
            )
        }
        "space" => {
            let [v] = values(rest)?;
            Setting::Space(Space::from_name(name).ok_or(What::Key)?, ranged(v, 0.0, 128.0)?)
        }
        "radius" => {
            let [v] = values(rest)?;
            // `full` is not a number a theme chooses.
            let r = Radius::from_name(name).filter(|r| *r != Radius::Full).ok_or(What::Key)?;
            Setting::Radius(r, ranged(v, 0.0, 64.0)?)
        }
        "elevation" => {
            let [v] = values(rest)?;
            Setting::Elevation(Elevation::from_name(name).ok_or(What::Key)?, ranged(v, 0.0, 48.0)?)
        }
        "spring" => {
            let [response, damping] = values(rest)?;
            let m = Motion::from_name(name).ok_or(What::Key)?;
            Setting::Spring(m, Spring { response: ranged(response, 0.0, 2.0)?, damping: ranged(damping, 0.2, 2.0)? })
        }
        _ => return Err(What::Key),
    })
}

impl Sheet {
    /// Reads a theme file. Everything in it must be understood: see the module's text for the format.
    pub fn read(bytes: &[u8]) -> Result<Sheet, Error> {
        let whole = |what| Error { line: 0, what };
        if bytes.len() > MAX_FILE {
            return Err(whole(What::TooLong));
        }
        if !bytes.iter().all(|b| *b == b'\n' || (0x20..=0x7e).contains(b)) {
            return Err(whole(What::Byte));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| whole(What::Byte))?;
        let mut out: Vec<Setting> = Vec::new();
        // At most MAX_FILE lines, so the count fits.
        for (n, line) in (1u32..).zip(text.split('\n')) {
            let at = |what| Error { line: n, what };
            if line.len() > MAX_LINE {
                return Err(at(What::LineTooLong));
            }
            if n == 1 {
                if line != HEAD {
                    return Err(at(What::Head));
                }
                continue;
            }
            let mut words = line.split(' ').filter(|w| !w.is_empty());
            let Some(key) = words.next() else { continue };
            if key.starts_with('#') {
                continue;
            }
            let s = setting(key, words).map_err(at)?;
            if out.iter().any(|o| o.slot() == s.slot()) {
                return Err(at(What::Twice));
            }
            out.push(s);
        }
        let sheet = Sheet(out);
        if sheet.ring() {
            return Err(whole(What::Ring));
        }
        Ok(sheet)
    }

    /// Whether following the aliases of some role in some mode never ends.
    fn ring(&self) -> bool {
        let next = |dark: bool, role: Role| {
            self.0.iter().find_map(|s| match *s {
                Setting::Color { dark: d, role: r, set: Set::Alias(to) } if d == dark && r == role => Some(to),
                _ => None,
            })
        };
        [false, true].into_iter().any(|dark| {
            Role::ALL.iter().any(|&start| {
                let mut at = start;
                for _ in 0..=Role::COUNT {
                    match next(dark, at) {
                        Some(to) => at = to,
                        None => return false,
                    }
                }
                true
            })
        })
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Lays the settings over `t`.
    pub(crate) fn apply(&self, t: &mut Theme) {
        for s in &self.0 {
            match *s {
                Setting::Tint { accent, hue, value } => {
                    let tint = if accent { &mut t.accent } else { &mut t.neutral };
                    *(if hue { &mut tint.hue } else { &mut tint.chroma }) = value;
                }
                Setting::Color { dark, role, set } => {
                    let [light, night] = &mut t.colors;
                    if let Some(slot) = (if dark { night } else { light }).get_mut(role as usize) {
                        *slot = Some(set);
                    }
                }
                Setting::Text(r, v) => put(&mut t.text, r as usize, v),
                Setting::Space(r, v) => put(&mut t.space, r as usize, v),
                Setting::Radius(r, v) => put(&mut t.radius, r as usize, v),
                Setting::Elevation(r, v) => put(&mut t.elevation, r as usize, v),
                Setting::Spring(r, v) => put(&mut t.spring, r as usize, v),
            }
        }
    }
}

fn put<T>(all: &mut [T], at: usize, v: T) {
    if let Some(slot) = all.get_mut(at) {
        *slot = v;
    }
}
