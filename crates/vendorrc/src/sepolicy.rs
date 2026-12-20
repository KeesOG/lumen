//! Vendor edge (D78).
//!
//! Who may set which property, read from the SELinux policy the partitions ship, without running SELinux (D82).
//! Android merges the platform's policy, its mapping for the vendor's policy version and the vendor's (and odm's)
//! policy in CIL; Lumen reads the same files for three things: the type of each program file (`file_contexts`),
//! which domain init's start of a program enters (`typetransition`), and which property types a domain may set
//! (`allow … (property_service (set))`, through attributes); `property_contexts` gives a property name's type and
//! the kind of value it takes. Every file is foreign (another partition): parsing never panics, bad lines are
//! counted and skipped, and nothing is sized by them before it is read.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::pathre::{self, Re};

/// The domain Android's init runs in: the source of the transitions of the programs it starts.
pub const INIT_DOMAIN: &str = "init";

/// Deepest list nesting read in a CIL statement.
const MAX_NEST: usize = 16;
/// Deepest attribute-in-attribute chain followed.
const MAX_ATTR_DEPTH: usize = 32;

/// An attribute's member expression (CIL `typeattributeset`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Expr {
    Name(String),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Xor(Vec<Expr>),
    Not(Box<Expr>),
    All,
}

/// What the policy says about property sets and programs' domains.
#[derive(Debug, Default)]
pub struct Policy {
    types: HashSet<String>,
    attrs: HashMap<String, Vec<Expr>>,
    aliases: HashMap<String, String>,
    /// `allow source target (property_service (set …)))`.
    sets: Vec<(String, String)>,
    /// `typetransition source target process domain`.
    transitions: Vec<(String, String, String)>,
    /// `allow source target (file (… write …))`: who may write files of which type.
    writes: Vec<(String, String)>,
    /// `allow source target (chr_file (… write …))`: who may write device nodes of which type.
    node_writes: Vec<(String, String)>,
    /// `allow source self (capability (…))` and `capability2`: the capabilities a domain may use, as a mask.
    caps: Vec<(String, u64)>,
    /// `typepermissive`: domains the policy does not hold to its rules.
    permissive: Vec<String>,
    /// `genfscon <filesystem> <path> (… type …)`: the label of a kernel filesystem's path and all under it.
    genfs: Vec<(String, String, String)>,
    /// Statements that could not be read.
    pub bad: usize,
}

/// A CIL s-expression.
#[derive(Debug, PartialEq, Eq)]
enum Sx<'a> {
    Atom(&'a str),
    List(Vec<Sx<'a>>),
}

impl<'a> Sx<'a> {
    fn atom(&self) -> Option<&'a str> {
        match self {
            Sx::Atom(a) => Some(a),
            Sx::List(_) => None,
        }
    }
    fn list(&self) -> Option<&[Sx<'a>]> {
        match self {
            Sx::List(l) => Some(l),
            Sx::Atom(_) => None,
        }
    }
}

/// Reads CIL text one top-level statement at a time.
struct Cil<'a> {
    s: &'a str,
    at: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Tok<'a> {
    Open,
    Close,
    Atom(&'a str),
}

impl<'a> Cil<'a> {
    fn tok(&mut self) -> Option<Tok<'a>> {
        let b = self.s.as_bytes();
        loop {
            let c = *b.get(self.at)?;
            if c.is_ascii_whitespace() {
                self.at = self.at.saturating_add(1);
            } else if c == b';' {
                self.at =
                    b.get(self.at..)?.iter().position(|&c| c == b'\n').map_or(b.len(), |n| self.at.saturating_add(n));
            } else {
                break;
            }
        }
        let start = self.at;
        let c = *b.get(start)?;
        self.at = self.at.saturating_add(1);
        match c {
            b'(' => Some(Tok::Open),
            b')' => Some(Tok::Close),
            b'"' => {
                let len = b.get(self.at..)?.iter().position(|&c| c == b'"')?;
                let end = self.at.checked_add(len)?;
                self.at = end.checked_add(1)?;
                Some(Tok::Atom(self.s.get(start.checked_add(1)?..end)?))
            }
            _ => {
                let len = b
                    .get(self.at..)?
                    .iter()
                    .position(|&c| c.is_ascii_whitespace() || matches!(c, b'(' | b')' | b';' | b'"'))
                    .unwrap_or(b.len().saturating_sub(self.at));
                self.at = self.at.saturating_add(len);
                Some(Tok::Atom(self.s.get(start..self.at)?))
            }
        }
    }

    /// Skips to the `)` that closes a list whose `(` was read.
    fn skip(&mut self) -> Option<()> {
        let mut depth = 1usize;
        while depth > 0 {
            match self.tok()? {
                Tok::Open => depth = depth.checked_add(1)?,
                Tok::Close => depth = depth.saturating_sub(1),
                Tok::Atom(_) => {}
            }
        }
        Some(())
    }

    /// The rest of a list whose `(` was read.
    fn rest(&mut self, depth: usize) -> Option<Vec<Sx<'a>>> {
        if depth > MAX_NEST {
            return None;
        }
        let mut items = Vec::new();
        loop {
            match self.tok()? {
                Tok::Close => return Some(items),
                Tok::Open => items.push(Sx::List(self.rest(depth.checked_add(1)?)?)),
                Tok::Atom(a) => items.push(Sx::Atom(a)),
            }
        }
    }
}

/// The statements read; the rest are skipped unparsed.
const KEPT: &[&str] = &[
    "type",
    "typepermissive",
    "typeattribute",
    "typeattributeset",
    "typealias",
    "typealiasactual",
    "allow",
    "typetransition",
    "genfscon",
];

fn expr(sx: &Sx, depth: usize) -> Option<Expr> {
    if depth > MAX_NEST {
        return None;
    }
    match sx {
        Sx::Atom(a) => Some(Expr::Name((*a).to_string())),
        Sx::List(l) => {
            let args = |from: usize| -> Option<Vec<Expr>> {
                l.get(from..)?.iter().map(|x| expr(x, depth.saturating_add(1))).collect()
            };
            match l.first().and_then(Sx::atom) {
                Some("and") => Some(Expr::And(args(1)?)),
                Some("or") => Some(Expr::Or(args(1)?)),
                Some("xor") => Some(Expr::Xor(args(1)?)),
                Some("not") => match l.get(1..)? {
                    [x] => Some(Expr::Not(Box::new(expr(x, depth.saturating_add(1))?))),
                    _ => None,
                },
                Some("all") if l.len() == 1 => Some(Expr::All),
                // A plain list: its members.
                _ => Some(Expr::Or(args(0)?)),
            }
        }
    }
}

impl Policy {
    /// Adds one CIL file's statements.
    pub fn read(&mut self, text: &str) {
        let mut c = Cil { s: text, at: 0 };
        while let Some(t) = c.tok() {
            if t != Tok::Open {
                self.bad = self.bad.saturating_add(1);
                continue;
            }
            let head = match c.tok() {
                Some(Tok::Atom(h)) => h,
                Some(Tok::Close) => continue,
                Some(Tok::Open) => {
                    self.bad = self.bad.saturating_add(1);
                    if c.skip().and_then(|()| c.skip()).is_none() {
                        return;
                    }
                    continue;
                }
                None => return,
            };
            if !KEPT.contains(&head) {
                if c.skip().is_none() {
                    self.bad = self.bad.saturating_add(1);
                    return;
                }
                continue;
            }
            match c.rest(1) {
                Some(args) => {
                    if self.statement(head, &args).is_none() {
                        self.bad = self.bad.saturating_add(1);
                    }
                }
                None => {
                    self.bad = self.bad.saturating_add(1);
                    return;
                }
            }
        }
    }

    fn statement(&mut self, head: &str, a: &[Sx]) -> Option<()> {
        let name = |i: usize| a.get(i).and_then(Sx::atom).map(str::to_string);
        match head {
            "type" => {
                self.types.insert(name(0)?);
            }
            "typepermissive" => {
                self.permissive.push(name(0)?);
            }
            "typeattribute" => {
                self.attrs.entry(name(0)?).or_default();
            }
            "typeattributeset" => {
                let e = expr(a.get(1)?, 0)?;
                self.attrs.entry(name(0)?).or_default().push(e);
            }
            "typealias" => {
                name(0)?;
            }
            "typealiasactual" => {
                self.aliases.insert(name(0)?, name(1)?);
            }
            "allow" => {
                // (allow source target (class (perms…))), or a class-permission name: only property sets kept.
                let cp = a.get(2)?.list()?;
                let class = cp.first().and_then(Sx::atom);
                let has =
                    |perm: &str| cp.get(1).and_then(Sx::list).is_some_and(|l| l.iter().any(|p| p.atom() == Some(perm)));
                if class == Some("property_service") && has("set") {
                    self.sets.push((name(0)?, name(1)?));
                } else if class == Some("file") && has("write") {
                    self.writes.push((name(0)?, name(1)?));
                } else if class == Some("chr_file") && has("write") {
                    self.node_writes.push((name(0)?, name(1)?));
                } else if matches!(class, Some("capability" | "capability2")) {
                    let (source, target) = (name(0)?, name(1)?);
                    if target == "self" || target == source {
                        let perms = cp.get(1).and_then(Sx::list).unwrap_or(&[]);
                        let mask = perms
                            .iter()
                            .filter_map(|p| p.atom().and_then(crate::capability))
                            .filter_map(|n| 1u64.checked_shl(n))
                            .fold(0, |m, b| m | b);
                        self.caps.push((source, mask));
                    }
                }
            }
            "genfscon" => {
                // (genfscon sysfs /devices/virtual/thermal (u object_r sysfs_therm ((s0) (s0))))
                let ty = a.get(2)?.list()?.get(2)?.atom()?.to_string();
                self.genfs.push((name(0)?, name(1)?, ty));
            }
            "typetransition" => {
                // The named-file form has five arguments; programs' transitions have four, class `process`.
                if a.len() == 4 && a.get(2)?.atom()? == "process" {
                    self.transitions.push((name(0)?, name(1)?, name(3)?));
                }
            }
            _ => {}
        }
        Some(())
    }

    fn resolve<'a>(&'a self, n: &'a str) -> &'a str {
        self.aliases.get(n).map_or(n, String::as_str)
    }

    /// Whether type `t` is `n` or a member of attribute `n`.
    fn is(&self, t: &str, n: &str, depth: usize) -> bool {
        let n = self.resolve(n);
        if t == n {
            return true;
        }
        if depth > MAX_ATTR_DEPTH {
            return false;
        }
        self.attrs.get(n).is_some_and(|es| es.iter().any(|e| self.member(t, e, depth.saturating_add(1))))
    }

    fn member(&self, t: &str, e: &Expr, depth: usize) -> bool {
        match e {
            Expr::Name(n) => self.is(t, n, depth),
            Expr::Or(v) => v.iter().any(|e| self.member(t, e, depth)),
            Expr::And(v) => !v.is_empty() && v.iter().all(|e| self.member(t, e, depth)),
            Expr::Xor(v) => v.iter().filter(|e| self.member(t, e, depth)).count() % 2 == 1,
            Expr::Not(e) => self.types.contains(t) && !self.member(t, e, depth),
            Expr::All => self.types.contains(t),
        }
    }

    /// Whether `domain` may set properties of type `prop`.
    pub fn may_set(&self, domain: &str, prop: &str) -> bool {
        let (domain, prop) = (self.resolve(domain), self.resolve(prop));
        self.sets.iter().any(|(s, t)| self.is(prop, t, 0) && self.is(domain, s, 0))
    }

    /// The domain a program of type `exec` runs in when `from` starts it, if the policy moves it to one.
    pub fn transition(&self, from: &str, exec: &str) -> Option<&str> {
        let (from, exec) = (self.resolve(from), self.resolve(exec));
        self.transitions
            .iter()
            .find(|(s, t, _)| self.is(exec, t, 0) && self.is(from, s, 0))
            .map(|(_, _, d)| self.resolve(d))
    }

    /// Whether `domain` may write files of type `ty`.
    pub fn may_write(&self, domain: &str, ty: &str) -> bool {
        let (domain, ty) = (self.resolve(domain), self.resolve(ty));
        self.writes.iter().any(|(s, t)| self.is(ty, t, 0) && self.is(domain, s, 0))
    }

    /// The capabilities the policy lets `domain` use (its own rules and those of the attributes it is in).
    /// None: the policy does not hold this domain to its rules.
    pub fn capabilities(&self, domain: &str) -> Option<u64> {
        let domain = self.resolve(domain);
        if self.permissive.iter().any(|p| self.resolve(p) == domain) {
            return None;
        }
        Some(self.caps.iter().filter(|(s, _)| self.is(domain, s, 0)).fold(0, |m, (_, c)| m | c))
    }

    /// Whether `domain` may write device nodes of type `ty`.
    pub fn may_write_node(&self, domain: &str, ty: &str) -> bool {
        let (domain, ty) = (self.resolve(domain), self.resolve(ty));
        self.node_writes.iter().any(|(s, t)| self.is(ty, t, 0) && self.is(domain, s, 0))
    }

    /// Whether `domain` is a member of attribute `attr`.
    pub fn is_a(&self, domain: &str, attr: &str) -> bool {
        self.is(self.resolve(domain), attr, 0)
    }

    /// The types the policy gives to `dir` of kernel filesystem `fs` or to something under it (never one
    /// given to a directory above it: that is not this directory's own).
    pub fn types_under(&self, fs: &str, dir: &str) -> Vec<&str> {
        let dir = dir.trim_end_matches('/');
        let mut out: Vec<&str> = self
            .genfs
            .iter()
            .filter(|(f, p, _)| f == fs && p.strip_prefix(dir).is_some_and(|r| r.is_empty() || r.starts_with('/')))
            .map(|(_, _, t)| self.resolve(t))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The type the policy gives `path` of kernel filesystem `fs`: that of the longest labelled path it lies
    /// under, as the kernel picks it. The label of the filesystem's root is everything's and so nothing's own:
    /// it is not given.
    pub fn label_of(&self, fs: &str, path: &str) -> Option<&str> {
        self.genfs
            .iter()
            .filter(|(f, p, _)| f == fs && !p.trim_end_matches('/').is_empty())
            .filter(|(_, p, _)| {
                path.strip_prefix(p.trim_end_matches('/')).is_some_and(|r| r.is_empty() || r.starts_with('/'))
            })
            .max_by_key(|(_, p, _)| p.len())
            .map(|(_, _, t)| self.resolve(t))
    }

    /// Property-set rules read (for the boot log).
    pub fn rules(&self) -> usize {
        self.sets.len()
    }
}

/// The type of an SELinux context `user:role:type:level` (`u:object_r:vendor_file:s0`).
pub fn context_type(ctx: &str) -> Option<&str> {
    let mut parts = ctx.split(':');
    let (_user, _role, ty) = (parts.next()?, parts.next()?, parts.next()?);
    (!ty.is_empty()).then_some(ty)
}

/// The labels of files (`file_contexts`), for programs.
#[derive(Debug, Default)]
pub struct Files {
    /// (pattern, type) in the order read; plain patterns compared as text.
    entries: Vec<(Pattern, String)>,
    pub bad: usize,
}

#[derive(Debug)]
enum Pattern {
    Plain(String),
    Re(Re),
}

impl Files {
    /// Adds one `file_contexts` file: `pattern [file kind] context` per line.
    pub fn read(&mut self, text: &str) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let w: Vec<&str> = line.split_whitespace().collect();
            let (pat, ctx) = match w.as_slice() {
                [p, c] => (*p, *c),
                // Only regular files' entries (`--`) can label a program.
                [p, kind, c] if *kind == "--" => (*p, *c),
                [_, _, _] => continue,
                _ => {
                    self.bad = self.bad.saturating_add(1);
                    continue;
                }
            };
            // `<<none>>` means "never labelled": no type.
            let Some(ty) = context_type(ctx) else {
                if ctx != "<<none>>" {
                    self.bad = self.bad.saturating_add(1);
                }
                continue;
            };
            let pattern = if pathre::is_plain(pat) {
                Pattern::Plain(pat.to_string())
            } else {
                match Re::new(pat) {
                    Some(r) => Pattern::Re(r),
                    None => {
                        self.bad = self.bad.saturating_add(1);
                        continue;
                    }
                }
            };
            self.entries.push((pattern, ty.to_string()));
        }
    }

    /// The type of the file at `path`, as libselinux picks it: a plain entry before any pattern, the last read
    /// first.
    pub fn label(&self, path: &str) -> Option<&str> {
        let plain = self.entries.iter().rev().find(|(p, _)| matches!(p, Pattern::Plain(s) if s == path));
        let found = plain.or_else(|| {
            self.entries.iter().rev().find(|(p, _)| matches!(p, Pattern::Re(r) if r.matches(path.as_bytes())))
        });
        found.map(|(_, t)| t.as_str())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The kind of value a property takes (`property_contexts`' fourth field on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Bool,
    Int,
    Uint,
    Double,
    Size,
    Enum(Vec<String>),
}

impl Kind {
    fn parse(w: &[&str]) -> Option<Kind> {
        Some(match w {
            [] | ["string"] => Kind::Text,
            ["bool"] => Kind::Bool,
            ["int"] => Kind::Int,
            ["uint"] => Kind::Uint,
            ["double"] => Kind::Double,
            ["size"] => Kind::Size,
            ["enum", v @ ..] if !v.is_empty() => Kind::Enum(v.iter().map(|s| s.to_string()).collect()),
            _ => return None,
        })
    }

    /// Whether `v` is a value of this kind (Android init's check; an empty value always is: it clears).
    pub fn takes(&self, v: &str) -> bool {
        if v.is_empty() {
            return true;
        }
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        match self {
            Kind::Text => true,
            Kind::Bool => matches!(v, "true" | "false" | "1" | "0"),
            Kind::Int => v.parse::<i64>().is_ok(),
            Kind::Uint => digits(v) && v.parse::<u64>().is_ok(),
            Kind::Double => v.parse::<f64>().is_ok(),
            Kind::Size => {
                let n = v.strip_suffix(['g', 'k', 'm']).unwrap_or(v);
                digits(n)
            }
            Kind::Enum(vs) => vs.iter().any(|x| x == v),
        }
    }
}

/// Property names to types (`property_contexts`).
#[derive(Debug, Default)]
pub struct Props {
    exact: HashMap<String, (String, Kind)>,
    /// Prefixes, longest first once read.
    prefix: Vec<(String, String, Kind)>,
    pub bad: usize,
}

impl Props {
    /// Adds one `property_contexts` file: `name context [exact|prefix] [kind …]` per line. A name read before keeps
    /// its first entry (the platform's before the vendor's).
    pub fn read(&mut self, text: &str) {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let w: Vec<&str> = line.split_whitespace().collect();
            let (Some(name), Some(ty)) = (w.first(), w.get(1).and_then(|c| context_type(c))) else {
                self.bad = self.bad.saturating_add(1);
                continue;
            };
            let (exact, rest) = match w.get(2..).unwrap_or_default() {
                ["exact", r @ ..] => (true, r),
                ["prefix", r @ ..] => (false, r),
                r => (false, r),
            };
            let Some(kind) = Kind::parse(rest) else {
                self.bad = self.bad.saturating_add(1);
                continue;
            };
            if exact {
                self.exact.entry((*name).to_string()).or_insert((ty.to_string(), kind));
            } else if !self.prefix.iter().any(|(p, _, _)| p == name) {
                self.prefix.push(((*name).to_string(), ty.to_string(), kind));
            }
        }
        self.prefix.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    }

    /// The type and value kind of property `name`: its exact entry, else the longest prefix (`*` matches all).
    pub fn of(&self, name: &str) -> Option<(&str, &Kind)> {
        if let Some((t, k)) = self.exact.get(name) {
            return Some((t, k));
        }
        self.prefix.iter().find(|(p, _, _)| p == "*" || name.starts_with(p.as_str())).map(|(_, t, k)| (t.as_str(), k))
    }

    pub fn len(&self) -> usize {
        self.exact.len().saturating_add(self.prefix.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Why a set is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The domain may not set the property (or no context names it).
    Permission(String),
    /// The value is not of the property's kind.
    Value(String),
}

/// The service classes Android starts in a normal boot (not `charger`, not a maker's own).
const BOOT_CLASSES: &[&str] = &["core", "early_hal", "hal", "main", "late_start"];
/// The labels of Android's shells and tool boxes: a service that runs one is a script, not a driver's half
/// (and is not run at all, D63).
const SHELLS: &[&str] = &["vendor_shell_exec", "shell_exec", "vendor_toolbox_exec", "toolbox_exec"];
/// The attribute Android's policy gives every domain that serves a HAL.
const HAL_SERVERS: &str = "halserverdomain";

/// The three, read from the partitions.
#[derive(Debug, Default)]
pub struct Rules {
    pub policy: Policy,
    pub files: Files,
    pub props: Props,
    /// Files that were expected and not read (absent or not text).
    pub missing: Vec<String>,
}

/// Where Android's init reads the split policy from (its `LoadSplitPolicy`), under `root`: the platform's, the
/// mapping for the vendor's policy version, system_ext's and product's with theirs, the vendor's public copy of the
/// platform's, the vendor's and odm's. `None` entries are optional.
fn policy_files(root: &Path, version: &str) -> Vec<(std::path::PathBuf, bool)> {
    let p = |s: String| root.join(s.trim_start_matches('/'));
    vec![
        (p("/system/etc/selinux/plat_sepolicy.cil".into()), true),
        (p(format!("/system/etc/selinux/mapping/{version}.cil")), true),
        (p(format!("/system/etc/selinux/mapping/{version}.compat.cil")), false),
        (p("/system_ext/etc/selinux/system_ext_sepolicy.cil".into()), false),
        (p(format!("/system_ext/etc/selinux/mapping/{version}.cil")), false),
        (p("/product/etc/selinux/product_sepolicy.cil".into()), false),
        (p(format!("/product/etc/selinux/mapping/{version}.cil")), false),
        (p("/vendor/etc/selinux/plat_pub_versioned.cil".into()), true),
        (p("/vendor/etc/selinux/vendor_sepolicy.cil".into()), false),
        (p("/vendor/etc/selinux/nonplat_sepolicy.cil".into()), false),
        (p("/odm/etc/selinux/odm_sepolicy.cil".into()), false),
    ]
}

/// `file_contexts` and `property_contexts` in Android's order (the vendor's file was `nonplat_` before Android 9).
fn context_files(root: &Path, kind: &str) -> Vec<std::path::PathBuf> {
    ["/system/etc/selinux/plat", "/system_ext/etc/selinux/system_ext", "/product/etc/selinux/product"]
        .iter()
        .chain(&["/vendor/etc/selinux/vendor", "/vendor/etc/selinux/nonplat", "/odm/etc/selinux/odm"])
        .map(|p| root.join(format!("{}_{kind}", p.trim_start_matches('/'))))
        .collect()
}

/// Largest policy file read (the platform's CIL is a few MB).
const MAX_FILE: u64 = 64 << 20;

fn read_text(path: &Path) -> Option<String> {
    let len = std::fs::metadata(path).ok()?.len();
    if len > MAX_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

impl Rules {
    /// This phone's rules, read under `root` (`/` on the phone).
    pub fn load(root: &Path) -> Rules {
        let mut r = Rules::default();
        let vers = root.join("vendor/etc/selinux/plat_sepolicy_vers.txt");
        let Some(version) = read_text(&vers)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        else {
            r.missing.push(vers.display().to_string());
            return r;
        };
        for (f, needed) in policy_files(root, &version) {
            match read_text(&f) {
                Some(t) => r.policy.read(&t),
                None if needed => r.missing.push(f.display().to_string()),
                None => {}
            }
        }
        for f in context_files(root, "file_contexts") {
            if let Some(t) = read_text(&f) {
                r.files.read(&t);
            }
        }
        for f in context_files(root, "property_contexts") {
            if let Some(t) = read_text(&f) {
                r.props.read(&t);
            }
        }
        r
    }

    /// Whether the rules were read: the policy's set rules and both context files.
    pub fn complete(&self) -> bool {
        self.missing.is_empty() && self.policy.rules() > 0 && !self.files.is_empty() && !self.props.is_empty()
    }

    /// The domain init's start of the program at `path` enters: the script's `seclabel` when it has one, else the
    /// policy's transition for the program's type.
    pub fn domain_of_start(&self, path: &str, seclabel: Option<&str>) -> Option<String> {
        if let Some(l) = seclabel {
            return context_type(l).map(str::to_string);
        }
        self.transition(INIT_DOMAIN, path)
    }

    /// Whether the program a script starts at `path` (with the script's `seclabel`) may, by the vendor's own
    /// policy, write what the kernel shows under one of `dirs` of its `sysfs` (paths from the sysfs root, as
    /// the policy writes them): the vendor's half of that kernel driver (D113). The label must be the
    /// directory's own, so a domain that may write all of sysfs is not picked by it.
    pub fn feeds(&self, path: &str, seclabel: Option<&str>, dirs: &[&str]) -> bool {
        let Some(domain) = self.domain_of_start(path, seclabel) else { return false };
        dirs.iter().flat_map(|d| self.policy.types_under("sysfs", d)).any(|t| self.policy.may_write(&domain, t))
    }

    /// Whether service `s` is the vendor's half of the kernel driver that shows itself under `dirs` (D113): a
    /// program of its own that the vendor starts in a normal boot, that [`Rules::feeds`] the driver and that
    /// the policy does not mark as a HAL's server (those start on demand, whatever their script declares).
    pub fn driver_half(&self, s: &crate::Service, dirs: &[&str]) -> bool {
        let types: Vec<&str> = dirs.iter().flat_map(|d| self.policy.types_under("sysfs", d)).collect();
        self.driver_half_of(s, &types)
    }

    /// As [`Rules::driver_half`], for a driver whose files carry `types` (the labels of what the kernel shows
    /// of it on this phone, [`Policy::label_of`]).
    pub fn driver_half_of(&self, s: &crate::Service, types: &[&str]) -> bool {
        self.own_daemon(s).is_some_and(|domain| types.iter().any(|t| self.policy.may_write(&domain, t)))
    }

    /// The most capabilities service `s` can ever need: those the vendor's policy lets its domain use. On
    /// Android the kernel refuses it any other, so cutting its bounding set to them takes nothing it has there
    /// (D116). None: no domain, or one the policy does not hold to its rules.
    pub fn capabilities_of(&self, s: &crate::Service) -> Option<u64> {
        let domain = s.argv.first().and_then(|p| self.domain_of_start(p, s.seclabel.as_deref()))?;
        self.policy.capabilities(&domain)
    }

    /// Whether the vendor's policy lets service `s` write the device node at `node`: the service is that
    /// device's user program.
    pub fn writes_node(&self, s: &crate::Service, node: &str) -> bool {
        let Some(domain) = s.argv.first().and_then(|p| self.domain_of_start(p, s.seclabel.as_deref())) else {
            return false;
        };
        self.files.label(node).is_some_and(|t| self.policy.may_write_node(&domain, t))
    }

    /// The domain of service `s` when it is a daemon of the vendor's own that a normal boot starts: not kept
    /// off, of a class Android starts, not a HAL's server by its script or by the policy (those start on
    /// demand), not a shell.
    pub fn own_daemon(&self, s: &crate::Service) -> Option<String> {
        let path = s.argv.first()?;
        let domain = self.domain_of_start(path, s.seclabel.as_deref())?;
        let own = !s.disabled
            && s.interfaces.is_empty()
            && s.registers.is_empty()
            && s.classes.iter().any(|c| BOOT_CLASSES.contains(&c.as_str()))
            && !self.policy.is_a(&domain, HAL_SERVERS)
            && !self.files.label(path).is_some_and(|l| SHELLS.contains(&l));
        own.then_some(domain)
    }

    /// The domain a process of `from` enters when it runs the program at `path`: the policy's transition, else
    /// `from` itself.
    pub fn domain_after_exec(&self, from: &str, path: &str) -> String {
        self.transition(from, path).unwrap_or_else(|| from.to_string())
    }

    fn transition(&self, from: &str, path: &str) -> Option<String> {
        let exec = self.files.label(path)?;
        self.policy.transition(from, exec).map(str::to_string)
    }

    /// Whether a process of `domain` may set `name` to `value`: Err says why not.
    pub fn may_set(&self, domain: &str, name: &str, value: &str) -> Result<(), Refused> {
        let Some((ty, kind)) = self.props.of(name) else {
            return Err(Refused::Permission("no property context names it".into()));
        };
        if !self.policy.may_set(domain, ty) {
            return Err(Refused::Permission(format!("{domain} may not set {ty}")));
        }
        if !kind.takes(value) {
            return Err(Refused::Value(format!("not a value of its kind ({kind:?})")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CIL: &str = r#"
; a comment (with parens)
(type init)
(type wmt_launcher_exec)
(type mtk_wmt_launcher)
(type wmt_prop)
(type hal_wifi_default)
(type mtk_hal_wifi)
(type wifi_hal_prop)
(type other_prop)
(typeattribute init_29_0)
(typeattributeset init_29_0 (init))
(typeattribute hal_wifi_server)
(typeattributeset hal_wifi_server (hal_wifi_default mtk_hal_wifi))
(typeattribute not_hal)
(typeattributeset not_hal (and (all) (not (hal_wifi_server))))
(typealias old_wifi_prop)
(typealiasactual old_wifi_prop wifi_hal_prop)
(typetransition init_29_0 wmt_launcher_exec process mtk_wmt_launcher)
(typetransition init_29_0 wmt_launcher_exec file "name" other_prop)
(allow mtk_wmt_launcher wmt_prop (property_service (set)))
(allow mtk_wmt_launcher other_prop (file (read open)))
(allow hal_wifi_server old_wifi_prop (property_service (set)))
(allow not_hal other_prop (property_service (set)))
(neverallow mtk_wmt_launcher other_prop (property_service (set)))
(classorder (file property_service))
"#;

    #[test]
    fn policy() {
        let mut p = Policy::default();
        p.read(CIL);
        assert_eq!(p.bad, 0);
        assert!(p.may_set("mtk_wmt_launcher", "wmt_prop"));
        assert!(p.may_set("mtk_hal_wifi", "wifi_hal_prop"), "through an attribute and an alias");
        assert!(!p.may_set("mtk_hal_wifi", "wmt_prop"));
        assert!(p.may_set("init", "other_prop"), "(and (all) (not …))");
        assert!(!p.may_set("mtk_hal_wifi", "other_prop"));
        assert!(!p.may_set("nobody", "other_prop"), "not a declared type: not in (all)");
        assert_eq!(p.transition("init", "wmt_launcher_exec"), Some("mtk_wmt_launcher"));
        assert_eq!(p.transition("mtk_hal_wifi", "wmt_launcher_exec"), None);
    }

    #[test]
    fn capabilities_of_a_domain_come_from_its_rules_and_its_attributes() {
        let mut p = Policy::default();
        p.read(
            "(type wifi)(type loose)(type other)(typeattribute net)(typeattributeset net (wifi))\
             (allow wifi self (capability (net_admin net_raw)))(allow net self (capability (setuid)))\
             (allow wifi self (capability2 (wake_alarm)))(allow wifi other (capability (sys_admin)))\
             (allow wifi self (capability (no_such_thing)))\
             (allow loose self (capability (sys_admin)))(typepermissive loose)",
        );
        let bit = |n: &str| 1u64 << crate::capability(n).unwrap();
        assert_eq!(p.capabilities("wifi"), Some(bit("net_admin") | bit("net_raw") | bit("setuid") | bit("wake_alarm")));
        assert_eq!(p.capabilities("other"), Some(0));
        assert_eq!(p.capabilities("loose"), None);
    }

    #[test]
    fn who_may_write_a_kernel_directory_is_read_from_its_own_labels_only() {
        let mut p = Policy::default();
        p.read(
            "(type heat)(type cool)(type sysfs)(type sysfs_heat)(type other)(typeattribute all_sysfs)\n\
             (typeattributeset all_sysfs (sysfs sysfs_heat))\n\
             (genfscon sysfs / (u object_r sysfs ((s0) (s0))))\n\
             (genfscon sysfs /devices/virtual/thermal (u object_r sysfs_heat ((s0) (s0))))\n\
             (genfscon sysfs /devices/virtual/thermalx (u object_r other ((s0) (s0))))\n\
             (genfscon proc /devices/virtual/thermal/x (u object_r other ((s0) (s0))))\n\
             (allow heat sysfs_heat (file (open write)))\n\
             (allow cool sysfs (file (write)))\n\
             (allow cool sysfs_heat (file (read open)))\n\
             (allow cool other (file (write)))\n\
             (genfscon sysfs)\n(genfscon sysfs /x (u object_r))\n(allow heat other (file))",
        );
        assert_eq!(p.types_under("sysfs", "/devices/virtual/thermal/"), ["sysfs_heat"]);
        assert!(p.types_under("sysfs", "/class/thermal").is_empty());
        assert_eq!(p.label_of("sysfs", "/devices/virtual/thermal/thermal_zone0/mode"), Some("sysfs_heat"));
        assert_eq!(p.label_of("sysfs", "/devices/virtual/thermalx"), Some("other"));
        assert_eq!(p.label_of("sysfs", "/devices/virtual/net"), None, "only the root's label: not its own");
        assert_eq!(p.label_of("proc", "/devices/virtual/thermal"), None);
        assert!(p.may_write("heat", "sysfs_heat"));
        // May write the label of all of sysfs, may only read this directory's own: not its writer.
        assert!(!p.may_write("cool", "sysfs_heat"));
        p.read("(type node)(allow heat node (chr_file (ioctl read write open)))(allow cool node (chr_file (read)))");
        assert!(p.may_write_node("heat", "node") && !p.may_write_node("cool", "node"));
        assert!(!p.may_write("heat", "node"), "a device node is not a file");
        assert_eq!(p.bad, 2, "the two broken genfscon lines are counted and left out");
    }

    #[test]
    fn broken_policy_text() {
        for t in [
            "(",
            ")",
            "(allow a",
            "(allow a b (property_service (set))",
            "((x))",
            "(typeattributeset a (not a b))",
            "\"unterminated",
            &"(".repeat(10_000),
            "(typetransition a b process)",
        ] {
            let mut p = Policy::default();
            p.read(t);
            assert!(!p.may_set("a", "b"), "{t:?}");
        }
        // A cycle of attributes ends.
        let mut p = Policy::default();
        p.read("(typeattributeset a (b)) (typeattributeset b (a)) (allow a x (property_service (set)))");
        assert!(!p.may_set("c", "x"));
    }

    const FILES: &str = "
# comment
/(system\\/vendor|vendor)/bin/wmt_launcher\t\tu:object_r:wmt_launcher_exec:s0
/vendor/bin/hw/android\\.hardware\\.wifi@1\\.0-service-lazy-mediatek u:object_r:mtk_hal_wifi_exec:s0
/vendor(/.*)?  u:object_r:vendor_file:s0
/vendor/bin/plain u:object_r:plain_exec:s0
/vendor/bin/plai[n] u:object_r:regex_exec:s0
/vendor/dir -d u:object_r:dir_type:s0
/vendor/none <<none>>
/vendor/bad[ u:object_r:x:s0
one-field
";

    #[test]
    fn file_labels() {
        let mut f = Files::default();
        f.read(FILES);
        assert_eq!(f.bad, 2);
        assert_eq!(f.label("/vendor/bin/wmt_launcher"), Some("vendor_file"), "a later pattern wins");
        let mut f = Files::default();
        f.read("/vendor(/.*)?  u:object_r:vendor_file:s0\n");
        f.read(FILES.lines().skip(2).take(2).collect::<Vec<_>>().join("\n").as_str());
        assert_eq!(f.label("/vendor/bin/wmt_launcher"), Some("wmt_launcher_exec"));
        assert_eq!(f.label("/system/vendor/bin/wmt_launcher"), Some("wmt_launcher_exec"));
        let mut f = Files::default();
        f.read(FILES);
        assert_eq!(f.label("/vendor/bin/plain"), Some("plain_exec"), "a plain entry before any pattern");
        assert_eq!(f.label("/vendor/dir"), Some("vendor_file"), "directory entries do not label programs");
        assert_eq!(f.label("/system/bin/x"), None);
    }

    #[test]
    fn property_types() {
        let mut p = Props::default();
        p.read(
            "wifi.  u:object_r:wifi_prop:s0\n\
             wifi.active.interface u:object_r:wifi_hal_prop:s0 exact string\n\
             vendor.connsys. u:object_r:wmt_prop:s0\n\
             persist.sys.x u:object_r:x_prop:s0 exact bool\n\
             a.mode u:object_r:mode_prop:s0 exact enum on off\n\
             bad\n\
             b u:object_r:b_prop:s0 exact frob\n\
              # indented comment\n",
        );
        p.read("wifi. u:object_r:vendor_wifi_prop:s0\n");
        assert_eq!(p.bad, 2);
        assert_eq!(p.of("wifi.active.interface").map(|t| t.0), Some("wifi_hal_prop"));
        assert_eq!(p.of("wifi.x").map(|t| t.0), Some("wifi_prop"), "the first file's entry kept");
        assert_eq!(p.of("vendor.connsys.driver.ready").map(|t| t.0), Some("wmt_prop"));
        assert_eq!(p.of("persist.sys.xy"), None, "exact is exact");
        assert!(p.of("persist.sys.x").is_some_and(|(_, k)| k.takes("true") && !k.takes("yes")));
        assert!(p.of("a.mode").is_some_and(|(_, k)| k.takes("on") && !k.takes("auto") && k.takes("")));
    }

    #[test]
    fn kinds() {
        assert!(Kind::Int.takes("-5") && !Kind::Int.takes("5x"));
        assert!(Kind::Uint.takes("5") && !Kind::Uint.takes("-5") && !Kind::Uint.takes("+5"));
        assert!(Kind::Size.takes("512m") && !Kind::Size.takes("m"));
        assert!(Kind::Double.takes("1.5"));
    }

    #[test]
    fn rules_together() {
        let mut r = Rules::default();
        r.policy.read(CIL);
        r.files.read("/vendor/bin/wmt_launcher u:object_r:wmt_launcher_exec:s0\n");
        r.props.read(
            "vendor.connsys. u:object_r:wmt_prop:s0\nwifi.active.interface u:object_r:wifi_hal_prop:s0 exact string\n",
        );
        let d = r.domain_of_start("/vendor/bin/wmt_launcher", None);
        assert_eq!(d.as_deref(), Some("mtk_wmt_launcher"));
        assert_eq!(
            r.domain_of_start("/vendor/bin/x", Some("u:r:hal_wifi_default:s0")).as_deref(),
            Some("hal_wifi_default")
        );
        assert_eq!(r.domain_of_start("/vendor/bin/unknown", None), None);
        assert!(r.may_set("mtk_wmt_launcher", "vendor.connsys.driver.ready", "yes").is_ok());
        assert!(r.may_set("mtk_wmt_launcher", "wifi.active.interface", "wlan0").is_err());
        assert!(r.may_set("hal_wifi_default", "wifi.active.interface", "wlan0").is_ok());
        assert!(r.may_set("hal_wifi_default", "no.context", "1").is_err());
        assert_eq!(r.domain_after_exec("mtk_hal_wifi", "/vendor/bin/wmt_launcher"), "mtk_hal_wifi");
    }

    /// The phone's own files, when a copy is at `LUMEN_SEPOLICY_ROOT` (a tree with system/ and vendor/): what the
    /// boot of the reference phone asked.
    #[test]
    fn a_phones_files() {
        let Some(root) = std::env::var_os("LUMEN_SEPOLICY_ROOT") else { return };
        let t = std::time::Instant::now();
        let r = Rules::load(Path::new(&root));
        eprintln!(
            "read in {:?}: {} set rules, {} file entries, {} property entries, bad {}/{}/{}, missing {:?}",
            t.elapsed(),
            r.policy.rules(),
            r.files.len(),
            r.props.len(),
            r.policy.bad,
            r.files.bad,
            r.props.bad,
            r.missing
        );
        assert!(r.complete());
        let start = |p: &str| r.domain_of_start(p, None).unwrap_or_else(|| panic!("{p}: no domain"));
        let cases = [
            ("/vendor/bin/wmt_loader", "persist.vendor.connsys.chipid", "0x6765"),
            ("/vendor/bin/wmt_loader", "vendor.connsys.driver.ready", "yes"),
            ("/vendor/bin/wmt_launcher", "persist.vendor.connsys.wifi_fw_ver", "x"),
            ("/vendor/bin/wmt_launcher", "vendor.connsys.formeta.ready", "yes"),
            ("/vendor/bin/wlan_assistant", "vendor.mtk.nvram.ready", "1"),
            ("/vendor/bin/hw/android.hardware.wifi@1.0-service-lazy-mediatek", "wifi.active.interface", "wlan0"),
        ];
        for (prog, name, value) in cases {
            let d = start(prog);
            assert_eq!(r.may_set(&d, name, value), Ok(()), "{prog} ({d}) sets {name}");
        }
        let d = start("/vendor/bin/wlan_assistant");
        assert!(r.may_set(&d, "vendor.connsys.driver.ready", "yes").is_err());
    }
}
