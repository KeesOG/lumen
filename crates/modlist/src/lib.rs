//! Which kernel modules to load at boot and in which order (AUDIT U3). On phones with Google's generic kernel
//! the drivers for storage, display and touch are modules, shipped in the `vendor_boot` ramdisk and on
//! `vendor_dlkm` with the lists depmod writes beside them:
//!
//! - `modules.load`: the modules to load at boot, in order (one file name a line).
//! - `modules.dep`: `<path>: <path of each module it needs>`.
//! - `modules.softdep`: `softdep <name> pre: <names> post: <names>`, wanted before or after, when present.
//! - `modules.blocklist`: `blocklist <name>`, never loaded by its own entry (still loaded when another needs it).
//! - `modules.options`: `options <name> <parameters>`.
//!
//! The rules are the ones Android's first stage follows (AOSP `libmodprobe`), since the vendor wrote the lists
//! for it. The lists are the vendor's (foreign): odd lines are skipped, loops and endless chains end, no panic.
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::collections::{HashMap, HashSet};

/// The longest chain of modules needing modules that is followed; longer is a broken list.
const MAX_DEPTH: usize = 64;

/// A module's name as the kernel knows it, from a path or file name: no directory, no `.ko`, `-` reads as `_`.
pub fn name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(".ko").unwrap_or(file).replace('-', "_")
}

/// The text of the five lists of one module directory; a missing list is empty.
#[derive(Debug, Default, Clone)]
pub struct Lists<'a> {
    pub load: &'a str,
    pub dep: &'a str,
    pub softdep: &'a str,
    pub blocklist: &'a str,
    pub options: &'a str,
    /// The kernel command line: a word `<module>.<parameter>=<value>` on it is a parameter of that module (the
    /// kernel applies such words to built-in drivers only; for a module whoever loads it passes them on).
    pub cmdline: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The module file: as `modules.dep` gives it when that is a full path, else under the directory.
    pub path: String,
    /// Its parameters from `modules.options` and the kernel command line, or empty.
    pub options: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Load these, in this order.
    pub steps: Vec<Step>,
    /// Entries not loaded, and why.
    pub skipped: Vec<String>,
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'))
}

struct Known<'a> {
    dir: &'a str,
    /// name → (path, the paths it needs, nearest first).
    deps: HashMap<String, (&'a str, Vec<&'a str>)>,
    pre: HashMap<String, Vec<String>>,
    post: HashMap<String, Vec<String>>,
    options: HashMap<String, String>,
    done: HashSet<String>,
    plan: Plan,
}

impl Known<'_> {
    fn load(&mut self, module: &str, depth: usize) {
        if self.done.contains(module) {
            return;
        }
        let Some((path, needs)) = self.deps.get(module).cloned() else {
            return self.plan.skipped.push(format!("{module}: not in modules.dep"));
        };
        if depth >= MAX_DEPTH {
            return self.plan.skipped.push(format!("{module}: needed through more than {MAX_DEPTH} modules"));
        }
        // Marked first: a module that (wrongly) needs itself through others is loaded once, not followed for ever.
        self.done.insert(module.to_string());
        let next = depth.saturating_add(1);
        for soft in self.pre.get(module).cloned().unwrap_or_default() {
            if self.deps.contains_key(&soft) {
                self.load(&soft, next);
            }
        }
        // The deepest need is written last and loaded first.
        for need in needs.iter().rev() {
            self.load(&name(need), next);
        }
        let path = if path.starts_with('/') { path.to_string() } else { format!("{}/{path}", self.dir) };
        let options = self.options.get(module).cloned().unwrap_or_default();
        self.plan.steps.push(Step { path, options });
        for soft in self.post.get(module).cloned().unwrap_or_default() {
            if self.deps.contains_key(&soft) {
                self.load(&soft, next);
            }
        }
    }
}

/// The modules of directory `dir` to load at boot, in order.
pub fn plan(dir: &str, lists: &Lists) -> Plan {
    let mut k = Known {
        dir: dir.trim_end_matches('/'),
        deps: HashMap::new(),
        pre: HashMap::new(),
        post: HashMap::new(),
        options: HashMap::new(),
        done: HashSet::new(),
        plan: Plan::default(),
    };
    for l in lines(lists.dep) {
        if let Some((path, needs)) = l.split_once(':') {
            let path = path.trim();
            if !path.is_empty() {
                k.deps.insert(name(path), (path, needs.split_whitespace().collect()));
            }
        }
    }
    for l in lines(lists.softdep) {
        let mut w = l.split_whitespace();
        let (Some("softdep"), Some(module)) = (w.next(), w.next()) else { continue };
        let module = name(module);
        let mut before = true;
        for word in w {
            match word {
                "pre:" => before = true,
                "post:" => before = false,
                other => {
                    let list = if before { &mut k.pre } else { &mut k.post };
                    list.entry(module.clone()).or_default().push(name(other));
                }
            }
        }
    }
    for l in lines(lists.options) {
        if let Some(rest) = l.strip_prefix("options").map(str::trim_start)
            && let Some((module, options)) = rest.split_once(char::is_whitespace)
        {
            k.options.insert(name(module), options.trim().to_string());
        }
    }
    for word in lists.cmdline.split_whitespace() {
        // The bootloader's own words (`androidboot.x=y`) are no module's.
        if let Some((key, value)) = word.split_once('=')
            && let Some((module, parameter)) = key.split_once('.')
            && module != "androidboot"
            && !module.is_empty()
            && !parameter.is_empty()
        {
            let all = k.options.entry(name(module)).or_default();
            if !all.is_empty() {
                all.push(' ');
            }
            all.push_str(&format!("{parameter}={value}"));
        }
    }
    let blocked: HashSet<String> = lines(lists.blocklist)
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            (w.next() == Some("blocklist")).then(|| w.next()).flatten().map(name)
        })
        .collect();
    for entry in lines(lists.load) {
        let module = name(entry);
        if blocked.contains(&module) {
            k.plan.skipped.push(format!("{module}: on the vendor's blocklist"));
        } else {
            k.load(&module, 0);
        }
    }
    k.plan
}

/// A folder name's page size mark: the modules of a kernel with 16 KiB (or 64 KiB) pages sit in a folder that
/// ends this way.
fn page_mark(folder: &str) -> &'static str {
    ["_16k", "_64k"].into_iter().find(|m| folder.ends_with(m)).unwrap_or("")
}

/// The first two numbers of a kernel release or a folder named after one (`6.1.172-android14…` → 6, 1).
fn major_minor(text: &str) -> Option<(u32, u32)> {
    let number = |s: &str| -> Option<u32> {
        let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        s.get(..end)?.parse().ok()
    };
    let (major, rest) = text.split_once('.')?;
    Some((major.parse().ok()?, number(rest)?))
}

/// Which of the folders in the ramdisk's module directory hold the running kernel's modules, in the order to try
/// them; the directory itself comes after them (not in the answer). Android's first-stage rule: a folder named
/// exactly after the kernel release (plus the page size mark) is the only one; else every folder whose name starts
/// with the release's `major.minor` and carries the same page size mark, sorted. `folders` are the vendor's names.
pub fn first_stage_folders(folders: &[&str], release: &str, page_size: usize) -> Vec<String> {
    let mark = match page_size {
        16384 => "_16k",
        65536 => "_64k",
        _ => "",
    };
    let exact = format!("{release}{mark}");
    if folders.contains(&exact.as_str()) {
        return vec![exact];
    }
    let version = major_minor(release);
    let mut found: Vec<String> = folders
        .iter()
        .filter(|f| page_mark(f) == mark && version.is_some() && major_minor(f) == version)
        .map(|f| f.to_string())
        .collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(p: &Plan) -> Vec<String> {
        p.steps.iter().map(|s| name(&s.path)).collect()
    }

    #[test]
    fn needs_come_first_deepest_first_each_once() {
        let lists = Lists {
            load: "touch.ko\nufs-host.ko\n# a comment\n\ntouch.ko\n",
            dep: "touch.ko: i2c-bus.ko clk.ko\nufs-host.ko: /vendor/lib/modules/phy.ko clk.ko\ni2c-bus.ko: clk.ko\n\
                  clk.ko:\n/vendor/lib/modules/phy.ko:\n",
            options: "options ufs_host quirks=3 fast\n",
            ..Lists::default()
        };
        let p = plan("/lib/modules/", &lists);
        assert_eq!(order(&p), ["clk", "i2c_bus", "touch", "phy", "ufs_host"]);
        assert_eq!(p.steps[0].path, "/lib/modules/clk.ko");
        assert_eq!(p.steps[3].path, "/vendor/lib/modules/phy.ko");
        assert_eq!((p.steps[4].options.as_str(), p.steps[0].options.as_str()), ("quirks=3 fast", ""));
        assert!(p.skipped.is_empty());
    }

    #[test]
    fn parameters_on_the_kernel_command_line() {
        let lists = Lists {
            load: "exynos-drm.ko
clk.ko
",
            dep: "exynos-drm.ko:
clk.ko:
",
            options: "options exynos_drm panel=1
",
            cmdline: "console=ttyS0 exynos_drm.load_sequential=1 androidboot.slot_suffix=_a clk.x=2 clk.y=a=b .z=1 q.=1",
            ..Lists::default()
        };
        let p = plan("/m", &lists);
        assert_eq!(p.steps[0].options, "panel=1 load_sequential=1");
        assert_eq!(p.steps[1].options, "x=2 y=a=b");
    }

    #[test]
    fn the_running_kernels_folder() {
        // From the corpus: Fairphone 5 (`5.4-gki` beside the directory's own list), Pixel 9 (a 16 KiB folder).
        assert_eq!(first_stage_folders(&["5.4-gki"], "5.4.233-qgki-g1234", 4096), ["5.4-gki"]);
        assert!(first_stage_folders(&["5.4-gki"], "5.10.1", 4096).is_empty());
        let p9 = ["6.1.172-android14-11-g685790ab5382-ab16614533_16k"];
        assert!(first_stage_folders(&p9, "6.1.172-android14-11-g685790ab5382-ab16614533", 4096).is_empty());
        assert_eq!(first_stage_folders(&p9, "6.1.172-android14-11-g685790ab5382-ab16614533", 16384), p9);
        assert_eq!(first_stage_folders(&["6.1-b", "6.1-a", "6.6-a", "6.1-a_16k"], "6.1.99", 4096), ["6.1-a", "6.1-b"]);
        assert_eq!(first_stage_folders(&["6.1-a", "6.1.99"], "6.1.99", 4096), ["6.1.99"]);
        for junk in ["", ".", "6", "6.", "x.y", "99999999999.1", "\0"] {
            assert!(first_stage_folders(&[junk], junk, 4096).iter().all(|f| f == junk));
            let _ = first_stage_folders(&["6.1"], junk, 0);
        }
    }

    #[test]
    fn soft_needs_and_the_blocklist() {
        let lists = Lists {
            load: "tee.ko\ntest-driver.ko\nmissing.ko\n",
            dep: "tee.ko:\nipc.ko:\nlog.ko:\ntest-driver.ko:\nuser.ko: test-driver.ko\n",
            softdep: "softdep tee pre: ipc not-shipped post: log\nbroken line\nsoftdep\n",
            blocklist: "blocklist test_driver\nblocklist\nnonsense here\n",
            ..Lists::default()
        };
        let p = plan("/m", &lists);
        assert_eq!(order(&p), ["ipc", "tee", "log"]);
        assert_eq!(p.skipped, ["test_driver: on the vendor's blocklist", "missing: not in modules.dep"]);
        // A blocked module is still loaded for a module that needs it.
        let p = plan("/m", &Lists { load: "user.ko\n", ..lists });
        assert_eq!(order(&p), ["test_driver", "user"]);
    }

    #[test]
    fn loops_and_endless_chains_end() {
        let lists = Lists { load: "a.ko\n", dep: "a.ko: b.ko\nb.ko: c.ko\nc.ko: a.ko\n", ..Lists::default() };
        assert_eq!(order(&plan("/m", &lists)), ["c", "b", "a"]);
        let lists =
            Lists { load: "a.ko\n", dep: "a.ko: a.ko\n", softdep: "softdep a pre: a post: a\n", ..Lists::default() };
        assert_eq!(order(&plan("/m", &lists)), ["a"]);
        // A chain of 1000 modules: the first MAX_DEPTH are planned, the rest named as skipped, no stack overflow.
        let dep: String = (0..1000).map(|i| format!("m{i}.ko: m{}.ko\n", i + 1)).collect();
        let p = plan("/m", &Lists { load: "m0.ko\n", dep: &dep, ..Lists::default() });
        assert_eq!(p.steps.len(), MAX_DEPTH);
        assert_eq!(p.skipped.len(), 1);
        // Bytes that are no list at all.
        let junk = "\0\u{1}: : :\n:::\noptions\nsoftdep x pre: post: pre:\n";
        let _ =
            plan("", &Lists { load: junk, dep: junk, softdep: junk, blocklist: junk, options: junk, cmdline: junk });
    }
}
