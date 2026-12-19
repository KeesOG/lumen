//! Vendor edge (D78): the vendor's kernel modules (AUDIT U3). On phones with Google's generic kernel the drivers
//! for storage, display and touch are modules. The bootloader hands the kernel the vendor's ramdisk with Lumen's
//! right after it, so the vendor's `/lib/modules` (the files and the lists depmod wrote) is in the root beside
//! `/init`; more sit on the `*_dlkm` partitions. What to load and in which order is `modlist`'s (Android's
//! first-stage rules, since the vendor wrote the lists for them); this module reads the files and loads.

use std::fs;

const BASE: &str = "/lib/modules";

/// What loading the modules of one directory came to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub loaded: usize,
    pub already: usize,
    pub failed: Vec<String>,
    pub skipped: Vec<String>,
}

impl Outcome {
    fn line(&self, dir: &str, ms: f64) -> String {
        let first = |what: &str, list: &[String]| match list.first() {
            Some(f) => format!(", {} {what} (first: {f})", list.len()),
            None => String::new(),
        };
        format!(
            "{dir}: {} loaded, {} already there{}{} ({ms:.1} ms)",
            self.loaded,
            self.already,
            first("failed", &self.failed),
            first("skipped", &self.skipped)
        )
    }
}

/// The kernel's page size (AT_PAGESZ of this process); 4096 when it cannot be read.
fn page_size() -> usize {
    const AT_PAGESZ: u64 = 6;
    let auxv = fs::read("/proc/self/auxv").unwrap_or_default();
    auxv.as_chunks::<16>()
        .0
        .iter()
        .find_map(|pair| {
            let (key, value) = pair.split_first_chunk::<8>()?;
            let value = u64::from_ne_bytes(*value.first_chunk::<8>()?);
            (u64::from_ne_bytes(*key) == AT_PAGESZ).then(|| usize::try_from(value).ok()).flatten()
        })
        .unwrap_or(4096)
}

/// Loads what `dir`'s `modules.load` names, with `load` doing one module (path, parameters; Ok(false) = it was
/// there already). None when the directory has no load list. One module that fails does not stop the rest: the
/// vendor's list also names drivers for hardware a given model lacks.
pub fn load_dir(
    dir: &str,
    cmdline: &str,
    mut load: impl FnMut(&str, &str) -> std::io::Result<bool>,
) -> Option<Outcome> {
    let text = |f: &str| fs::read_to_string(format!("{dir}/{f}")).unwrap_or_default();
    let list = fs::read_to_string(format!("{dir}/modules.load")).ok()?;
    let (dep, softdep, blocklist, options) =
        (text("modules.dep"), text("modules.softdep"), text("modules.blocklist"), text("modules.options"));
    let lists =
        modlist::Lists { load: &list, dep: &dep, softdep: &softdep, blocklist: &blocklist, options: &options, cmdline };
    let plan = modlist::plan(dir, &lists);
    let mut out = Outcome { skipped: plan.skipped, ..Outcome::default() };
    for step in &plan.steps {
        match load(&step.path, &step.options) {
            Ok(true) => out.loaded = out.loaded.saturating_add(1),
            Ok(false) => out.already = out.already.saturating_add(1),
            Err(e) => out.failed.push(format!("{}: {e}", modlist::name(&step.path))),
        }
    }
    Some(out)
}

fn kernel_load(path: &str, parameters: &str) -> std::io::Result<bool> {
    lsys::load_module_with(path, parameters, false)
}

/// The modules in the ramdisk, before storage (the storage driver is one of them): the folder of the running
/// kernel, else the directory itself. Returns log lines and how many modules are in the kernel through it.
pub fn first_stage() -> (Vec<String>, usize) {
    let Ok(dir) = fs::read_dir(BASE) else { return (Vec::new(), 0) };
    let folders: Vec<String> = dir
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let mut lines = Vec::new();
    let tried = modlist::first_stage_folders(&folders, release.trim(), page_size());
    for dir in tried.iter().map(|f| format!("{BASE}/{f}")).chain([BASE.to_string()]) {
        let t = lsys::now_ns();
        let Some(out) = load_dir(&dir, &cmdline, kernel_load) else { continue };
        lines.push(out.line(&dir, lsys::ms(lsys::now_ns() - t)));
        let n = out.loaded.saturating_add(out.already);
        if n > 0 {
            return (lines, n);
        }
    }
    (lines, 0)
}

/// The modules on the partitions, after storage: the load lists of `vendor_dlkm` and `odm_dlkm`, and of `vendor`
/// when it has its own (each directory once: on many phones `/vendor/lib/modules` is a link to `vendor_dlkm`'s).
pub fn partitions() -> Vec<String> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let mut seen = Vec::new();
    let mut lines = Vec::new();
    for dir in ["/vendor_dlkm/lib/modules", "/odm_dlkm/lib/modules", "/vendor/lib/modules"] {
        let Ok(real) = fs::canonicalize(dir) else { continue };
        if seen.contains(&real) {
            continue;
        }
        let t = lsys::now_ns();
        if let Some(out) = load_dir(dir, &cmdline, kernel_load) {
            lines.push(out.line(dir, lsys::ms(lsys::now_ns() - t)));
        }
        seen.push(real);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directorys_list_is_loaded_in_order_and_a_failure_does_not_stop_it() {
        let dir = std::env::temp_dir().join(format!("lumen-kmods-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        assert_eq!(load_dir(d, "", |_, _| Ok(true)), None, "no list: nothing to do");
        fs::write(dir.join("modules.load"), "ufs.ko\ntouch.ko\ngone.ko\nold.ko\n").unwrap();
        fs::write(dir.join("modules.dep"), "ufs.ko: phy.ko\nphy.ko:\ntouch.ko:\nold.ko:\n").unwrap();
        fs::write(dir.join("modules.options"), "options ufs fast=1\n").unwrap();
        let mut asked = Vec::new();
        let out = load_dir(d, "console=x touch.rate=120", |path, parameters| {
            asked.push((path.rsplit('/').next().unwrap().to_string(), parameters.to_string()));
            match asked.len() {
                3 => Err(std::io::Error::from_raw_os_error(19)),
                4 => Ok(false),
                _ => Ok(true),
            }
        })
        .unwrap();
        let want = [("phy.ko", ""), ("ufs.ko", "fast=1"), ("touch.ko", "rate=120"), ("old.ko", "")];
        assert_eq!(asked, want.map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!((out.loaded, out.already, out.failed.len()), (2, 1, 1));
        assert!(out.failed[0].starts_with("touch: "));
        assert_eq!(out.skipped, ["gone: not in modules.dep"]);
        assert!(out.line("/m", 1.0).starts_with("/m: 2 loaded, 1 already there, 1 failed (first: touch: "));
        fs::remove_dir_all(&dir).unwrap();
        assert!(page_size().is_power_of_two());
    }
}
