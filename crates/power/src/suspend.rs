//! Suspend to RAM (D70) through the kernel's own interface (Documentation/ABI/testing/sysfs-power), the same on
//! every phone: read `wakeup_count` (it waits while wakeup events are being handled), check nothing is pending,
//! write the count back (refused if an event came meanwhile), then write the sleep state to `state`; that write
//! returns when the phone wakes. Wakeups are the kernel's: the power key, the charger, an RTC alarm.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const SYS_POWER: &str = "/sys/power";

#[derive(Clone, Debug, PartialEq)]
pub struct Suspend {
    dir: PathBuf,
    /// The state written: `mem` (suspend to RAM) where the kernel offers it, else `freeze` (suspend to idle).
    pub state: &'static str,
}

/// How a try went.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The phone slept and is awake again.
    Slept,
    /// Not tried: the caller had something pending after the count was read.
    Pending,
    /// A wakeup event came (the count moved) before or during the try: not slept. The next try may follow at once:
    /// reading the count waits until no wakeup source is active.
    Woken,
    /// The kernel refused with no wakeup event (a driver would not suspend): the error it gave.
    Refused(String),
}

impl Suspend {
    /// The interface under `dir` (normally [`SYS_POWER`]), or None when the kernel cannot suspend.
    pub fn find(dir: &Path) -> Option<Suspend> {
        let states = fs::read_to_string(dir.join("state")).ok()?;
        let has = |s: &str| states.split_whitespace().any(|w| w == s);
        let state = if has("mem") {
            "mem"
        } else if has("freeze") {
            "freeze"
        } else {
            return None;
        };
        dir.join("wakeup_count").exists().then(|| Suspend { dir: dir.to_path_buf(), state })
    }

    /// The files [`Suspend::sleep`] writes (for init to grant them to the shell, D83).
    pub fn files(&self) -> [PathBuf; 2] {
        [self.dir.join("wakeup_count"), self.dir.join("state")]
    }

    /// Sleeps unless `pending()` says something waits after the count was read. Errors only for an interface that
    /// is broken (unreadable count). A refused write is [`Outcome::Woken`] when the count moved meanwhile (a wakeup
    /// event), else [`Outcome::Refused`].
    pub fn sleep(&self, pending: impl FnOnce() -> bool) -> io::Result<Outcome> {
        let text = fs::read_to_string(self.dir.join("wakeup_count"))?;
        let count: u64 = text.trim().parse().map_err(|_| io::Error::other(format!("wakeup_count {text:?}")))?;
        if pending() {
            return Ok(Outcome::Pending);
        }
        if fs::write(self.dir.join("wakeup_count"), count.to_string()).is_err() {
            return Ok(Outcome::Woken);
        }
        match fs::write(self.dir.join("state"), self.state) {
            Ok(()) => Ok(Outcome::Slept),
            Err(e) => {
                let now = fs::read_to_string(self.dir.join("wakeup_count")).ok();
                let moved = now.and_then(|t| t.trim().parse::<u64>().ok()).is_none_or(|n| n != count);
                Ok(if moved { Outcome::Woken } else { Outcome::Refused(e.to_string()) })
            }
        }
    }
}

/// Sets an RTC alarm `secs` from now that wakes the phone (the kernel's `wakealarm`, seconds since the epoch);
/// `rtc` is e.g. `/sys/class/rtc/rtc0`.
pub fn wake_in(rtc: &Path, secs: u64) -> io::Result<()> {
    fs::write(rtc.join("wakealarm"), "0")?;
    fs::write(rtc.join("wakealarm"), format!("+{secs}"))
}

/// One kernel wakeup source (debugfs `wakeup_sources`): its name, how long it has been active (0: not active,
/// so not holding off suspend) and its total active time, in ms.
#[derive(Debug, PartialEq)]
pub struct Source {
    pub name: String,
    pub active_ms: u64,
    pub total_ms: u64,
}

/// Parses `wakeup_sources` (columns: name active_count event_count wakeup_count expire_count active_since
/// total_time max_time last_change prevent_suspend_time). Lines that do not fit are skipped.
pub fn parse_sources(text: &str) -> Vec<Source> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let name_end = f.len().checked_sub(9).filter(|n| *n > 0)?;
            let num = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok());
            Some(Source {
                name: f.get(..name_end)?.join(" "),
                active_ms: num(name_end + 4)?,
                total_ms: num(name_end + 5)?,
            })
        })
        .collect()
}

/// The wakeup sources active now (those holding off suspend), from debugfs where it is mounted.
pub fn active_sources() -> io::Result<Vec<Source>> {
    let text = fs::read_to_string("/sys/kernel/debug/wakeup_sources")?;
    Ok(parse_sources(&text).into_iter().filter(|s| s.active_ms > 0).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakeup_sources_parse_and_broken_lines_are_skipped() {
        let text = "name\t\tactive_count\tevent_count\twakeup_count\texpire_count\tactive_since\ttotal_time\tmax_time\t\
                    last_change\tprevent_suspend_time\n\
                    USB suspend lock\t1\t1\t0\t0\t172391\t172391\t172391\t5000\t0\n\
                    mt_charger\t9\t9\t0\t0\t0\t443\t60\t9000\t0\n\
                    short 1 2\n\
                    junk a b c d e f g h i\n\
                    \n";
        let s = parse_sources(text);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], Source { name: "USB suspend lock".into(), active_ms: 172391, total_ms: 172391 });
        assert_eq!((s[1].active_ms, s[1].total_ms), (0, 443));
        assert!(parse_sources("").is_empty());
    }

    fn dir(name: &str, state: &str, count: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-susp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("state"), state).unwrap();
        fs::write(d.join("wakeup_count"), count).unwrap();
        d
    }

    #[test]
    fn mem_is_picked_and_the_handshake_runs() {
        let d = dir("mem", "freeze mem\n", "42\n");
        let s = Suspend::find(&d).unwrap();
        assert_eq!(s.state, "mem");
        assert_eq!(s.sleep(|| true).unwrap(), Outcome::Pending);
        assert_eq!(fs::read_to_string(d.join("state")).unwrap(), "freeze mem\n", "nothing written when pending");
        assert_eq!(s.sleep(|| false).unwrap(), Outcome::Slept);
        assert_eq!(fs::read_to_string(d.join("wakeup_count")).unwrap(), "42");
        assert_eq!(fs::read_to_string(d.join("state")).unwrap(), "mem");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_refusal_without_a_wakeup_event_says_so() {
        let d = dir("refused", "mem\n", "7\n");
        let s = Suspend { dir: d.clone(), state: "mem" };
        fs::remove_file(d.join("state")).unwrap();
        fs::create_dir(d.join("state")).unwrap(); // writing it fails, as a refusing driver makes it
        assert!(matches!(s.sleep(|| false).unwrap(), Outcome::Refused(_)));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn broken_interfaces_are_refused() {
        let d = dir("freeze", "freeze\n", "x");
        let s = Suspend::find(&d).unwrap();
        assert_eq!(s.state, "freeze");
        assert!(s.sleep(|| false).is_err(), "a count that is no number");
        fs::write(d.join("state"), "disk standby").unwrap();
        assert_eq!(Suspend::find(&d), None, "no sleep state offered");
        fs::remove_file(d.join("wakeup_count")).unwrap();
        fs::write(d.join("state"), "mem").unwrap();
        assert_eq!(Suspend::find(&d), None, "no handshake");
        fs::remove_dir_all(&d).unwrap();
    }
}
