//! Vendor edge (D78).
//!
//! The regular expressions of SELinux `file_contexts` (PCRE as libselinux uses it, the whole path matched): literals,
//! `.`, classes (`[a-z]`, `[^/]`), groups (`(…)`, `(?:…)`) with `|`, the counts `? * + {n} {n,} {n,m}` (a lazy or
//! possessive mark after one changes nothing for a whole-path match), the escapes `\d \w \s` (and their capitals)
//! and `\b`, `^` and `$`. Patterns are foreign (files of another partition): parsing returns `None` for anything
//! else, nesting and size are capped, and matching runs the pattern as a state machine (linear in the path, no
//! backtracking: no pattern can make it slow).

/// A set of bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Bytes([u64; 4]);

impl Bytes {
    fn has(&self, b: u8) -> bool {
        self.0.get(usize::from(b >> 6)).is_some_and(|w| w & (1u64 << (b & 63)) != 0)
    }
    fn add(&mut self, b: u8) {
        if let Some(w) = self.0.get_mut(usize::from(b >> 6)) {
            *w |= 1u64 << (b & 63);
        }
    }
    fn add_range(&mut self, a: u8, z: u8) {
        for b in a..=z {
            self.add(b);
        }
    }
    fn add_set(&mut self, o: &Bytes) {
        for (w, x) in self.0.iter_mut().zip(o.0) {
            *w |= x;
        }
    }
    fn invert(mut self) -> Bytes {
        for w in &mut self.0 {
            *w = !*w;
        }
        self
    }
    fn one(b: u8) -> Bytes {
        let mut s = Bytes::default();
        s.add(b);
        s
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Start,
    End,
    Word,
    NotWord,
}

#[derive(Clone, Debug)]
enum Ast {
    Set(Bytes),
    Look(Look),
    Cat(Vec<Ast>),
    Alt(Vec<Ast>),
    Rep(Box<Ast>, u32, Option<u32>),
}

#[derive(Clone, Copy, Debug)]
enum Inst {
    Byte(Bytes),
    Look(Look),
    Split(usize, usize),
    Jmp(usize),
    Match,
}

/// A compiled pattern.
#[derive(Clone, Debug)]
pub struct Re {
    prog: Vec<Inst>,
}

/// Deepest group nesting accepted.
const MAX_DEPTH: usize = 32;
/// Largest count in `{n,m}` accepted.
const MAX_COUNT: u32 = 64;
/// Most instructions a pattern may compile to.
const MAX_PROG: usize = 4096;

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.at).copied()
    }
    fn next(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.at = self.at.checked_add(1)?;
        Some(b)
    }
    fn eat(&mut self, b: u8) -> bool {
        let yes = self.peek() == Some(b);
        if yes {
            self.at = self.at.saturating_add(1);
        }
        yes
    }

    fn alt(&mut self, depth: usize) -> Option<Ast> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut arms = vec![self.cat(depth)?];
        while self.eat(b'|') {
            arms.push(self.cat(depth)?);
        }
        Some(if arms.len() == 1 { arms.pop()? } else { Ast::Alt(arms) })
    }

    fn cat(&mut self, depth: usize) -> Option<Ast> {
        let mut items = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'|' || b == b')' {
                break;
            }
            items.push(self.repeat(depth)?);
        }
        Some(Ast::Cat(items))
    }

    fn repeat(&mut self, depth: usize) -> Option<Ast> {
        let atom = self.atom(depth)?;
        let (min, max) = match self.peek() {
            Some(q @ (b'?' | b'*' | b'+')) => {
                self.at = self.at.checked_add(1)?;
                match q {
                    b'?' => (0, Some(1)),
                    b'*' => (0, None),
                    _ => (1, None),
                }
            }
            Some(b'{') => match self.count() {
                Some(c) => c,
                None => return Some(atom), // not a count: `{` is a literal, read next
            },
            _ => return Some(atom),
        };
        // A lazy or possessive mark: the same set of whole matches.
        if !self.eat(b'?') {
            self.eat(b'+');
        }
        if matches!(atom, Ast::Look(_)) {
            return None;
        }
        Some(Ast::Rep(Box::new(atom), min, max))
    }

    /// `{n}`, `{n,}`, `{n,m}` at the cursor, consumed; None (cursor kept) when it is not one.
    fn count(&mut self) -> Option<(u32, Option<u32>)> {
        let start = self.at;
        let num = |p: &mut Parser| -> Option<u32> {
            let from = p.at;
            let mut n: u32 = 0;
            while let Some(d @ b'0'..=b'9') = p.peek() {
                n = n.checked_mul(10)?.checked_add(u32::from(d.wrapping_sub(b'0')))?;
                p.at = p.at.checked_add(1)?;
            }
            (p.at > from).then_some(n)
        };
        let parsed = (|| {
            if !self.eat(b'{') {
                return None;
            }
            let min = num(self)?;
            let max = if self.eat(b',') { num(self) } else { Some(min) };
            self.eat(b'}').then_some((min, max))
        })();
        match parsed {
            Some((min, max)) if min <= MAX_COUNT && max.is_none_or(|m| m <= MAX_COUNT && m >= min) => Some((min, max)),
            _ => {
                self.at = start;
                None
            }
        }
    }

    fn atom(&mut self, depth: usize) -> Option<Ast> {
        match self.next()? {
            b'(' => {
                if self.eat(b'?') && !self.eat(b':') {
                    return None; // look-arounds, named groups: not used by file_contexts
                }
                let inner = self.alt(depth.checked_add(1)?)?;
                self.eat(b')').then_some(inner)
            }
            b'[' => self.class().map(Ast::Set),
            b'.' => Some(Ast::Set(Bytes::one(b'\n').invert())),
            b'^' => Some(Ast::Look(Look::Start)),
            b'$' => Some(Ast::Look(Look::End)),
            b'\\' => match self.next()? {
                b'b' => Some(Ast::Look(Look::Word)),
                b'B' => Some(Ast::Look(Look::NotWord)),
                e => escape(e).map(Ast::Set),
            },
            b'*' | b'+' | b'?' | b')' => None,
            b => Some(Ast::Set(Bytes::one(b))),
        }
    }

    /// A class after its `[`.
    fn class(&mut self) -> Option<Bytes> {
        let negate = self.eat(b'^');
        let mut set = Bytes::default();
        let mut first = true;
        loop {
            let b = self.next()?;
            if b == b']' && !first {
                break;
            }
            first = false;
            let lo = if b == b'\\' {
                let e = self.next()?;
                let s = escape(e)?;
                if !matches!(e, b'd' | b'D' | b'w' | b'W' | b's' | b'S') {
                    single(&s)
                } else {
                    set.add_set(&s);
                    continue;
                }
            } else {
                Some(b)
            };
            let lo = lo?;
            // A range, unless the `-` is the last thing before `]`.
            if self.peek() == Some(b'-') && self.s.get(self.at.checked_add(1)?) != Some(&b']') {
                self.at = self.at.checked_add(1)?;
                let hi = match self.next()? {
                    b'\\' => single(&escape(self.next()?)?)?,
                    h => h,
                };
                if hi < lo {
                    return None;
                }
                set.add_range(lo, hi);
            } else {
                set.add(lo);
            }
        }
        Some(if negate { set.invert() } else { set })
    }
}

/// The one byte a set holds, if it holds one.
fn single(s: &Bytes) -> Option<u8> {
    let mut found = None;
    for b in 0..=255u8 {
        if s.has(b) {
            if found.is_some() {
                return None;
            }
            found = Some(b);
        }
    }
    found
}

/// What `\e` stands for (not `\b`).
fn escape(e: u8) -> Option<Bytes> {
    let mut s = Bytes::default();
    match e {
        b'd' | b'D' => s.add_range(b'0', b'9'),
        b'w' | b'W' => {
            s.add_range(b'a', b'z');
            s.add_range(b'A', b'Z');
            s.add_range(b'0', b'9');
            s.add(b'_');
        }
        b's' | b'S' => {
            for b in [b' ', b'\t', b'\n', b'\r', 0x0b, 0x0c] {
                s.add(b);
            }
        }
        b'n' => s.add(b'\n'),
        b't' => s.add(b'\t'),
        b'r' => s.add(b'\r'),
        e if e.is_ascii_alphanumeric() => return None,
        e => s.add(e),
    }
    Some(if e.is_ascii_uppercase() { s.invert() } else { s })
}

struct Compiler {
    prog: Vec<Inst>,
}

impl Compiler {
    fn push(&mut self, i: Inst) -> Option<usize> {
        if self.prog.len() >= MAX_PROG {
            return None;
        }
        self.prog.push(i);
        Some(self.prog.len().saturating_sub(1))
    }
    fn patch(&mut self, at: usize, i: Inst) {
        if let Some(slot) = self.prog.get_mut(at) {
            *slot = i;
        }
    }

    fn emit(&mut self, a: &Ast) -> Option<()> {
        match a {
            Ast::Set(s) => {
                self.push(Inst::Byte(*s))?;
            }
            Ast::Look(l) => {
                self.push(Inst::Look(*l))?;
            }
            Ast::Cat(items) => {
                for i in items {
                    self.emit(i)?;
                }
            }
            Ast::Alt(arms) => {
                let mut jumps = Vec::new();
                let last = arms.len().checked_sub(1)?;
                for (n, arm) in arms.iter().enumerate() {
                    if n < last {
                        let split = self.push(Inst::Jmp(0))?;
                        self.emit(arm)?;
                        jumps.push(self.push(Inst::Jmp(0))?);
                        let next = self.prog.len();
                        self.patch(split, Inst::Split(split.checked_add(1)?, next));
                    } else {
                        self.emit(arm)?;
                    }
                }
                let end = self.prog.len();
                for j in jumps {
                    self.patch(j, Inst::Jmp(end));
                }
            }
            Ast::Rep(x, min, max) => {
                for _ in 0..*min {
                    self.emit(x)?;
                }
                match max {
                    None => {
                        // x*: L: split(body, out); body; jmp L
                        let split = self.push(Inst::Jmp(0))?;
                        self.emit(x)?;
                        self.push(Inst::Jmp(split))?;
                        let out = self.prog.len();
                        self.patch(split, Inst::Split(split.checked_add(1)?, out));
                    }
                    Some(max) => {
                        // Up to max - min more, each optional.
                        let mut splits = Vec::new();
                        for _ in *min..*max {
                            splits.push(self.push(Inst::Jmp(0))?);
                            self.emit(x)?;
                        }
                        let out = self.prog.len();
                        for s in splits {
                            self.patch(s, Inst::Split(s.checked_add(1)?, out));
                        }
                    }
                }
            }
        }
        Some(())
    }
}

impl Re {
    /// The pattern compiled, or None when it uses what file_contexts do not (or is too big).
    pub fn new(pattern: &str) -> Option<Re> {
        let mut p = Parser { s: pattern.as_bytes(), at: 0 };
        let ast = p.alt(0)?;
        if p.at != p.s.len() {
            return None; // an unmatched `)`
        }
        let mut c = Compiler { prog: Vec::new() };
        c.emit(&ast)?;
        c.push(Inst::Match)?;
        Some(Re { prog: c.prog })
    }

    /// Whether the whole of `s` matches.
    pub fn matches(&self, s: &[u8]) -> bool {
        let n = self.prog.len();
        let mut cur: Vec<usize> = Vec::with_capacity(n);
        let mut next: Vec<usize> = Vec::with_capacity(n);
        let mut seen = vec![usize::MAX; n];
        let mut stack = Vec::with_capacity(n);
        self.add(&mut cur, &mut seen, &mut stack, 0, s, 0);
        for (pos, &b) in s.iter().enumerate() {
            next.clear();
            let after = pos.saturating_add(1);
            for &pc in &cur {
                if let Some(Inst::Byte(set)) = self.prog.get(pc)
                    && set.has(b)
                {
                    self.add(&mut next, &mut seen, &mut stack, pc.saturating_add(1), s, after);
                }
            }
            std::mem::swap(&mut cur, &mut next);
            if cur.is_empty() {
                return false;
            }
        }
        cur.iter().any(|&pc| matches!(self.prog.get(pc), Some(Inst::Match)))
    }

    /// Adds `pc` and what it reaches without reading a byte, at position `pos` (marked in `seen` by `pos`).
    fn add(&self, list: &mut Vec<usize>, seen: &mut [usize], stack: &mut Vec<usize>, pc: usize, s: &[u8], pos: usize) {
        stack.clear();
        stack.push(pc);
        while let Some(pc) = stack.pop() {
            let Some(mark) = seen.get_mut(pc) else { continue };
            if *mark == pos {
                continue;
            }
            *mark = pos;
            match self.prog.get(pc) {
                Some(Inst::Jmp(t)) => stack.push(*t),
                Some(Inst::Split(a, b)) => {
                    stack.push(*b);
                    stack.push(*a);
                }
                Some(Inst::Look(l)) => {
                    if look(*l, s, pos) {
                        stack.push(pc.saturating_add(1));
                    }
                }
                Some(Inst::Byte(_) | Inst::Match) => list.push(pc),
                None => {}
            }
        }
    }
}

fn look(l: Look, s: &[u8], pos: usize) -> bool {
    let word = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
    let before = word(pos.checked_sub(1).and_then(|p| s.get(p)));
    let after = word(s.get(pos));
    match l {
        Look::Start => pos == 0,
        Look::End => pos == s.len(),
        Look::Word => before != after,
        Look::NotWord => before == after,
    }
}

/// Whether `pattern` has regular-expression characters (libselinux's test: a pattern without is compared as text).
pub fn is_plain(pattern: &str) -> bool {
    !pattern.bytes().any(|b| matches!(b, b'.' | b'^' | b'$' | b'?' | b'*' | b'+' | b'|' | b'[' | b'(' | b'{' | b'\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(p: &str, s: &str) -> bool {
        Re::new(p).unwrap_or_else(|| panic!("{p} compiles")).matches(s.as_bytes())
    }

    #[test]
    fn what_file_contexts_use() {
        let p = r"/(system\/vendor|vendor)/bin/wmt_launcher";
        assert!(m(p, "/vendor/bin/wmt_launcher"));
        assert!(m(p, "/system/vendor/bin/wmt_launcher"));
        assert!(!m(p, "/vendor/bin/wmt_launcher2"), "the whole path");
        assert!(!m(p, "/odm/bin/wmt_launcher"));
        assert!(m(r"/data/vendor/wifi(/.*)?", "/data/vendor/wifi"));
        assert!(m(r"/data/vendor/wifi(/.*)?", "/data/vendor/wifi/a/b"));
        assert!(!m(r"/data/vendor/wifi(/.*)?", "/data/vendor/wifix"));
        assert!(m(r"/(vendor|system/vendor)/apex(/[^/]+){0,2}", "/vendor/apex/a/b"));
        assert!(!m(r"/(vendor|system/vendor)/apex(/[^/]+){0,2}", "/vendor/apex/a/b/c"));
        assert!(m(
            r"/vendor/bin/hw/android\.hardware\.wifi@1\.0-service",
            "/vendor/bin/hw/android.hardware.wifi@1.0-service"
        ));
        assert!(!m(
            r"/vendor/bin/hw/android\.hardware\.wifi@1\.0-service",
            "/vendor/bin/hw/androidXhardware.wifi@1.0-service"
        ));
        let mtk = r"/dev/block/platform/mtk-\b(msdc|ufs)\b\.0/[0-9]+\.\b(msdc0|ufs0)\b/by-name/frp";
        assert!(m(mtk, "/dev/block/platform/mtk-msdc.0/11230000.msdc0/by-name/frp"));
        assert!(!m(mtk, "/dev/block/platform/mtk-msdc.0/x.msdc0/by-name/frp"));
        assert!(m(r"/dev/tty[0-9]*", "/dev/tty"));
        assert!(m(r"/dev/ttyS\d+", "/dev/ttyS12"));
        assert!(m(r"a[]b]c", "a]c"));
        assert!(m(r"a[x-]c", "a-c"));
        assert!(m(r"a{2}", "aa") && !m(r"a{2}", "a"));
        assert!(m(r"a{1,}", "aaaa"));
        assert!(m(r"x{y", "x{y"), "a brace that is not a count is a literal");
        assert!(m(r"a+?b", "aab"));
        assert!(m(r"^/a$", "/a"));
    }

    #[test]
    fn broken_or_unsupported_patterns() {
        for p in [r"(", r"a)", r"[a", r"*a", r"a\q", r"(?=a)", r"[z-a]", r"\", r"a**", r"^*"] {
            assert!(Re::new(p).is_none(), "{p}");
        }
        assert!(Re::new(&"(".repeat(100)).is_none(), "nesting is capped");
        assert!(Re::new(&"(a{64}){64}".repeat(4)).is_none(), "size is capped");
        // Patterns that would make a backtracking matcher slow are linear here.
        let slow = Re::new("(a*)*b").unwrap();
        assert!(!slow.matches("a".repeat(10_000).as_bytes()));
    }

    #[test]
    fn plain_patterns() {
        assert!(is_plain("/vendor/bin/fuelgauged"));
        assert!(!is_plain(r"/vendor/bin/a\.b"));
    }
}
