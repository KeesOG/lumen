//! The on-screen keyboard (D81): the shell's own sheet, drawn with the toolkit. What is typed stays in the shell
//! until the sheet hands it over as finished text. QWERTY with shift (once, then lock), two pages of numbers and
//! symbols that hold every printable ASCII character, backspace that repeats while held.

use ui::{Cross, FontRef, Main, Size, View, column, row, spacer, text};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Letters,
    Symbols,
    More,
}

/// Shift: off, for the next letter, or on until tapped again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Shift {
    #[default]
    Off,
    Once,
    Lock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Shift,
    Back,
    Page(Page),
    Space,
    Enter,
}

/// The rows of character keys per page (the bottom row is the same on every page).
const LETTERS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
const SYMBOLS: [&str; 3] = ["1234567890", "@#$_&-+()/", "*\"':;!?"];
const MORE: [&str; 3] = ["1234567890", "~`|^%=<>[]", "{}\\,."];

/// A key's height and the gaps between keys (units).
const KEY_H: f32 = 46.0;
const GAP: f32 = 6.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keyboard {
    pub page: Page,
    pub shift: Shift,
}

impl Keyboard {
    /// What `key` does to `text`; true for Enter (the caller decides what it means).
    pub fn press(&mut self, key: Key, text: &mut String, max: usize) -> bool {
        match key {
            Key::Char(c) => {
                let c = if self.shift != Shift::Off { c.to_ascii_uppercase() } else { c };
                if text.chars().count() < max {
                    text.push(c);
                }
                if self.shift == Shift::Once {
                    self.shift = Shift::Off;
                }
            }
            Key::Space if text.chars().count() < max => text.push(' '),
            Key::Space => {}
            Key::Back => {
                text.pop();
            }
            Key::Shift => {
                self.shift = match self.shift {
                    Shift::Off => Shift::Once,
                    Shift::Once => Shift::Lock,
                    Shift::Lock => Shift::Off,
                }
            }
            Key::Page(p) => {
                self.page = p;
                self.shift = Shift::Off;
            }
            Key::Enter => return true,
        }
        false
    }

    /// The keyboard: `enter` labels the Enter key, `ready` lights it; `msg` turns a key into the app's message.
    pub fn view<M: Clone + 'static>(
        &self,
        st: &style::Style,
        regular: &FontRef,
        semibold: &FontRef,
        enter: &str,
        ready: bool,
        msg: impl Fn(Key) -> M,
    ) -> View<M> {
        use style::{Radius, Role, TextRole};
        // On a raised sheet: a letter key stands out of it, a function key lies in it; the key that is on
        // (shift held, Enter ready) is filled. Each is a fill and the role of the text on it.
        const KEY: (Role, Role) = (Role::Veil, Role::OnSurface);
        const FUNCTION: (Role, Role) = (Role::SurfaceSunken, Role::OnSurface);
        // Key faces are the keys' pictures, sized to the key: they do not grow with the text size.
        let word = st.text(TextRole::BodyLarge).size;
        let key = |label: String, grow: f32, (fill, ink): (Role, Role), k: Key, font: &FontRef, size: f32| {
            let v = column(vec![text(label, font, size).color(st.color(ink))])
                .cross(Cross::Center)
                .main(Main::Center)
                .grow(grow)
                .height(Size::Fixed(KEY_H))
                .fill(st.color(fill), st.radius(Radius::S), 0.0)
                .on_tap(msg(k));
            if k == Key::Back { v.on_hold(msg(k)) } else { v }
        };
        let upper = self.shift != Shift::Off;
        let chars = |s: &str| -> Vec<View<M>> {
            s.chars()
                .map(|c| {
                    let shown = if upper { c.to_ascii_uppercase() } else { c };
                    key(shown.to_string(), 1.0, KEY, Key::Char(c), regular, 23.0)
                })
                .collect()
        };
        let rows = match self.page {
            Page::Letters => LETTERS,
            Page::Symbols => SYMBOLS,
            Page::More => MORE,
        };
        let row1 = row(chars(rows[0])).spacing(GAP);
        // The second row sits half a key in on each side when it has fewer keys (letters).
        let short = rows[1].chars().count() < 10;
        let mut r2 = chars(rows[1]);
        if short {
            r2.insert(0, spacer().grow(0.5));
            r2.push(spacer().grow(0.5));
        }
        let row2 = row(r2).spacing(GAP);
        let (left_label, left) = match self.page {
            Page::Letters => (
                match self.shift {
                    Shift::Lock => "⇪",
                    _ => "⇧",
                },
                Key::Shift,
            ),
            Page::Symbols => ("=\\<", Key::Page(Page::More)),
            Page::More => ("?123", Key::Page(Page::Symbols)),
        };
        let shift_on = self.page == Page::Letters && self.shift != Shift::Off;
        let shift_look = if shift_on { (Role::OnSurface, Role::Background) } else { FUNCTION };
        let left_key = key(left_label.into(), 1.5, shift_look, left, semibold, 18.0);
        let mut r3 = vec![left_key];
        let mid = chars(rows[2]);
        let pad = (7usize.saturating_sub(mid.len())) as f32 * 0.5;
        if pad > 0.0 {
            r3.push(spacer().grow(pad));
        }
        r3.extend(mid);
        if pad > 0.0 {
            r3.push(spacer().grow(pad));
        }
        r3.push(key("⌫".into(), 1.5, FUNCTION, Key::Back, semibold, 20.0));
        let row3 = row(r3).spacing(GAP);
        let page = match self.page {
            Page::Letters => ("?123", Key::Page(Page::Symbols)),
            _ => ("ABC", Key::Page(Page::Letters)),
        };
        let enter_look = if ready { (Role::Accent, Role::OnAccent) } else { FUNCTION };
        let row4 = row(vec![
            key(page.0.into(), 2.0, FUNCTION, page.1, semibold, word),
            key("space".into(), 5.0, KEY, Key::Space, regular, word),
            key(enter.into(), 2.5, enter_look, Key::Enter, semibold, word),
        ])
        .spacing(GAP);
        column(vec![row1, row2, row3, row4]).spacing(10.0).cross(Cross::Stretch).padding_each(5.0, 6.0, 5.0, 14.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing() {
        let mut k = Keyboard::default();
        let mut t = String::new();
        for key in [Key::Shift, Key::Char('a'), Key::Char('b'), Key::Space, Key::Shift, Key::Shift, Key::Char('c')] {
            k.press(key, &mut t, 63);
        }
        assert_eq!(t, "Ab C", "shift once, then locked");
        k.press(Key::Char('d'), &mut t, 63);
        assert_eq!(t, "Ab CD");
        k.press(Key::Back, &mut t, 63);
        k.press(Key::Page(Page::Symbols), &mut t, 63);
        assert_eq!(k.shift, Shift::Off, "a page change ends shift");
        k.press(Key::Char('!'), &mut t, 63);
        assert_eq!(t, "Ab C!");
        assert!(k.press(Key::Enter, &mut t, 63));
        let mut full = "x".repeat(63);
        k.press(Key::Char('1'), &mut full, 63);
        assert_eq!(full.len(), 63, "no more than max");
        let mut empty = String::new();
        k.press(Key::Back, &mut empty, 63);
        assert!(empty.is_empty());
    }

    #[test]
    fn every_printable_ascii_character_has_a_key() {
        let all: String = LETTERS.iter().chain(&SYMBOLS).chain(&MORE).copied().collect();
        for c in (0x21u8..0x7f).map(char::from) {
            let lower = c.to_ascii_lowercase();
            assert!(all.contains(c) || all.contains(lower), "{c:?} has no key");
        }
    }
}
