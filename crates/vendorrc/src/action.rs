//! When a vendor script's `on` block runs, and what each of its lines asks, as Android's init reads them
//! (system/core/init `action.cpp`, `builtins.cpp`). Pure: running the steps is init's (D77).
//!
//! A block has at most one event trigger (`boot`, `charger`, …) and any number of `property:name=value` ones
//! (`*` = any value). With an event it runs when the event is raised and every property condition holds; without
//! one it runs when one of its properties is set and the conditions hold, and once at boot for the values found then.
use crate::script::Action;

/// `property:name=value` → (name, value); other triggers → None.
fn property(trigger: &str) -> Option<(&str, &str)> {
    trigger.strip_prefix("property:")?.split_once('=')
}

impl Action {
    /// Its event trigger (the one that is not `property:…`), if it has one.
    pub fn event(&self) -> Option<&str> {
        self.triggers.iter().map(String::as_str).find(|t| property(t).is_none())
    }

    fn properties(&self) -> impl Iterator<Item = (&str, &str)> {
        self.triggers.iter().filter_map(|t| property(t))
    }

    /// Android's `CheckPropertyTriggers`: `name` was just set to `value` (or nothing was, for `None`); every
    /// other condition is read through `get` (`*` there needs a non-empty value).
    fn conditions_hold(&self, set: Option<(&str, &str)>, get: &dyn Fn(&str) -> Option<String>) -> bool {
        self.properties().all(|(n, want)| match set {
            Some((name, value)) if name == n => want == "*" || want == value,
            _ => {
                let have = get(n).unwrap_or_default();
                if want == "*" { !have.is_empty() } else { want == have }
            }
        })
    }

    /// The services this block starts by name, when it is a block of `event`.
    pub fn starts_on(&self, event: &str) -> impl Iterator<Item = &str> {
        let ours = self.event() == Some(event);
        self.commands.iter().filter(move |_| ours).filter_map(|c| match c.as_slice() {
            [verb, name] if verb == "start" => Some(name.as_str()),
            _ => None,
        })
    }

    /// Runs when `event` is raised (its property conditions hold now).
    pub fn on_event(&self, event: &str, get: &dyn Fn(&str) -> Option<String>) -> bool {
        self.event() == Some(event) && self.conditions_hold(None, get)
    }

    /// Runs because `name` was set to `value`: a block of property triggers only, one of them on `name`.
    pub fn on_set(&self, name: &str, value: &str, get: &dyn Fn(&str) -> Option<String>) -> bool {
        self.event().is_none()
            && self.properties().any(|(n, _)| n == name)
            && self.conditions_hold(Some((name, value)), get)
    }

    /// Runs at boot for the values found then (Android's `queue_property_triggers`): property triggers only, all
    /// holding.
    pub fn holds_at_boot(&self, get: &dyn Fn(&str) -> Option<String>) -> bool {
        self.event().is_none() && self.properties().next().is_some() && self.conditions_hold(None, get)
    }
}

/// What a service line asks of a service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Start,
    Stop,
    Restart,
    Enable,
}

/// One line of an `on` block, its `${…}` expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Write {
        path: String,
        value: String,
    },
    Mkdir {
        path: String,
        mode: u32,
        user: Option<String>,
        group: Option<String>,
    },
    Chown {
        user: String,
        group: Option<String>,
        path: String,
    },
    Chmod {
        mode: u32,
        path: String,
    },
    Symlink {
        target: String,
        link: String,
    },
    Rm(String),
    Rmdir(String),
    Copy {
        from: String,
        to: String,
    },
    Insmod {
        force: bool,
        path: String,
        params: String,
    },
    Setprop {
        name: String,
        value: String,
    },
    Trigger(String),
    Service(Verb, String),
    ClassStart(String),
    /// A line that sets up Android rather than the hardware (SELinux labels, mounts, Android programs, …), or a
    /// command Android's init does not know: its first word.
    NotOurs(String),
}

fn mode(s: &str) -> Result<u32, String> {
    u32::from_str_radix(s, 8).ok().filter(|m| *m <= 0o7777).ok_or_else(|| format!("bad mode {s}"))
}

/// One block line → a step. `expand` replaces `${…}` (None: a property with neither value nor default, an error,
/// as Android's init has it). The line comes from a vendor file: malformed lines are errors, never panics.
pub fn step(line: &[String], expand: &dyn Fn(&str) -> Option<String>) -> Result<Step, String> {
    let (cmd, rest) = line.split_first().ok_or("empty line")?;
    let args: Vec<String> = rest
        .iter()
        .map(|a| expand(a).ok_or_else(|| format!("{cmd}: {a}: a property in it is not set")))
        .collect::<Result<_, _>>()?;
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let bad = || format!("{cmd}: unexpected arguments {}", rest.join(" "));
    Ok(match (cmd.as_str(), a.as_slice()) {
        ("write", [p, v]) => Step::Write { path: p.to_string(), value: v.to_string() },
        // mkdir <path> [mode] [owner] [group] [encryption=… key=…]: the options after the group are fscrypt's
        // (Lumen encrypts /data itself, D59).
        ("mkdir", [p, more @ ..]) => {
            let plain: Vec<&&str> = more.iter().filter(|w| !w.contains('=')).collect();
            match plain.as_slice() {
                [] => Step::Mkdir { path: p.to_string(), mode: 0o755, user: None, group: None },
                [m] => Step::Mkdir { path: p.to_string(), mode: mode(m)?, user: None, group: None },
                [m, u] => Step::Mkdir { path: p.to_string(), mode: mode(m)?, user: Some(u.to_string()), group: None },
                [m, u, g] => Step::Mkdir {
                    path: p.to_string(),
                    mode: mode(m)?,
                    user: Some(u.to_string()),
                    group: Some(g.to_string()),
                },
                _ => return Err(bad()),
            }
        }
        // chown [-h] <user> [<group>] <path>: Android's init never follows a last symlink either way.
        ("chown", ["-h", more @ ..]) | ("chown", more) => match more {
            [u, p] => Step::Chown { user: u.to_string(), group: None, path: p.to_string() },
            [u, g, p] => Step::Chown { user: u.to_string(), group: Some(g.to_string()), path: p.to_string() },
            _ => return Err(bad()),
        },
        ("chmod", [m, p]) => Step::Chmod { mode: mode(m)?, path: p.to_string() },
        ("symlink", [t, l]) => Step::Symlink { target: t.to_string(), link: l.to_string() },
        ("rm", [p]) => Step::Rm(p.to_string()),
        ("rmdir", [p]) => Step::Rmdir(p.to_string()),
        ("copy", [f, t]) => Step::Copy { from: f.to_string(), to: t.to_string() },
        ("insmod", ["-f", p, params @ ..]) => {
            Step::Insmod { force: true, path: p.to_string(), params: params.join(" ") }
        }
        ("insmod", [p, params @ ..]) => Step::Insmod { force: false, path: p.to_string(), params: params.join(" ") },
        ("setprop", [n, v]) => Step::Setprop { name: n.to_string(), value: v.to_string() },
        ("trigger", [e]) => Step::Trigger(e.to_string()),
        ("start", [s]) => Step::Service(Verb::Start, s.to_string()),
        ("stop", [s]) => Step::Service(Verb::Stop, s.to_string()),
        ("restart", [s, ..]) => Step::Service(Verb::Restart, s.to_string()),
        ("enable", [s]) => Step::Service(Verb::Enable, s.to_string()),
        ("class_start", [c]) => Step::ClassStart(c.to_string()),
        (
            "write" | "chmod" | "symlink" | "rm" | "rmdir" | "copy" | "insmod" | "setprop" | "trigger" | "start"
            | "stop" | "restart" | "enable" | "class_start" | "mkdir",
            _,
        ) => return Err(bad()),
        (other, _) => Step::NotOurs(other.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{Scripts, words};

    #[test]
    fn what_a_block_starts_by_name_is_read_for_its_own_event_only() {
        let w = |l: &str| l.split_whitespace().map(String::from).collect::<Vec<_>>();
        let a = Action {
            triggers: vec!["charger".into()],
            commands: vec![
                w("start gauge"),
                w("write /x 1"),
                w("start"),
                w("start a b"),
                w("restart no"),
                w("start two"),
            ],
        };
        assert_eq!(a.starts_on("charger").collect::<Vec<_>>(), ["gauge", "two"]);
        assert_eq!(a.starts_on("boot").count(), 0);
    }

    #[test]
    fn platform_data_lines_are_mkdirs() {
        assert!(crate::BOOT_EVENTS.contains(&crate::POST_FS_DATA));
        for l in crate::PLATFORM_DATA {
            let line: Vec<String> = l.split_whitespace().map(String::from).collect();
            assert!(matches!(step(&line, &|s| Some(s.to_string())), Ok(Step::Mkdir { mode: 0o771, .. })), "{l}");
        }
    }

    fn actions(rc: &str) -> Vec<Action> {
        let mut s = Scripts::default();
        s.parse("t.rc", rc);
        s.actions
    }

    #[test]
    fn triggers_as_android_reads_them() {
        let a = actions(
            "on boot\n x\non property:a=1\n x\non property:a=1 && property:b=*\n x\n\
             on post-fs-data && property:c=yes\n x\non property:e=\"\"\n x\n",
        );
        let props = |n: &str| match n {
            "b" => Some("on".to_string()),
            "c" => Some("yes".to_string()),
            "z" => Some(String::new()),
            _ => None,
        };
        let none = |_: &str| None;
        assert!(a[0].on_event("boot", &none) && !a[0].on_event("init", &none));
        assert!(!a[0].on_set("a", "1", &props) && !a[0].holds_at_boot(&props), "events only on their event");
        assert!(a[1].on_set("a", "1", &none) && !a[1].on_set("a", "2", &none) && !a[1].on_set("b", "1", &none));
        assert!(a[2].on_set("a", "1", &props), "b is set");
        assert!(!a[2].on_set("a", "1", &none), "`*` needs a value on the other property");
        assert!(a[2].on_set("b", "", &|n| (n == "a").then(|| "1".to_string())), "`*` on the set one: any value");
        assert!(a[3].on_event("post-fs-data", &props) && !a[3].on_event("post-fs-data", &none));
        assert!(!a[3].on_set("c", "yes", &props), "a block with an event never runs on a property alone");
        assert!(a[4].on_set("e", "", &none) && a[4].holds_at_boot(&none), "\"\" is the empty value");
        assert!(a[1].holds_at_boot(&|_| Some("1".to_string())) && !a[1].holds_at_boot(&none));
    }

    fn st(line: &str) -> Result<Step, String> {
        let p = |n: &str| match n {
            "ro.vendor.wlan.gen" => Some("gen2".to_string()),
            _ => None,
        };
        step(&words(line), &|s| crate::props::expand(s, &p))
    }

    #[test]
    fn steps_of_the_vendor_lines() {
        assert_eq!(
            st("insmod /vendor/lib/modules/wlan_drv_${ro.vendor.wlan.gen}.ko"),
            Ok(Step::Insmod { force: false, path: "/vendor/lib/modules/wlan_drv_gen2.ko".into(), params: "".into() })
        );
        assert_eq!(
            st("insmod -f /m.ko a=1 b=2"),
            Ok(Step::Insmod { force: true, path: "/m.ko".into(), params: "a=1 b=2".into() })
        );
        assert_eq!(
            st(r#"write /proc/perfmgr/x "0 0 5 0""#),
            Ok(Step::Write { path: "/proc/perfmgr/x".into(), value: "0 0 5 0".into() })
        );
        assert_eq!(
            st("mkdir /data/vendor/wifi 0770 wifi wifi encryption=Require"),
            Ok(Step::Mkdir {
                path: "/data/vendor/wifi".into(),
                mode: 0o770,
                user: Some("wifi".into()),
                group: Some("wifi".into())
            })
        );
        assert_eq!(st("mkdir /d"), Ok(Step::Mkdir { path: "/d".into(), mode: 0o755, user: None, group: None }));
        assert_eq!(st("chown -h system /x"), Ok(Step::Chown { user: "system".into(), group: None, path: "/x".into() }));
        assert_eq!(st("chmod 0660 /x"), Ok(Step::Chmod { mode: 0o660, path: "/x".into() }));
        assert_eq!(st("setprop a.b \"\""), Ok(Step::Setprop { name: "a.b".into(), value: "".into() }));
        assert_eq!(st("restart vendor.x"), Ok(Step::Service(Verb::Restart, "vendor.x".into())));
        assert_eq!(st("class_start early_hal"), Ok(Step::ClassStart("early_hal".into())));
        assert_eq!(st("restorecon_recursive /mnt/vendor/nvcfg"), Ok(Step::NotOurs("restorecon_recursive".into())));
        assert_eq!(st("mount debugfs debugfs /sys/kernel/debug"), Ok(Step::NotOurs("mount".into())));
    }

    #[test]
    fn broken_lines_are_errors() {
        for l in [
            "",
            "write /x",
            "write /x a b",
            "chmod 9999 /x",
            "chmod 0660",
            "chmod 077777 /x",
            "mkdir /x 08",
            "mkdir /x 0755 a b c",
            "chown",
            "chown a b c d",
            "insmod",
            "setprop a",
            "start",
            "write /x ${unset}",
            "write /x ${open",
            "symlink /a",
        ] {
            assert!(st(l).is_err(), "{l:?} → {:?}", st(l));
        }
    }
}
