//! The phone's health report (D111, the first part of D23's dashboard).
//!
//! lumen-init puts the facts together (it holds them: the data key's guard, the kernel switches it set, the
//! bridge's state) and answers the shell's `health` request with them, as lines. This crate is both ends: the
//! facts as types, their lines, the verdict over them, and the words the screen shows. One place for the words,
//! so the phone's screen and a computer's `lum` say the same.
//!
//! Honest by construction (D90): every protection is one of four levels, and "not known" is one of them. A
//! protection the report does not name is shown as not known, never as there.
//!
//! Lines: `fact <name> <has|weak|missing|unknown> [detail]` and `num <name> <number>`. The reader takes them as
//! foreign bytes: unknown names and broken lines are left out, numbers are checked, nothing panics.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

/// How a protection stands on this phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// There and working.
    Has,
    /// There, but weaker than it can be on other phones, or switched down by the owner.
    Weak,
    /// Not on this phone.
    Missing,
    /// The system cannot tell (yet): shown as such, counted as a weak point.
    Unknown,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Has, Level::Weak, Level::Missing, Level::Unknown];
    pub fn name(self) -> &'static str {
        match self {
            Level::Has => "has",
            Level::Weak => "weak",
            Level::Missing => "missing",
            Level::Unknown => "unknown",
        }
    }
    pub fn from_name(s: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|l| l.name() == s)
    }
    /// One word for the row.
    pub fn word(self) -> &'static str {
        match self {
            Level::Has => "On",
            Level::Weak => "Weak",
            Level::Missing => "Missing",
            Level::Unknown => "Not known",
        }
    }
}

/// A protection. The order is the screen's: what guards the owner's data first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fact {
    Encryption,
    Pin,
    KeyHardware,
    GuessLimit,
    VerifiedStart,
    Sandbox,
    SignedApps,
    KernelSwitches,
    Kernel,
    Bridge,
}

impl Fact {
    pub const ALL: [Fact; 10] = [
        Fact::Encryption,
        Fact::Pin,
        Fact::KeyHardware,
        Fact::GuessLimit,
        Fact::VerifiedStart,
        Fact::Sandbox,
        Fact::SignedApps,
        Fact::KernelSwitches,
        Fact::Kernel,
        Fact::Bridge,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Fact::Encryption => "encryption",
            Fact::Pin => "pin",
            Fact::KeyHardware => "key-hardware",
            Fact::GuessLimit => "guess-limit",
            Fact::VerifiedStart => "verified-start",
            Fact::Sandbox => "sandbox",
            Fact::SignedApps => "signed-apps",
            Fact::KernelSwitches => "kernel-switches",
            Fact::Kernel => "kernel",
            Fact::Bridge => "bridge",
        }
    }
    pub fn from_name(s: &str) -> Option<Fact> {
        Fact::ALL.into_iter().find(|f| f.name() == s)
    }
    /// The row's title.
    pub fn title(self) -> &'static str {
        match self {
            Fact::Encryption => "Your data is locked away",
            Fact::Pin => "PIN",
            Fact::KeyHardware => "Key kept by the chip",
            Fact::GuessLimit => "Limit on PIN guesses",
            Fact::VerifiedStart => "Checked start",
            Fact::Sandbox => "Apps kept apart",
            Fact::SignedApps => "Only signed apps",
            Fact::KernelSwitches => "Hardened core",
            Fact::Kernel => "Core updates",
            Fact::Bridge => "Computer access",
        }
    }
    /// What it is for, and who it stops (D90: every protection names its attacker).
    pub fn why(self) -> &'static str {
        match self {
            Fact::Encryption => {
                "Everything you keep on this phone is stored scrambled. Someone who takes the phone, or its \
                 storage chip, reads nothing without your PIN."
            }
            Fact::Pin => "The PIN is what unlocks your data. Without one, anyone holding the phone can open it.",
            Fact::KeyHardware => {
                "The key to your data can be tied to a secret inside this phone's chip. A thief who copies the \
                 storage then cannot try PINs on a fast computer: every guess has to run on this phone, at this \
                 phone's pace. It does not count guesses: that is the next line."
            }
            Fact::GuessLimit => {
                "After wrong PINs the phone makes the next try wait, longer each time, and erases the key after \
                 too many. On some phones a separate secure chip keeps that count, and nothing can skip it. \
                 Where the system itself keeps it, it stops someone trying PINs on the screen, but not someone \
                 who starts their own system on the phone: only the time each guess takes slows them."
            }
            Fact::VerifiedStart => {
                "A phone can refuse to start a system that was changed. That stops someone who had the phone in \
                 their hands from putting a spying system on it without you noticing."
            }
            Fact::Sandbox => {
                "Every app runs in a closed space of its own: it sees its own files, and only what you hand it. \
                 A bad or broken app cannot read other apps' data."
            }
            Fact::SignedApps => {
                "An app is installed only when its maker's signature is right, and every part of it is checked \
                 when it is read. That stops an app that was changed on the way to you."
            }
            Fact::KernelSwitches => {
                "The core of the system (the kernel) has switches that close known ways in for an app that tries \
                 to take over the phone. Lumen sets every one this phone's kernel has."
            }
            Fact::Kernel => "Flaws found in the core need fixes. An attacker uses flaws that are known and not fixed.",
            Fact::Bridge => {
                "A computer on the cable can be allowed to run programs on this phone (developer mode). Off, \
                 the cable only charges."
            }
        }
    }
    /// The row's line and the detail page's first line, at this level.
    pub fn says(self, l: Level) -> &'static str {
        use Level::{Has, Missing, Unknown, Weak};
        match (self, l) {
            (_, Unknown) => "The system cannot tell on this phone yet",
            (Fact::Encryption, Has) => "Scrambled, opened only by your PIN",
            (Fact::Encryption, Weak) => "Scrambled, but the key is not guarded",
            (Fact::Encryption, Missing) => "Not scrambled: in memory until restart",
            (Fact::Pin, Has) => "A PIN unlocks this phone",
            (Fact::Pin, Weak) => "The PIN is short",
            (Fact::Pin, Missing) => "No PIN: anyone can open this phone",
            (Fact::KeyHardware, Has) => "The key is tied to this phone's chip",
            (Fact::KeyHardware, Weak) => "The key is guarded by the PIN alone",
            (Fact::KeyHardware, Missing) => "The key is not guarded",
            (Fact::GuessLimit, Has) => "A secure chip counts wrong PINs",
            (Fact::GuessLimit, Weak) => "Counted by the system, not by a chip",
            (Fact::GuessLimit, Missing) => "No limit: there is no PIN",
            (Fact::VerifiedStart, Has) => "Starts only a checked system",
            (Fact::VerifiedStart, Weak) => "System checked, the phone's lock is open",
            (Fact::VerifiedStart, Missing) => "Starts any system put on it",
            (Fact::Sandbox, Has) => "Each app in its own closed space",
            (Fact::Sandbox, Weak) => "Closed in, with gaps on this phone",
            (Fact::Sandbox, Missing) => "Apps are not closed in",
            (Fact::SignedApps, Has) => "Only apps with a right signature install",
            (Fact::SignedApps, Weak) => "Test apps of unknown makers install",
            (Fact::SignedApps, Missing) => "Apps are not checked",
            (Fact::KernelSwitches, Has) => "Every switch is set",
            (Fact::KernelSwitches, Weak) => "Some switches are not in this kernel",
            (Fact::KernelSwitches, Missing) => "The switches could not be set",
            (Fact::Kernel, Has) => "The core gets fixes",
            (Fact::Kernel, Weak) => "The maker's core: Lumen cannot fix it",
            (Fact::Kernel, Missing) => "The core no longer gets fixes",
            (Fact::Bridge, Has) => "Off: the cable only charges",
            (Fact::Bridge, Weak) => "Developer mode is on until restart",
            (Fact::Bridge, Missing) => "Open: any computer can control it",
        }
    }
    /// What the owner can do about it at this level, if anything.
    pub fn fix(self, l: Level) -> Option<&'static str> {
        use Level::{Has, Missing, Weak};
        match (self, l) {
            (_, Has) => None,
            (Fact::Pin, _) => Some("Set a PIN of six digits or more in Settings, Change PIN."),
            (Fact::GuessLimit, Weak) => Some(
                "Use a longer PIN: this phone has no chip that counts guesses, so the PIN's length is what holds \
                 against someone with the phone and time.",
            ),
            (Fact::GuessLimit, _) | (Fact::Encryption, _) => Some("Set a PIN: it turns this on."),
            (Fact::Bridge, Weak) => Some("Restart the phone to turn developer mode off."),
            (Fact::Bridge, Missing) => Some("This is a development system. Install a release system to close it."),
            (Fact::KeyHardware, Weak | Missing) => {
                Some("Nothing to set: Lumen cannot use this phone's key hardware yet. A longer PIN helps most.")
            }
            (Fact::VerifiedStart, _) => Some("Nothing to set on this phone. Keep the phone with you."),
            (Fact::Kernel, _) | (Fact::KernelSwitches, _) => {
                Some("Nothing to set: this depends on the kernel the phone's maker gave it.")
            }
            _ => None,
        }
    }
}

/// One protection as init reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub fact: Fact,
    pub level: Level,
    /// The exact facts behind the level (what the detail page shows last): one line, may be empty.
    pub detail: String,
}

/// The system's numbers. None: not reported (the kernel does not say, or an older init).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Numbers {
    pub memory_kib: Option<u64>,
    pub memory_free_kib: Option<u64>,
    pub storage_kib: Option<u64>,
    pub storage_free_kib: Option<u64>,
    pub uptime_s: Option<u64>,
    /// The warmest sensor, in thousandths of a degree Celsius.
    pub warmest_mc: Option<u64>,
    pub processes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub items: Vec<Item>,
    pub numbers: Numbers,
}

/// The longest detail kept (a line of the reply; longer is cut at a character).
pub const MAX_DETAIL: usize = 200;
/// Numbers above this are not believed (2^50 KiB is an exbibyte; a year of uptime is 3e7 s).
const MAX_NUMBER: u64 = 1 << 50;

impl Report {
    /// The level of a protection; one the report does not name is not known.
    pub fn level(&self, f: Fact) -> Level {
        self.item(f).map_or(Level::Unknown, |i| i.level)
    }

    pub fn item(&self, f: Fact) -> Option<&Item> {
        self.items.iter().find(|i| i.fact == f)
    }

    /// Every protection in the screen's order, the unnamed ones as not known.
    pub fn all(&self) -> Vec<Item> {
        Fact::ALL
            .into_iter()
            .map(|f| self.item(f).cloned().unwrap_or(Item { fact: f, level: Level::Unknown, detail: String::new() }))
            .collect()
    }

    /// How many protections are there, and how many are not (weak, missing or not known).
    pub fn count(&self) -> (usize, usize) {
        let has = Fact::ALL.into_iter().filter(|f| self.level(*f) == Level::Has).count();
        (has, Fact::ALL.len().saturating_sub(has))
    }

    /// The one sentence on top, and the level it is said at (the worst there is).
    pub fn verdict(&self) -> (Level, String) {
        let all = self.all();
        let n = |l: Level| all.iter().filter(|i| i.level == l).count();
        let (missing, weak, unknown) = (n(Level::Missing), n(Level::Weak), n(Level::Unknown));
        let points = |k: usize| if k == 1 { "1 weak point".to_string() } else { format!("{k} weak points") };
        // Nothing reported (init did not answer): said as that, not as a count of weak points.
        if unknown == all.len() {
            return (Level::Unknown, "Not known: the system gave no report".into());
        }
        // What leaves the data open comes before any count.
        if self.level(Fact::Pin) == Level::Missing {
            return (Level::Missing, "Not protected: this phone has no PIN".into());
        }
        if self.level(Fact::Bridge) == Level::Missing {
            return (Level::Missing, "Not protected: any computer on the cable controls this phone".into());
        }
        match (missing, weak.saturating_add(unknown)) {
            (0, 0) => (Level::Has, "This phone is protected".into()),
            (0, k) => (Level::Weak, format!("Protected, with {}", points(k))),
            (m, k) => (Level::Missing, format!("Protected in part: {}", points(m.saturating_add(k)))),
        }
    }

    /// The reply's lines.
    pub fn lines(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .items
            .iter()
            .map(|i| {
                let d: String = i.detail.chars().filter(|c| !c.is_control()).take(MAX_DETAIL).collect();
                format!("fact {} {} {}", i.fact.name(), i.level.name(), d).trim_end().to_string()
            })
            .collect();
        let n = &self.numbers;
        let nums = [
            ("memory", n.memory_kib),
            ("memory-free", n.memory_free_kib),
            ("storage", n.storage_kib),
            ("storage-free", n.storage_free_kib),
            ("uptime", n.uptime_s),
            ("warmest", n.warmest_mc),
            ("processes", n.processes),
        ];
        v.extend(nums.into_iter().filter_map(|(k, x)| Some(format!("num {k} {}", x?))));
        v
    }

    /// From a reply's lines (foreign: unknown or broken lines are left out; a fact named twice counts once, the
    /// first time).
    pub fn parse(lines: &[String]) -> Report {
        let mut r = Report::default();
        for l in lines {
            let mut w = l.splitn(4, ' ');
            match (w.next(), w.next(), w.next()) {
                (Some("fact"), Some(f), Some(level)) => {
                    let (Some(fact), Some(level)) = (Fact::from_name(f), Level::from_name(level)) else { continue };
                    if r.item(fact).is_some() {
                        continue;
                    }
                    let detail = w.next().unwrap_or("").chars().filter(|c| !c.is_control()).take(MAX_DETAIL).collect();
                    r.items.push(Item { fact, level, detail });
                }
                (Some("num"), Some(k), Some(x)) if w.next().is_none() => {
                    let Some(x) = x.parse::<u64>().ok().filter(|x| *x <= MAX_NUMBER) else { continue };
                    let n = &mut r.numbers;
                    let slot = match k {
                        "memory" => &mut n.memory_kib,
                        "memory-free" => &mut n.memory_free_kib,
                        "storage" => &mut n.storage_kib,
                        "storage-free" => &mut n.storage_free_kib,
                        "uptime" => &mut n.uptime_s,
                        "warmest" => &mut n.warmest_mc,
                        "processes" => &mut n.processes,
                        _ => continue,
                    };
                    *slot = Some(x);
                }
                _ => {}
            }
        }
        r
    }
}

/// A size for people: `512 MB`, `3.7 GB` (binary units under the usual names, as phones are sold).
pub fn size(kib: u64) -> String {
    let mib = kib as f64 / 1024.0;
    if mib < 1000.0 { format!("{mib:.0} MB") } else { format!("{:.1} GB", mib / 1024.0) }
}

/// A time span for people: `40 s`, `12 min`, `5 h`, `3 days`, `4 years`.
pub fn span(s: u64) -> String {
    match s {
        0..60 => format!("{s} s"),
        60..3600 => format!("{} min", s / 60),
        3600..172_800 => format!("{} h", s / 3600),
        172_800..63_072_000 => format!("{} days", s / 86_400),
        _ => format!("{} years", s / 31_536_000),
    }
}

/// How long trying every PIN of 4, 6 and 8 digits takes at `secs` a guess (half of it on average): the plain
/// measure of what a PIN's length is worth on this phone.
pub fn every_pin(secs: f64) -> String {
    let all = |digits: i32| {
        let s = 10f64.powi(digits) * if secs > 0.0 { secs } else { 0.0 };
        if s < 1.0 { "under a second".to_string() } else { span(s.min(1e18) as u64) }
    };
    format!("4 digits {}, 6 digits {}, 8 digits {}", all(4), all(6), all(8))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(fact: Fact, level: Level, detail: &str) -> Item {
        Item { fact, level, detail: detail.into() }
    }

    fn full(l: Level) -> Report {
        Report { items: Fact::ALL.into_iter().map(|f| item(f, l, "")).collect(), numbers: Numbers::default() }
    }

    #[test]
    fn lines_round_trip() {
        let r = Report {
            items: vec![
                item(Fact::Encryption, Level::Has, "dm-crypt AES-256-XTS, whole partition"),
                item(Fact::KeyHardware, Level::Weak, ""),
                item(Fact::Bridge, Level::Missing, "development system"),
            ],
            numbers: Numbers {
                memory_kib: Some(3_958_000),
                uptime_s: Some(0),
                warmest_mc: Some(31_500),
                ..Default::default()
            },
        };
        assert_eq!(Report::parse(&r.lines()), r);
        assert_eq!(r.lines()[1], "fact key-hardware weak");
    }

    #[test]
    fn broken_lines_are_left_out_and_nothing_panics() {
        let lines: Vec<String> = [
            "",
            " ",
            "fact",
            "fact encryption",
            "fact encryption maybe",
            "fact nothing has",
            "fact pin has",
            "fact pin missing second time",
            "num memory",
            "num memory -1",
            "num memory 99999999999999999999999999",
            "num memory 4 5",
            "num storage 1125899906842625",
            "num uptime 7",
            "num other 7",
            "fact bridge weak \u{1b}[31mred\u{7}",
            "\u{0}\u{0}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let r = Report::parse(&lines);
        assert_eq!(r.items, [item(Fact::Pin, Level::Has, ""), item(Fact::Bridge, Level::Weak, "[31mred")]);
        assert_eq!(r.numbers, Numbers { uptime_s: Some(7), ..Default::default() });
        // A detail longer than the limit is cut at a character, not in one.
        let long = format!("fact kernel weak {}", "é".repeat(500));
        assert_eq!(Report::parse(&[long]).items[0].detail.chars().count(), MAX_DETAIL);
    }

    #[test]
    fn what_is_not_reported_is_not_known_never_there() {
        let r = Report::default();
        assert!(Fact::ALL.into_iter().all(|f| r.level(f) == Level::Unknown));
        assert_eq!(r.count(), (0, Fact::ALL.len()));
        assert_eq!(r.verdict(), (Level::Unknown, "Not known: the system gave no report".into()));
    }

    #[test]
    fn the_verdict_names_the_worst() {
        assert_eq!(full(Level::Has).verdict(), (Level::Has, "This phone is protected".into()));
        let mut r = full(Level::Has);
        r.items[2].level = Level::Weak;
        assert_eq!(r.verdict(), (Level::Weak, "Protected, with 1 weak point".into()));
        r.items[4].level = Level::Unknown;
        assert_eq!(r.verdict(), (Level::Weak, "Protected, with 2 weak points".into()));
        r.items[8].level = Level::Missing;
        assert_eq!(r.verdict(), (Level::Missing, "Protected in part: 3 weak points".into()));
        // No PIN, or an open bridge, is said first whatever else holds.
        let mut open = full(Level::Has);
        open.items[9].level = Level::Missing;
        assert!(open.verdict().1.starts_with("Not protected: any computer"));
        open.items[1].level = Level::Missing;
        assert!(open.verdict().1.starts_with("Not protected: this phone has no PIN"));
    }

    #[test]
    fn every_fact_has_words_at_every_level() {
        for f in Fact::ALL {
            assert_eq!(Fact::from_name(f.name()), Some(f));
            assert!(!f.title().is_empty() && f.why().len() > 40);
            for l in Level::ALL {
                assert_eq!(Level::from_name(l.name()), Some(l));
                assert!(!f.says(l).is_empty());
                // A row's line fits the row in one line at the usual text size (the detail page has room for more).
                assert!(f.says(l).chars().count() <= 40, "{f:?} {l:?}: {}", f.says(l));
            }
            // What is not there says what the owner can do, or that nothing can be set.
            assert!(f.fix(Level::Has).is_none());
        }
    }

    #[test]
    fn sizes_and_spans_read_well() {
        assert_eq!((size(512 * 1024), size(3_958_000), size(0)), ("512 MB".into(), "3.8 GB".into(), "0 MB".into()));
        assert_eq!(
            (span(40), span(12 * 60 + 5), span(5 * 3600), span(3 * 86_400)),
            ("40 s".into(), "12 min".into(), "5 h".into(), "3 days".into())
        );
        assert_eq!(span(4 * 31_536_000 + 5), "4 years");
        // A second a guess on the phone; a million guesses a second on other computers.
        assert_eq!(every_pin(1.0), "4 digits 2 h, 6 digits 11 days, 8 digits 3 years");
        assert_eq!(every_pin(1e-6), "4 digits under a second, 6 digits 1 s, 8 digits 1 min");
        assert_eq!(every_pin(f64::NAN), every_pin(-1.0));
    }
}
