//! The calculator's arithmetic: what each key does to the display, as a pocket calculator does it (one operation
//! waiting at a time, `=` repeats the last one).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Digit(u8),
    Point,
    Clear,
    Sign,
    Percent,
    Op(Op),
    Equals,
}

/// Most digits typed into one number.
const MAX_DIGITS: usize = 9;

#[derive(Debug, Default)]
pub struct Calc {
    /// What the display shows.
    entry: String,
    /// The number before the waiting operation.
    acc: Option<f64>,
    op: Option<Op>,
    /// The next digit starts a new number (after an operation or `=`).
    fresh: bool,
    /// `=` again repeats this: the operation and its right-hand number.
    last: Option<(Op, f64)>,
    error: bool,
}

fn apply(op: Op, a: f64, b: f64) -> Option<f64> {
    let r = match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul => a * b,
        Op::Div if b == 0.0 => return None,
        Op::Div => a / b,
    };
    r.is_finite().then_some(r)
}

/// A number as the display shows it: at most nine significant digits, no trailing zeros, exponent past that.
pub fn show(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if !(1e-6..1e9).contains(&a) {
        let s = format!("{v:.8e}");
        // 1.50000e10 → 1.5e10
        return match s.split_once('e') {
            Some((m, e)) => format!("{}e{e}", m.trim_end_matches('0').trim_end_matches('.')),
            None => s,
        };
    }
    let int_digits = (a.log10().floor() as i32 + 1).max(1) as usize;
    let decimals = MAX_DIGITS.saturating_sub(int_digits);
    let s = format!("{v:.decimals$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if s == "-0" { "0".into() } else { s }
}

impl Calc {
    pub fn new() -> Calc {
        Calc { entry: "0".into(), ..Default::default() }
    }

    pub fn display(&self) -> &str {
        if self.error { "Error" } else { &self.entry }
    }

    /// The operation waiting for its second number (its key is lit).
    pub fn waiting(&self) -> Option<Op> {
        self.op.filter(|_| self.fresh)
    }

    /// The clear key says AC when there is nothing typed to clear, else C.
    pub fn all_clear(&self) -> bool {
        self.entry == "0" || self.fresh
    }

    fn value(&self) -> f64 {
        self.entry.parse().unwrap_or(0.0)
    }

    fn set(&mut self, v: Option<f64>) {
        match v {
            Some(v) => self.entry = show(v),
            None => {
                *self = Calc::new();
                self.error = true;
            }
        }
    }

    pub fn press(&mut self, k: Key) {
        if self.error && k != Key::Clear {
            *self = Calc::new();
        }
        match k {
            Key::Digit(d) => {
                if self.fresh {
                    self.entry = "0".into();
                    self.fresh = false;
                }
                let digits = self.entry.chars().filter(char::is_ascii_digit).count();
                if digits >= MAX_DIGITS {
                    return;
                }
                let c = char::from(b'0' + d.min(9));
                if self.entry == "0" {
                    self.entry = c.to_string();
                } else if self.entry == "-0" {
                    self.entry = format!("-{c}");
                } else {
                    self.entry.push(c);
                }
            }
            Key::Point => {
                if self.fresh {
                    self.entry = "0".into();
                    self.fresh = false;
                }
                if !self.entry.contains('.') {
                    self.entry.push('.');
                }
            }
            Key::Clear => {
                if self.all_clear() || self.error {
                    *self = Calc::new();
                } else {
                    self.entry = "0".into();
                }
            }
            Key::Sign => {
                if self.fresh {
                    self.entry = show(-self.value());
                    self.fresh = false;
                    // The sign of a result becomes a new number to work on.
                } else if let Some(rest) = self.entry.strip_prefix('-') {
                    self.entry = rest.to_string();
                } else {
                    self.entry.insert(0, '-');
                }
            }
            Key::Percent => {
                // Of the number before a + or -, else a hundredth.
                let v = self.value();
                let p = match (self.acc, self.op) {
                    (Some(a), Some(Op::Add | Op::Sub)) => a * v / 100.0,
                    _ => v / 100.0,
                };
                self.set(Some(p));
            }
            Key::Op(op) => {
                if let (Some(a), Some(prev), false) = (self.acc, self.op, self.fresh) {
                    let r = apply(prev, a, self.value());
                    self.set(r);
                    if self.error {
                        return;
                    }
                }
                self.acc = Some(self.value());
                self.op = Some(op);
                self.fresh = true;
                self.last = None;
            }
            Key::Equals => {
                let (op, a, b) = match (self.acc, self.op, self.last) {
                    (Some(a), Some(op), _) => (op, a, if self.fresh { a } else { self.value() }),
                    (None, None, Some((op, b))) => (op, self.value(), b),
                    _ => return,
                };
                let r = apply(op, a, b);
                self.set(r);
                if !self.error {
                    self.last = Some((op, b));
                    self.acc = None;
                    self.op = None;
                    self.fresh = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(keys: &str) -> String {
        let mut c = Calc::new();
        for k in keys.split(' ') {
            let k = match k {
                "." => Key::Point,
                "C" => Key::Clear,
                "±" => Key::Sign,
                "%" => Key::Percent,
                "+" => Key::Op(Op::Add),
                "-" => Key::Op(Op::Sub),
                "*" => Key::Op(Op::Mul),
                "/" => Key::Op(Op::Div),
                "=" => Key::Equals,
                d => Key::Digit(d.parse().unwrap()),
            };
            c.press(k);
        }
        c.display().to_string()
    }

    #[test]
    fn sums() {
        assert_eq!(run("1 2 + 3 0 ="), "42");
        assert_eq!(run("1 + 2 * 3 ="), "9", "one operation at a time, left to right");
        assert_eq!(run("2 + 3 = ="), "8", "= repeats the last operation");
        assert_eq!(run("5 * ="), "25", "= with no second number uses the first");
        assert_eq!(run("1 0 / 4 ="), "2.5");
        assert_eq!(run("1 / 3 ="), "0.33333333");
        assert_eq!(run(". 1 + . 2 ="), "0.3", "no binary-float tail on screen");
        assert_eq!(run("7 - 1 0 ="), "-3");
    }

    #[test]
    fn keys_that_edit() {
        assert_eq!(run("1 2 C"), "0");
        assert_eq!(run("5 ±"), "-5");
        assert_eq!(run("5 ± ±"), "5");
        assert_eq!(run("5 0 %"), "0.5");
        assert_eq!(run("2 0 0 + 1 0 % ="), "220", "a percent of the first number");
        assert_eq!(run("1 . 5 . 5"), "1.55", "one point");
        assert_eq!(run("1 2 3 4 5 6 7 8 9 1 2"), "123456789", "nine digits at most");
    }

    #[test]
    fn errors_and_big_numbers() {
        assert_eq!(run("1 / 0 ="), "Error");
        assert_eq!(run("1 / 0 = 4"), "4", "a digit after an error starts again");
        assert_eq!(run("9 9 9 9 9 9 9 9 9 * ="), "9.99999998e17");
        assert_eq!(show(1e-9), "1e-9");
        assert_eq!(show(-0.0), "0");
    }
}
