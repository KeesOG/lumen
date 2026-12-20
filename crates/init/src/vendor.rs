//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! What the phone's essential vendor drivers (the GPU's EGL/GLES blobs) need before they load, written by Lumen
//! itself (D14; no Android tools or services):
//!
//! - `/apex`: the bionic runtime (linker, libc) and the VNDK version the vendor was built against, bound from the
//!   system image's flattened APEX directories.
//! - `/linkerconfig/ld.config.txt`: linker namespaces in which Lumen programs are *vendor-class*: their search path
//!   is the vendor's, VNDK libraries come from the VNDK APEX, and only the phone's LLNDK list comes from /system.
//! - Firmware: the kernel's user-helper requests (`SUBSYSTEM=firmware`) answered from the vendor's own
//!   `firmware_directories`, after storage is mounted.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Condvar, Mutex};

const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_NOEXEC: u64 = 8;
const MS_BIND: u64 = 4096;

/// Where flattened APEX directories live in a system tree, in search order.
const APEX_DIRS: [&str; 3] = ["/system/apex", "/system/system_ext/apex", "/system_ext/apex"];

/// Directories Lumen programs that load vendor drivers run from.
#[cfg(feature = "dev")]
pub const PROGRAM_DIRS: [&str; 2] = ["/lumen/bin/", "/tmp/lumen/"];
/// A release build has no world-writable program directory (D42).
#[cfg(not(feature = "dev"))]
pub const PROGRAM_DIRS: [&str; 1] = ["/lumen/bin/"];
/// The linker's permitted paths for Lumen's programs: /tmp/lumen (where the bridge puts pushed programs) only in a
/// dev build.
const LUMEN_PATHS: &str = if cfg!(feature = "dev") { "/lumen:/tmp/lumen" } else { "/lumen" };

/// The vendor's own programs (its HAL services: composer, allocator): the same vendor world, as Android's linker
/// config gives `/vendor/bin` and `/odm/bin` its `[vendor]` section. Without this they match no section and bionic
/// falls back to /system/lib first: the system's libraries instead of the vendor's VNDK ones.
pub const VENDOR_BIN_DIRS: [&str; 2] = ["/vendor/bin/", "/odm/bin/"];

/// A property from Android-style `key=value` files (first file that has it wins).
pub fn prop(files: &[&str], key: &str) -> Option<String> {
    files.iter().find_map(|f| {
        fs::read_to_string(f)
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('=').map(|v| v.trim().to_string()))
    })
}

fn find_apex(name: &str) -> Option<String> {
    APEX_DIRS.iter().map(|d| format!("{d}/{name}")).find(|p| Path::new(&format!("{p}/apex_manifest.pb")).exists())
}

/// The linker configuration. `llndk` = the libraries the system provides to vendor code (the phone's list);
/// `apexes` = the active vendor APEXes: each gets its own section, in which its programs (`/apex/<name>/bin/`)
/// find its own libraries first and then the same vendor world (as Android gives each APEX its own namespace).
pub fn ld_config(vndk: &str, llndk: &[String], apexes: &[String]) -> String {
    let mut dirs: String = PROGRAM_DIRS.iter().chain(&VENDOR_BIN_DIRS).map(|d| format!("dir.lumen = {d}\n")).collect();
    for (i, n) in apexes.iter().enumerate() {
        dirs += &format!("dir.apex{i} = /apex/{n}/bin/\n");
    }
    let mut out =
        format!("# Lumen linker namespaces, written by lumen-init (vendor-class programs; VNDK v{vndk}).\n{dirs}");
    out += &section("lumen", None, vndk, llndk);
    for (i, n) in apexes.iter().enumerate() {
        out += &section(&format!("apex{i}"), Some(n), vndk, llndk);
    }
    out
}

/// One section: `default` (the program) and `sphal` (where libvndksupport loads HAL modules such as gralloc) see
/// the vendor world (an APEX's own libraries first): vendor paths, VNDK through `vndk`, LLNDK from `system`.
fn section(name: &str, apex: Option<&str>, vndk: &str, llndk: &[String]) -> String {
    let ll = llndk.join(":");
    let (own, own_dir) = match apex {
        Some(a) => (format!("/apex/{a}/${{LIB}}:"), format!(":/apex/{a}")),
        None => (String::new(), String::new()),
    };
    let vendor_ns = |ns: &str| {
        format!(
            "namespace.{ns}.isolated = true\n\
             namespace.{ns}.search.paths = {own}/odm/${{LIB}}:/vendor/${{LIB}}\n\
             namespace.{ns}.permitted.paths = /odm:/vendor:{LUMEN_PATHS}{own_dir}\n\
             namespace.{ns}.links = vndk,system\n\
             namespace.{ns}.link.vndk.allow_all_shared_libs = true\n\
             namespace.{ns}.link.system.shared_libs = {ll}\n"
        )
    };
    format!(
        "\n\
         [{name}]\n\
         additional.namespaces = sphal,vndk,system\n\
         {default}\
         namespace.sphal.visible = true\n\
         {sphal}\
         namespace.vndk.isolated = true\n\
         namespace.vndk.visible = true\n\
         namespace.vndk.search.paths = /apex/com.android.vndk.v{vndk}/${{LIB}}\n\
         namespace.vndk.permitted.paths = /odm/${{LIB}}/hw:/odm/${{LIB}}/egl:/vendor/${{LIB}}/hw:/vendor/${{LIB}}/egl\n\
         namespace.vndk.links = sphal,system\n\
         namespace.vndk.link.sphal.allow_all_shared_libs = true\n\
         namespace.vndk.link.system.shared_libs = {ll}\n\
         namespace.system.isolated = false\n\
         namespace.system.search.paths = /system/${{LIB}}:/apex/com.android.runtime/${{LIB}}/bionic\n",
        default = vendor_ns("default"),
        sphal = vendor_ns("sphal"),
    )
}

/// Property files in load order (the first value of a name wins, as for Android's ro.*): the vendor's world first.
const PROP_FILES: [&str; 7] = [
    "/vendor/default.prop",
    "/vendor/build.prop",
    "/odm/etc/build.prop",
    "/vendor/odm/etc/build.prop",
    "/system/build.prop",
    "/system/etc/prop.default",
    "/product/build.prop",
];

/// Writes /dev/__properties__ from the boot parameters and the partitions' property files; returns the count.
fn write_properties() -> io::Result<usize> {
    let mut area = props::Area::new();
    let mut n = 0;
    for (k, v) in props::boot_props(&props::boot::handover()) {
        n += usize::from(area.add(&k, &v));
    }
    for f in PROP_FILES {
        for (k, v) in props::parse_prop_file(&fs::read_to_string(f).unwrap_or_default()) {
            n += usize::from(area.add(&k, &v));
        }
    }
    // bionic speaks the request format of init's property service (SETPROP2) when the area says so.
    n += usize::from(area.add("ro.property_service.version", "2"));
    use std::os::unix::fs::PermissionsExt;
    let tmp = "/dev/__properties__.new";
    fs::write(tmp, area.bytes())?;
    fs::set_permissions(tmp, fs::Permissions::from_mode(0o444))?;
    fs::rename(tmp, "/dev/__properties__")?;
    Ok(n)
}

/// Makes the control groups the vendor's scripts, HALs and drivers expect ([`vendorrc::cgroups`], D113): each
/// hierarchy mounted, its groups made (a `cpuset` group gets every processor and memory node, as Android's init
/// copies them), all of it given to Android's `system` user where the phone knows one. Returns the line to log.
pub fn control_groups(scripts: &vendorrc::Scripts, names: &vendorrc::Names) -> String {
    use std::os::unix::fs::PermissionsExt;
    let plan = vendorrc::cgroups::plan(&fs::read_to_string("/proc/cgroups").unwrap_or_default(), scripts);
    let system = names.id("system");
    let (mut made, mut failed) = (vec![], vec![]);
    for h in &plan {
        let mounted = fs::create_dir_all(h.path).and_then(|()| {
            lsys::mount_fs(
                "none",
                h.path,
                h.fstype,
                MS_NOSUID | MS_NODEV | MS_NOEXEC,
                if h.fstype == "cgroup" { h.controller } else { "" },
            )
        });
        if let Err(e) = mounted {
            failed.push(format!("{}: {e}", h.path));
            continue;
        }
        let give = |dir: &Path| {
            for f in [dir.to_path_buf(), dir.join("tasks"), dir.join("cgroup.procs")] {
                if let Some(id) = system {
                    let _ = std::os::unix::fs::chown(&f, Some(id), Some(id));
                }
                if f != dir {
                    let _ = fs::set_permissions(&f, fs::Permissions::from_mode(0o664));
                }
            }
        };
        give(Path::new(h.path));
        let mut groups = 0usize;
        for g in &h.groups {
            let dir = Path::new(h.path).join(g);
            if let Err(e) = fs::create_dir(&dir) {
                failed.push(format!("{}: {e}", dir.display()));
                continue;
            }
            // A new cpuset group runs nothing until it has processors and memory: its parent's.
            for f in ["cpus", "mems"].iter().filter(|_| h.controller == "cpuset") {
                let parent = dir.parent().map_or_else(|| Path::new(h.path).to_path_buf(), Path::to_path_buf);
                if let Ok(v) = fs::read_to_string(parent.join(f)) {
                    let _ = fs::write(dir.join(f), v.trim());
                }
            }
            give(&dir);
            groups += 1;
        }
        made.push(format!("{} at {} ({groups} groups)", h.controller, h.path));
    }
    let failed = if failed.is_empty() { String::new() } else { format!("; failed: {}", failed.join("; ")) };
    if made.is_empty() && failed.is_empty() {
        return "control groups: none to make (the kernel offers no controller that is free)".into();
    }
    format!("control groups: {}{failed}", made.join(", "))
}

/// Writes the property area, binds the APEXes, writes the linker configuration; one summary line.
pub fn setup() -> io::Result<String> {
    let nprops = write_properties()?;
    let props = ["/vendor/build.prop", "/vendor/default.prop"];
    let vndk = prop(&props, "ro.vndk.version").ok_or_else(|| io::Error::other("vendor declares no ro.vndk.version"))?;
    let names = ["com.android.runtime".to_string(), format!("com.android.vndk.v{vndk}")];
    let found = names
        .iter()
        .map(|n| {
            find_apex(n).map(|p| (n, p)).ok_or_else(|| io::Error::other(format!("APEX {n}: not in {APEX_DIRS:?}")))
        })
        .collect::<io::Result<Vec<_>>>()?;
    fs::create_dir_all("/apex")?;
    lsys::mount_fs("tmpfs", "/apex", "tmpfs", MS_NOSUID | MS_NODEV | MS_NOEXEC, "mode=0755")?;
    for (n, p) in &found {
        let dst = format!("/apex/{n}");
        fs::create_dir(&dst)?;
        lsys::mount_fs(p, &dst, "", MS_BIND, "")?;
    }
    // The vendor's own APEXes (HALs shipped as APEXes on newer vendors).
    let report = apex::activate(&apex::VENDOR_DIRS, Path::new("/apex"));
    for w in &report.skipped {
        crate::log(&format!("apex: {w}"));
    }
    fs::write(apex::RECORD, report.record())?;
    let vendor_apexes: Vec<String> = report.active.iter().map(|a| a.name.clone()).collect();
    let llndk_file = format!("/apex/com.android.vndk.v{vndk}/etc/llndk.libraries.{vndk}.txt");
    let llndk: Vec<String> = fs::read_to_string(&llndk_file)
        .map_err(|e| io::Error::other(format!("{llndk_file}: {e}")))?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    fs::create_dir_all("/linkerconfig")?;
    lsys::mount_fs("tmpfs", "/linkerconfig", "tmpfs", MS_NOSUID | MS_NODEV | MS_NOEXEC, "mode=0755")?;
    fs::write("/linkerconfig/ld.config.txt", ld_config(&vndk, &llndk, &vendor_apexes))?;
    for d in PROGRAM_DIRS {
        let _ = fs::create_dir_all(d);
    }
    let vendor: Vec<String> = report.active.iter().map(|a| format!("{} v{}", a.name, a.version)).collect();
    Ok(format!(
        "{nprops} properties, VNDK v{vndk}, {} LLNDK libraries, APEXes {}; vendor APEXes: {}",
        llndk.len(),
        names.join(" "),
        if vendor.is_empty() { "none".to_string() } else { vendor.join(", ") }
    ))
}

// ---- firmware ----

static STORAGE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Called once storage mounting has finished (successful or not): firmware requests stop waiting.
pub fn storage_ready() {
    *STORAGE.0.lock().unwrap_or_else(|p| p.into_inner()) = true;
    STORAGE.1.notify_all();
}

/// `firmware_directories` from the vendor's ueventd.rc files, else ueventd's defaults.
pub fn firmware_dirs(rc: &str) -> Vec<String> {
    let dirs: Vec<String> = rc
        .lines()
        .filter_map(|l| l.trim().strip_prefix("firmware_directories"))
        .flat_map(|v| v.split_whitespace().map(String::from))
        .collect();
    if dirs.is_empty() {
        ["/etc/firmware/", "/odm/firmware/", "/vendor/firmware/", "/firmware/image/"].map(String::from).to_vec()
    } else {
        dirs
    }
}

/// The folders firmware is served from on this phone, as its vendor's ueventd files name them.
pub fn firmware_folders() -> Vec<String> {
    let rc = ["/vendor/ueventd.rc", "/odm/ueventd.rc", "/ueventd.rc"]
        .iter()
        .filter_map(|f| fs::read_to_string(f).ok())
        .collect::<String>();
    firmware_dirs(&rc)
}

/// A firmware file by `name` in the first of `dirs` that has it: opened without waiting and only when it is
/// a plain file. Links are followed (makers link calibration files into their data partitions), so what a
/// link leads to may be a pipe or a device a maker's program put there: that is refused, not read.
fn firmware_file(dirs: &[String], name: &str) -> Option<(String, fs::File)> {
    use std::os::unix::fs::OpenOptionsExt;
    const O_NONBLOCK: i32 = 0o4000;
    if name.is_empty() || name.starts_with('/') || name.split('/').any(|c| c == "..") {
        return None;
    }
    dirs.iter().find_map(|d| {
        let f = fs::OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(Path::new(d).join(name)).ok()?;
        f.metadata().ok()?.is_file().then(|| (format!("{d}{name}"), f))
    })
}

/// Hands `file` to the kernel's loader at `sys` (the request's sysfs directory): piece by piece, so init never
/// holds a whole firmware image in memory, whatever its size. The bytes handed over.
fn hand_firmware(file: &mut fs::File, sys: &Path) -> io::Result<u64> {
    fs::write(sys.join("loading"), "1")?;
    let sent = fs::OpenOptions::new().write(true).open(sys.join("data")).and_then(|mut to| io::copy(file, &mut to));
    // A read or write that failed half-way: the request is ended, never left with half a file marked whole.
    fs::write(sys.join("loading"), if sent.is_ok() { "0" } else { "-1" })?;
    sent
}

/// Answers one user-helper request: `devpath` = DEVPATH of the uevent, `name` = FIRMWARE. Runs on its own thread.
pub fn serve_firmware(name: &str, devpath: &str) -> String {
    let (lock, cv) = &STORAGE;
    drop(cv.wait_while(lock.lock().unwrap_or_else(|p| p.into_inner()), |ready| !*ready));
    let sys = format!("/sys{devpath}");
    let r = match firmware_file(&firmware_folders(), name) {
        Some((path, mut file)) => {
            hand_firmware(&mut file, Path::new(&sys)).map(|n| format!("firmware {name}: {path} ({n} bytes)"))
        }
        // Abort now: the driver tries its next name.
        None => {
            fs::write(format!("{sys}/loading"), "-1").map(|()| format!("firmware {name}: not found, request aborted"))
        }
    };
    r.unwrap_or_else(|e| format!("firmware {name}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_files_and_the_hand_over() {
        let dir = std::env::temp_dir().join(format!("lumen-fw-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (fw, sys, other) = (dir.join("fw"), dir.join("sys"), dir.join("other"));
        for d in [&fw, &sys, &other] {
            fs::create_dir_all(d).unwrap();
        }
        let image: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(fw.join("a.bin"), &image).unwrap();
        fs::write(other.join("real.bin"), b"cal").unwrap();
        std::os::unix::fs::symlink(other.join("real.bin"), fw.join("link.bin")).unwrap();
        lsys::make_node(&other.join("pipe").to_string_lossy(), lsys::S_IFIFO, 0o600, 0, 0).unwrap();
        std::os::unix::fs::symlink(other.join("pipe"), fw.join("pipe.bin")).unwrap();
        fs::create_dir_all(fw.join("folder.bin")).unwrap();
        let dirs = [format!("{}/", fw.display())];
        // A link to a plain file is followed; a pipe behind a link, a folder and names that leave are not taken.
        assert!(firmware_file(&dirs, "link.bin").is_some());
        for bad in ["pipe.bin", "folder.bin", "missing.bin", "../other/real.bin", "/etc/passwd", "", "x/../a.bin"] {
            assert!(firmware_file(&dirs, bad).is_none(), "{bad:?}");
        }
        let (path, mut file) = firmware_file(&dirs, "a.bin").unwrap();
        assert!(path.ends_with("/fw/a.bin"));
        fs::write(sys.join("data"), b"").unwrap();
        assert_eq!(hand_firmware(&mut file, &sys).unwrap(), image.len() as u64);
        assert_eq!(fs::read(sys.join("data")).unwrap(), image);
        assert_eq!(fs::read_to_string(sys.join("loading")).unwrap(), "0");
        // No data file (the request is gone): ended, not marked whole.
        fs::remove_file(sys.join("data")).unwrap();
        let (_, mut file) = firmware_file(&dirs, "a.bin").unwrap();
        assert!(hand_firmware(&mut file, &sys).is_err());
        assert_eq!(fs::read_to_string(sys.join("loading")).unwrap(), "-1");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn firmware_dirs_from_rc() {
        let rc = "# x\nfirmware_directories /etc/firmware/ /vendor/firmware/\n/dev/null 0666 root root\n";
        assert_eq!(firmware_dirs(rc), ["/etc/firmware/", "/vendor/firmware/"]);
        assert_eq!(firmware_dirs("").len(), 4);
    }

    #[test]
    fn ld_config_shape() {
        let c = ld_config("29", &["libc.so".into(), "liblog.so".into()], &[]);
        assert_eq!(c.contains("dir.lumen = /tmp/lumen/\n"), cfg!(feature = "dev"));
        assert_eq!(c.contains("/tmp/lumen"), cfg!(feature = "dev"));
        assert!(!c.contains("dir.apex"));
        assert!(c.contains("dir.lumen = /vendor/bin/\n") && c.contains("dir.lumen = /odm/bin/\n"));
        assert!(c.contains("namespace.vndk.search.paths = /apex/com.android.vndk.v29/${LIB}\n"));
        assert!(c.contains("namespace.default.link.system.shared_libs = libc.so:liblog.so\n"));
    }

    #[test]
    fn vendor_apexes_get_sections() {
        let c = ld_config("33", &["libc.so".into()], &["com.vendor.gfx".into()]);
        assert!(c.contains("dir.apex0 = /apex/com.vendor.gfx/bin/\n"));
        let (lumen, apex) = c.split_once("[apex0]\n").unwrap();
        assert!(lumen.contains("[lumen]\n") && !lumen.contains("/apex/com.vendor.gfx/${LIB}"));
        assert!(
            apex.contains("namespace.default.search.paths = /apex/com.vendor.gfx/${LIB}:/odm/${LIB}:/vendor/${LIB}\n")
        );
        assert!(
            apex.contains(&format!(
                "namespace.sphal.permitted.paths = /odm:/vendor:{LUMEN_PATHS}:/apex/com.vendor.gfx\n"
            ))
        );
        assert!(apex.contains("namespace.vndk.search.paths = /apex/com.android.vndk.v33/${LIB}\n"));
    }

    #[test]
    fn props() {
        let dir = std::env::temp_dir().join(format!("lumen-prop-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("default.prop");
        fs::write(&f, "ro.vndk.versionx=1\nro.vndk.version=29\n").unwrap();
        assert_eq!(prop(&["/nonexistent", f.to_str().unwrap()], "ro.vndk.version").as_deref(), Some("29"));
        fs::remove_dir_all(dir).unwrap();
    }
}
