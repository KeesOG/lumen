//! `cargo xtask <cmd>`: Lumen's dev tool. Quiet by default: prints results and errors only; full logs go to
//! `.private/logs/<cmd>.log`. Run `cargo xtask help` for the command list.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const HELP: &str = "\
cargo xtask <cmd>
Start here (no phone needed):
  home [args]           the home screen in a window on this PC (args go to the shell: --light, --show settings,
                        --seconds N)
  check                 everything that must pass before a change is sent (prints `check: ok`)
  phone add|ask|report|list  test a phone model from its firmware, or ask a phone in fastboot mode what it
                        is; nothing is written to a phone (`cargo xtask phone`, docs/PHONES.md)
  virt                  start Lumen on a virtual phone (QEMU)
All commands:
  check                 generated code up to date + fmt + clippy + host tests + the virtual phone where its
                        parts were fetched (prints `check: ok`)
  gen                   write the app protocol's Rust and C from schema/app.schema (D40, D49)
  sdk-c [file.c]        build a C app (default sdk/examples/counter.c) against sdk/include + liblumenc.a, static
  build <crate>         cross-build a binary for the device (release)
  repro                 build the programs of a release from a copy of the source at another path and compare
                        them byte for byte with the build here (S18: anyone can rebuild what is signed)
  run <crate> [-- args] build, push to the device dev dir, run as root, stream output
  shell <cmd...>        root shell one-liner on the device
  image [--limit S] [--base P]  native Lumen image: stock kernel/DTB of partition P (default: the profile's
                        boot.base) + our ramdisk → .private/boot/lumen-<P>.img
                        (--limit: reboot to the normal boot after S seconds, default 600; 0 = none)
                        (--with C: dev crate C at /lumen/C; --conf k=v: extra boot.conf line; both repeat;
                        --try S: as the installer's `try` starts it: try mode, ending after S seconds)
                        (--release: D42, no bridge and no /tmp/lumen; refused if any part still has them)
  kmod <name>           build kmod/<name> into a module for the phone's own kernel, its ABI read from the
                        vendor's modules + config in .private/kabi/<device>/ (D58)
  app <name>            apps/<name> (manifest, icon) + its program (crate <name>, or sdk/examples/<name>.c) into
                        target/lum/<id>.lum, for `lum install` (D86: the icon is checked here first)
  lum <dir> [-o out]    A3: app directory (manifest + bin/<arch>/main + assets) into a signed `.lum` (D54): read-only
                        ext4 image + dm-verity tree + footer, signed by .private/keys/developer.key; read back
  phone add|report|list  the firmware check for one phone, with a report for an issue (`cargo xtask phone`)
  virt                  D91: Lumen's start on a virtual phone with Google's generic kernel (QEMU): v4 images,
                        the vendor's modules from the ramdisk, storage after them; parts in <corpus>/.virt
  install               D4: image from the stock boot (no time limit) written to `boot` through lum, the
                        partition backed up first and verified by read-back; then a normal reboot into it
  flash-recovery [--boot]  back up the live recovery partition, write the image, verify by read-back hash;
                        --boot then reboots into it
  logo [--dry]          D73: the phone's boot logo becomes Lumen's light: the `logo` partition is read through lum
                        (kept in .private/backup), its boot picture and the copies the stock file has replaced, all else the
                        vendor ships kept; written and verified by read-back (--dry: build only)
  options: --device <id> (default: $LUMEN_DEVICE or s25clone)";

type R<T> = Result<T, String>;

mod kmod;
mod logo;
mod phone;
mod private;
mod schema;
mod virt;

fn main() -> ExitCode {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let device =
        take_opt(&mut args, "--device").or_else(|| env::var("LUMEN_DEVICE").ok()).unwrap_or_else(|| "s25clone".into());
    let res = match args.first().map(String::as_str) {
        Some("check") => check(),
        Some("home") => home(args.get(1..).unwrap_or(&[])),
        Some("gen") => generate(true),
        Some("sdk-c") => sdk_c(&device, args.get(1).map(String::as_str)).map(|p| println!("built {}", p.display())),
        Some("repro") => repro(&device),
        Some("build-release") => {
            arg(&args, 1).and_then(|c| build_as(&device, &c, false).map(|p| println!("built {}", p.display())))
        }
        Some("build") => arg(&args, 1).and_then(|c| build(&device, &c).map(|p| println!("built {}", p.display()))),
        Some("run") => arg(&args, 1).and_then(|c| run(&device, &c, rest_after_dashdash(&args))),
        Some("shell") if args.len() > 1 => shell(&args[1..].join(" ")),
        Some("image") => {
            let limit = take_opt(&mut args, "--limit").unwrap_or_else(|| "600".into());
            let base = take_opt(&mut args, "--base");
            let mut extra = Extra { release: args.iter().any(|a| a == "--release"), ..Extra::default() };
            while let Some(c) = take_opt(&mut args, "--with") {
                extra.with.push(c);
            }
            while let Some(c) = take_opt(&mut args, "--conf") {
                extra.conf.push(c);
            }
            if let Some(i) = args.iter().position(|a| a == "--split") {
                args.remove(i);
                extra.split = true;
            }
            if let Some(i) = args.iter().position(|a| a == "--phone-values") {
                args.remove(i);
                extra.phone_values = true;
            }
            if let Some(s) = take_opt(&mut args, "--try") {
                match s.parse() {
                    Ok(secs) => extra.try_secs = Some(secs),
                    Err(_) => {
                        eprintln!("--try {s}: a number of seconds");
                        return ExitCode::FAILURE;
                    }
                }
            }
            image(&device, &limit, base.as_deref(), &extra).map(|_| ())
        }
        Some("kmod") => arg(&args, 1).and_then(|m| kmod::build(&device, &m).map(|p| println!("built {}", p.display()))),
        Some("app") => arg(&args, 1).and_then(|n| app(&device, &n)),
        Some("lum") => {
            let out = take_opt(&mut args, "-o");
            arg(&args, 1).and_then(|d| lum_file(Path::new(&d), out.map(PathBuf::from)))
        }
        Some("virt") => virt::run(&device),
        Some("phone") => phone::run(args.get(1..).unwrap_or(&[])),
        Some("install") => install(&device),
        Some("logo") => logo::install(&device, args.iter().any(|a| a == "--dry")),
        Some("flash-recovery") => {
            let boot = args.iter().any(|a| a == "--boot");
            flash_recovery(&device, boot)
        }
        _ => {
            println!("{HELP}");
            Ok(())
        }
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The home screen in a window on this PC: the shell with its host backend, as the phone runs it.
fn home(extra: &[String]) -> R<()> {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root()).args(["run", "-q", "-p", "shell", "--features", "dev", "--", "--host"]).args(extra);
    let status = cmd.status().map_err(|e| format!("cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("the home screen did not start: `./setup.sh` lists what this PC lacks".into())
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn arg(args: &[String], i: usize) -> R<String> {
    args.get(i).cloned().ok_or_else(|| format!("missing argument\n{HELP}"))
}

fn take_opt(args: &mut Vec<String>, name: &str) -> Option<String> {
    let i = args.iter().position(|a| a == name)?;
    args.remove(i);
    (i < args.len()).then(|| args.remove(i))
}

fn rest_after_dashdash(args: &[String]) -> Vec<String> {
    args.iter().skip_while(|a| *a != "--").skip(1).cloned().collect()
}

/// Runs a command with output captured to `.private/logs/<log>.log`; on failure prints the log's tail.
fn quiet(log: &str, cmd: &mut Command) -> R<()> {
    let dir = root().join(".private/logs");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{log}.log"));
    let out = cmd.current_dir(root()).output().map_err(|e| format!("{log}: {e}"))?;
    let mut text = out.stdout;
    text.extend_from_slice(&out.stderr);
    fs::write(&path, &text).map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let s = String::from_utf8_lossy(&text);
    let tail: Vec<&str> = s.lines().rev().take(40).collect();
    for l in tail.iter().rev() {
        eprintln!("{l}");
    }
    Err(format!("{log} failed (full log: {})", path.display()))
}

/// Writes the generated files (`write`), or checks they are what the schema gives.
fn generate(write: bool) -> R<()> {
    for (path, text) in schema::outputs(&root())? {
        let rel = path.strip_prefix(root()).unwrap_or(&path).display().to_string();
        if write {
            fs::create_dir_all(path.parent().unwrap_or(&path)).map_err(|e| e.to_string())?;
            fs::write(&path, text).map_err(|e| format!("{rel}: {e}"))?;
            println!("wrote {rel}");
        } else if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            return Err(format!("{rel} is not what schema/app.schema gives: run `cargo xtask gen`"));
        }
    }
    Ok(())
}

fn check() -> R<()> {
    generate(false)?;
    let personal = private::scan(&root())?;
    if !personal.is_empty() {
        return Err(format!(
            "nothing personal goes into the repository (CONTRIBUTING.md):\n  {}",
            personal.join("\n  ")
        ));
    }
    quiet("fmt", Command::new("cargo").args(["fmt", "--all", "--check"]))?;
    // Both shapes (D42): release (no features) and dev (the bridge and its program directory compiled in).
    for (log, features) in [("clippy", None), ("clippy-dev", Some("--all-features"))] {
        let mut c = Command::new("cargo");
        c.args(["clippy", "--workspace", "--all-targets", "-q"]).args(features).args(["--", "-D", "warnings"]);
        quiet(log, &mut c)?;
    }
    quiet("test", Command::new("cargo").args(["test", "--workspace", "-q"]))?;
    quiet("test-dev", Command::new("cargo").args(["test", "--workspace", "-q", "--all-features"]))?;
    // Hand-written assembly (D129) is arm64 only: the crates that hold it run their tests as arm64 programs too,
    // under qemu's user mode where that is installed (the PC's own tests reach only the Rust reference).
    match arm64_runner() {
        Some(runner) => {
            let mut c = Command::new("cargo");
            c.args(["test", "-q", "--target", ARM64_TEST_TARGET]).args(ASM_CRATES.iter().flat_map(|k| ["-p", k]));
            c.env("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUNNER", runner);
            c.env("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER", "rust-lld");
            quiet("test-arm64", &mut c)?;
        }
        None => println!(
            "check: the assembly was not tested (no qemu-aarch64 or qemu-aarch64-static: tests of {} as arm64)",
            ASM_CRATES.join(", ")
        ),
    }
    // The virtual phone (AUDIT U12): the generic-kernel path, where its kernel and modules were fetched.
    if virt::parts_present() {
        let me = env::current_exe().map_err(|e| e.to_string())?;
        quiet("virt", Command::new(me).arg("virt"))?;
    } else {
        println!("check: the virtual phone was not run (its parts are not here: crates/corpus/virt-fetch.sh)");
    }
    println!("check: ok");
    Ok(())
}

/// Crates with hand-written arm64 assembly (D129): each keeps its Rust loop as the reference and a test that
/// holds the assembly to it.
const ASM_CRATES: [&str; 3] = ["text", "glow", "lumicon"];
const ARM64_TEST_TARGET: &str = "aarch64-unknown-linux-musl";

/// qemu's user-mode emulator for arm64 programs, if this PC has one.
fn arm64_runner() -> Option<&'static str> {
    ["qemu-aarch64", "qemu-aarch64-static"].into_iter().find(|q| {
        Command::new(q).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    })
}

/// Device profile: the flat `[section] key = value` subset of TOML that device.toml uses, as "section.key".
fn profile(device: &str) -> R<HashMap<String, String>> {
    let path = root().join("devices").join(device).join("device.toml");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut sec, mut map) = (String::new(), HashMap::new());
    for line in text.lines() {
        let line = line.split(" #").next().unwrap().trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sec = s.to_string();
        } else if let Some((k, v)) = line.split_once('=') {
            map.insert(format!("{sec}.{}", k.trim()), v.trim().trim_matches('"').to_string());
        }
    }
    Ok(map)
}

fn ndk() -> R<PathBuf> {
    if let Ok(p) = env::var("ANDROID_NDK_HOME") {
        return Ok(p.into());
    }
    let base = PathBuf::from(env::var("HOME").unwrap_or_default()).join("Android/Sdk/ndk");
    let mut v: Vec<PathBuf> = fs::read_dir(&base)
        .map_err(|_| "no NDK: set ANDROID_NDK_HOME".to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    v.sort();
    v.pop().ok_or_else(|| "no NDK found".into())
}

const STATIC_CRATES: [&str; 13] = [
    "lumen-init",
    "lumd",
    "hwsm",
    "sm",
    "hello",
    "lumenc",
    "appd",
    "reader",
    "bounce",
    "wifid",
    "calculator",
    "phone",
    "messages",
];

/// Crates with a `dev` feature (D42): the bridge and what starts it.
const DEV_CRATES: [&str; 3] = ["lumen-init", "lumd", "shell"];

/// The builder's own paths that would otherwise be written into a program, and what stands in for them.
fn build_paths() -> Vec<(String, &'static str)> {
    let cargo_home = env::var("CARGO_HOME")
        .ok()
        .or_else(|| env::var("HOME").ok().map(|h| format!("{h}/.cargo")))
        .unwrap_or_default();
    let mut v = vec![(root().display().to_string(), "/lumen")];
    if !cargo_home.is_empty() {
        v.push((cargo_home, "/cargo"));
    }
    // A path with a space cannot be passed in the flags as they are split: such a builder gets no remap, and
    // `repro` says so by failing.
    v.retain(|(from, _)| !from.contains(' '));
    v
}

/// The programs a release carries, built without dev features.
const RELEASE_PROGRAMS: [&str; 8] = ["lumen-init", "lumd", "hwsm", "sm", "appd", "wifid", "sensors", "shell"];

/// S18: the tracked source is copied to another path and built there with nothing shared but the downloaded
/// crates; every program must come out byte for byte as the one built here.
fn repro(device: &str) -> R<()> {
    let copy = root().join("target/repro/a-different-path/lumen-src");
    let _ = fs::remove_dir_all(copy.parent().unwrap_or(&copy));
    fs::create_dir_all(&copy).map_err(|e| e.to_string())?;
    let out = Command::new("git").args(["ls-files", "-z"]).current_dir(root()).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("git ls-files failed".into());
    }
    let mut n = 0;
    for rel in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rel = Path::new(std::str::from_utf8(rel).map_err(|e| e.to_string())?);
        let (from, to) = (root().join(rel), copy.join(rel));
        if !from.is_file() {
            continue; // deleted here, not committed yet
        }
        fs::create_dir_all(to.parent().unwrap_or(&copy)).map_err(|e| e.to_string())?;
        fs::copy(&from, &to).map_err(|e| format!("{}: {e}", rel.display()))?;
        n += 1;
    }
    println!("repro: {n} files copied to {}", copy.display());
    let mut differ = Vec::new();
    for krate in RELEASE_PROGRAMS {
        let here = build_as(device, krate, false)?;
        let mut cmd = Command::new("cargo");
        cmd.args(["run", "-q", "-p", "xtask", "--", "--device", device, "build-release", krate]).current_dir(&copy);
        // The copy finds its own root and target folder; nothing of this build's environment leaks in.
        for var in ["CARGO_TARGET_DIR", "CARGO_ENCODED_RUSTFLAGS", "RUSTFLAGS", "CARGO_MANIFEST_DIR"] {
            cmd.env_remove(var);
        }
        let o = cmd.output().map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(format!("repro: {krate} in the copy: {}", String::from_utf8_lossy(&o.stderr)));
        }
        let rel = here.strip_prefix(root()).map_err(|e| e.to_string())?;
        let (a, b) =
            (fs::read(&here).map_err(|e| e.to_string())?, fs::read(copy.join(rel)).map_err(|e| e.to_string())?);
        let same = a == b;
        println!(
            "repro: {krate:<11} {} KiB  {}  {}",
            a.len() / 1024,
            hex8(&crypto::sha256(&a)),
            if same { "same".to_string() } else { format!("DIFFERS (there {})", hex8(&crypto::sha256(&b))) }
        );
        let text = String::from_utf8_lossy(&a);
        let leaked = build_paths().iter().any(|(from, _)| text.contains(from.as_str()));
        if leaked {
            println!("repro: {krate} holds a path of this machine");
        }
        if !same || leaked {
            differ.push(krate);
        }
    }
    if differ.is_empty() {
        println!("repro: ok ({} programs, the same bytes from another path)", RELEASE_PROGRAMS.len());
        Ok(())
    } else {
        Err(format!("repro: not reproducible: {}", differ.join(", ")))
    }
}

/// A device build for development (`xtask build`/`run`, dev images): crates with a `dev` feature get it.
fn build(device: &str, krate: &str) -> R<PathBuf> {
    build_as(device, krate, true)
}

fn build_as(device: &str, krate: &str, dev: bool) -> R<PathBuf> {
    let p = profile(device)?;
    // D15: one baseline build for every phone; a profile overrides only for a different architecture.
    let get = |k: &str, d: &str| p.get(k).filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| d.to_string());
    let mut target = get("build.target", "aarch64-linux-android");
    // Programs that run before any userland exists (PID 1, the bridge) are static musl: they need nothing from
    // the phone. Same architecture as the profile's target.
    let is_static = STATIC_CRATES.contains(&krate);
    if is_static {
        target = format!("{}-unknown-linux-musl", target.split('-').next().unwrap_or("aarch64"));
    }
    let target = &target;
    let mut cmd = Command::new("cargo");
    cmd.args(["build", "--release", "-p", krate, "--target", target]);
    if dev && DEV_CRATES.contains(&krate) {
        cmd.args(["--features", "dev"]);
    }
    let mut flags = format!("-C target-cpu={}", get("build.target_cpu", "generic"));
    if let Some(f) = p.get("build.features").filter(|f| !f.is_empty()) {
        flags += &format!(" -C target-feature={f}");
    }
    // The same source gives the same program wherever it is built (S18): no path of the builder's machine goes
    // into it (the standard library's are /rustc/<commit> already).
    for (from, to) in build_paths() {
        flags += &format!(" --remap-path-prefix={from}={to}");
    }
    // What goes on the phone carries no debug data: it is most of an unstripped program (the shell: 8.6 of 10.8
    // MiB) and the ramdisk has to fit the boot partition of every phone (AUDIT U10).
    if !is_static {
        flags += " -C strip=debuginfo";
    }
    if is_static {
        flags += " -C strip=symbols";
        cmd.env(format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_")), "rust-lld");
    }
    cmd.env("CARGO_ENCODED_RUSTFLAGS", flags.replace(' ', "\x1f"));
    if target.ends_with("-android") {
        let clang = ndk()?.join(format!(
            "toolchains/llvm/prebuilt/linux-x86_64/bin/{}{}-clang",
            target.replace("armv7", "armv7a"),
            get("build.api", "26")
        ));
        let var = format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_"));
        cmd.env(var, clang);
    }
    quiet(&format!("build-{krate}"), &mut cmd)?;
    Ok(root().join("target").join(target).join("release").join(krate))
}

/// A C app (D49 (4)): only the C ABI header and liblumenc.a (which carries the Rust runtime and musl), linked
/// static with the NDK's clang and lld against musl's start files, freestanding (no libc headers): an app's root is
/// empty, so it can load nothing.
fn sdk_c(device: &str, source: Option<&str>) -> R<PathBuf> {
    let src = root().join(source.unwrap_or("sdk/examples/counter.c"));
    let lib = build_as(device, "lumenc", false)?.with_file_name("liblumenc.a");
    let target =
        lib.parent().and_then(Path::parent).and_then(Path::file_name).and_then(|t| t.to_str()).ok_or("target")?;
    let sysroot = Command::new("rustc").args(["--print", "sysroot"]).output().map_err(|e| e.to_string())?;
    let sc = PathBuf::from(String::from_utf8_lossy(&sysroot.stdout).trim())
        .join(format!("lib/rustlib/{target}/lib/self-contained"));
    let out = lib.with_file_name(src.file_stem().ok_or("source name")?);
    let clang = ndk()?.join("toolchains/llvm/prebuilt/linux-x86_64/bin/clang");
    let mut c = Command::new(clang);
    c.arg(format!("--target={target}"))
        .args([
            "-ffreestanding",
            "-nostdlib",
            "-static",
            "-fuse-ld=lld",
            "-O2",
            "-Wall",
            "-Werror",
            "-Wl,-s",
            "-Wl,--gc-sections",
            "-ffunction-sections",
            "-I",
        ])
        .arg(root().join("sdk/include"))
        .args(["crt1.o", "crti.o", "crtbegin.o"].map(|o| sc.join(o)))
        .arg(&src)
        .arg(&lib)
        .args(["libc.a", "libunwind.a", "crtend.o", "crtn.o"].map(|o| sc.join(o)))
        .arg("-o")
        .arg(&out);
    quiet("sdk-c", &mut c)?;
    Ok(out)
}

fn adb(args: &[&str]) -> Command {
    let mut c = Command::new("adb");
    c.args(args);
    c
}

fn shell(cmd: &str) -> R<()> {
    let st = adb(&["shell", cmd]).status().map_err(|e| e.to_string())?;
    st.success().then_some(()).ok_or_else(|| format!("shell exited with {st}"))
}

fn run(device: &str, krate: &str, args: Vec<String>) -> R<()> {
    let bin = build(device, krate)?;
    let prof = profile(device)?;
    // A phone running Lumen natively: push to the vendor-class program dir lumen-init sets up (/tmp/lumen) and run
    // there through our bridge; the screen is free (no takeover).
    if !adb(&["get-state"]).output().is_ok_and(|o| o.status.success()) {
        quiet("build-lum", Command::new("cargo").args(["build", "-q", "-p", "lum"]))?;
        let lum = root().join("target/debug/lum");
        let remote = format!("/tmp/lumen/{krate}");
        quiet("push", Command::new(&lum).args(["push", bin.to_str().unwrap(), &remote]))?;
        let st = Command::new(&lum).arg("run").arg(&remote).args(&args).status().map_err(|e| format!("lum: {e}"))?;
        return st.success().then_some(()).ok_or_else(|| format!("{krate} exited with {st}"));
    }
    let dir = prof["dev.dir"].clone();
    quiet("push", &mut adb(&["shell", &format!("mkdir -p {dir}")]))?;
    quiet("push", &mut adb(&["push", bin.to_str().unwrap(), &format!("{dir}/{krate}")]))?;
    // A device whose screen belongs to something else lends it for the run; the trap gives it back on any exit.
    let wrap = match (prof.get("takeover.take"), prof.get("takeover.restore")) {
        (Some(t), Some(r)) => format!("trap '{r}' EXIT HUP INT TERM; {t}; "),
        _ => String::new(),
    };
    let st = adb(&["shell", &format!("{wrap}cd {dir} && ./{krate} {}", args.join(" "))])
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| e.to_string())?;
    st.success().then_some(()).ok_or_else(|| format!("{krate} exited with {st}"))
}

fn sha256_file(p: &Path) -> R<String> {
    let out = Command::new("sha256sum").arg(p).output().map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or_default().to_string())
}

/// Test-image additions: dev crates put at `/lumen/<crate>`, extra boot.conf lines (`key=value`, e.g. a service's
/// command line run under a dev tool).
#[derive(Default)]
struct Extra {
    with: Vec<String>,
    conf: Vec<String>,
    /// D42: built without the `dev` feature: no open bridge (lumd only for approved computers in developer mode,
    /// D62); refused if a part is still the open bridge or names /tmp/lumen.
    release: bool,
    /// The image as the installer's `try` starts it (D102): try mode, ending after this many seconds.
    try_secs: Option<u64>,
    /// The image as the installer makes it for a phone (D104): no dm-verity values in the signed archive; the
    /// factory's values (from the stock backup's vbmeta images, unfiltered) in the installer's part in front.
    phone_values: bool,
    /// D103: the programs of `/lumen/bin` go into an image of their own (`lumen-system.img`, for the partition
    /// `lumen`) with a hash tree; the ramdisk carries its root in the signed pin file and an empty `/lumen/bin`.
    split: bool,
}

/// What a release image must not contain (D42): the open bridge (its dev build logs this line) and the
/// world-writable program directory.
const DEV_ONLY: [&str; 3] = ["open bridge (D42)", "/tmp/lumen", "shell: development build"];

/// The ramdisk files (path, bytes) that would make an image a dev image: a program with the open bridge in it, or
/// one that names the dev program directory.
fn dev_parts(files: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut found = Vec::new();
    for (path, bytes) in files {
        for s in DEV_ONLY {
            if bytes.windows(s.len()).any(|w| w == s.as_bytes()) {
                found.push(format!("{path} names {s}"));
            }
        }
    }
    found
}

/// Native test image: the phone's own boot image (kernel, DTB, DTBO, header) with Lumen's ramdisk.
/// Reads one partition's bytes (a vbmeta image) for [`verity_pins`].
type ReadPartition<'a> = &'a dyn Fn(&str) -> R<Vec<u8>>;

/// Where the pinned values come from (D47 (1)): the vbmeta images, and the logical partitions' sizes in `super`
/// (bytes, by name), so a descriptor for an image that is no longer there is not pinned.
struct PinSource<'a> {
    /// Every `vbmeta*` partition the phone has: a GSI install often blanks the top `vbmeta` (nothing chained,
    /// verification off) while `vbmeta_vendor`/`vbmeta_system` still describe what the vendor shipped.
    names: Vec<String>,
    vbmeta: ReadPartition<'a>,
    sizes: HashMap<String, u64>,
}

/// Whether the hashes `t` describes can be on a partition of `size` bytes: data, tree and FEC must fit. A system
/// replaced after the factory (a GSI) keeps the stock vbmeta, whose descriptor describes the old, larger image.
fn fits(t: &avb::Hashtree, size: u64) -> bool {
    t.fits(size)
}

/// The logical partitions' sizes from the head of a `super` image (LP metadata, slot 0).
fn lp_sizes(head: &[u8]) -> R<HashMap<String, u64>> {
    let g = lp::geometry(head).map_err(|e| e.0)?;
    let need = lp::needed_bytes(&g).ok_or("LP metadata size overflows")?;
    let head = head.get(..need).ok_or_else(|| format!("LP metadata needs {need} bytes, read {}", head.len()))?;
    let meta = lp::parse(head, 0).map_err(|e| e.0)?;
    Ok(meta.partitions.iter().map(|p| (p.name.clone(), p.sectors() * 512)).collect())
}

/// D47: the dm-verity values of the phone's vbmeta chain, as Lumen's pin file (`/lumen/verity`): one line per
/// partition with a hashtree descriptor, and each vbmeta's SHA-256 as a comment. Followed from `vbmeta` through
/// its chained `vbmeta_*` partitions (boot and recovery chain too, but are no logical partitions). A phone without
/// `vbmeta` gets an empty pin file: its partitions are mounted unverified and logged (D47 (3)).
fn verity_pins(src: &PinSource) -> R<String> {
    let read = src.vbmeta;
    let mut out = String::from("# dm-verity values pinned by `cargo xtask` from the phone's vbmeta images (D47)\n");
    if src.names.is_empty() {
        println!("no vbmeta partition: every logical partition is mounted unverified (D47 (3))");
        return Ok(out);
    }
    let mut todo = Vec::new();
    for n in &src.names {
        todo.push((n.clone(), read(n)?));
    }
    let mut seen: Vec<String> = src.names.clone();
    while let Some((name, img)) = todo.pop() {
        let v = avb::parse(&img).map_err(|e| format!("{name}: {e}"))?;
        let digest: String = crypto::sha256(&img).iter().map(|b| format!("{b:02x}")).collect();
        out += &format!("# {name} sha256 {digest}\n");
        for t in &v.hashtrees {
            match src.sizes.get(&t.partition).or_else(|| src.sizes.get(&format!("{}_a", t.partition))) {
                Some(&size) if fits(t, size) => {
                    out += &t.pin_line();
                    out.push('\n');
                }
                Some(&size) => {
                    let why = format!(
                        "{}: {name} describes a {}-byte image with its tree, the partition holds {size} bytes \
                         (replaced after the factory): not pinned, mounted unverified (D47 (3))",
                        t.partition, t.image_size
                    );
                    println!("{why}");
                    out += &format!("# {why}\n");
                }
                None => out += &format!("# {}: no such logical partition, not pinned\n", t.partition),
            }
        }
        for c in v.chains {
            if !c.starts_with("vbmeta") || seen.contains(&c) {
                continue;
            }
            let img = read(&c)?;
            seen.push(c.clone());
            todo.push((c, img));
        }
    }
    Ok(out)
}

/// A partition from the stock backup (`.img.zst`, a whole-partition dump).
fn stock_partition(device: &str, part: &str) -> R<Vec<u8>> {
    let prof = profile(device)?;
    let zst = root().join(&prof["install.stock_backup"]).join(format!("{part}.img.zst"));
    if !zst.exists() {
        return Err(format!("{}: missing", zst.display()));
    }
    let raw = Command::new("zstd").args(["-dc", "-q"]).arg(&zst).output().map_err(|e| format!("zstd: {e}"))?;
    raw.status.success().then_some(raw.stdout).ok_or_else(|| format!("zstd -d {}", zst.display()))
}

/// The logical partitions' sizes from the stock backup of `super` (only its head is decompressed).
fn stock_lp_sizes(device: &str) -> R<HashMap<String, u64>> {
    use std::io::Read;
    let prof = profile(device)?;
    let zst = root().join(&prof["install.stock_backup"]).join("super.img.zst");
    let mut child = Command::new("zstd")
        .args(["-dc", "-q"])
        .arg(&zst)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("zstd: {e}"))?;
    let mut head = vec![0; 1 << 20];
    let r = child.stdout.take().ok_or("zstd: no stdout")?.read_exact(&mut head);
    let _ = child.kill();
    let _ = child.wait();
    r.map_err(|e| format!("{}: {e}", zst.display()))?;
    lp_sizes(&head)
}

/// Where Lumen's programs are in the ramdisk, and where the partition `lumen` is mounted when they are not (D103).
const PROGRAMS_DIR: &str = "lumen/bin/";

fn hex8(b: &[u8]) -> String {
    b.iter().take(8).map(|x| format!("{x:02x}")).collect()
}

/// `debugfs` lines that set every time of `path` to one fixed second: the image must not carry the build's clock.
fn fixed_times(path: &str) -> String {
    ["atime", "ctime", "mtime", "crtime"].iter().map(|t| format!("sif {path} {t} 1\n")).collect()
}

/// D103: the programs as a read-only ext4 image (made by the PC's `mke2fs`, every file root's and 0755, no
/// journal, fixed ids and times so the same programs give the same image) with its dm-verity hash tree behind
/// it, and the values init opens it with.
pub(crate) fn programs_image(files: &[(String, Vec<u8>)]) -> R<(Vec<u8>, avb::Hashtree)> {
    use std::os::unix::fs::PermissionsExt;
    let dir = root().join(".private/boot/programs");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut owners = String::new();
    let mut bytes = 0usize;
    for (path, data) in files {
        let name = path
            .strip_prefix(PROGRAMS_DIR)
            .filter(|n| !n.is_empty() && !n.contains('/'))
            .ok_or(format!("{path}: not a program of {PROGRAMS_DIR}"))?;
        let to = dir.join(name);
        fs::write(&to, data).map_err(|e| format!("{}: {e}", to.display()))?;
        fs::set_permissions(&to, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        owners += &format!("sif /{name} uid 0\nsif /{name} gid 0\n{}", fixed_times(&format!("/{name}")));
        bytes += data.len().div_ceil(4096) * 4096;
    }
    // Room for the filesystem's own tables: an eighth, and 1 MiB.
    let blocks = (bytes + bytes / 8 + (1 << 20)) / 4096;
    let img = root().join(".private/boot/programs.ext4");
    let _ = fs::remove_file(&img);
    const ID: &str = "4c756d65-6e00-4000-8000-70726f677261";
    quiet(
        "mke2fs",
        Command::new("mke2fs")
            .env("E2FSPROGS_FAKE_TIME", "1")
            .args(["-q", "-t", "ext4", "-b", "4096", "-m", "0", "-L", "lumen", "-U", ID])
            .args(["-O", "^has_journal,^resize_inode", "-E", &format!("root_owner=0:0,hash_seed={ID}")])
            .arg("-d")
            .arg(&dir)
            .arg(&img)
            .arg(blocks.to_string()),
    )?;
    owners += &fixed_times("/");
    owners += &fixed_times("/lost+found");
    let cmds = root().join(".private/boot/programs.debugfs");
    fs::write(&cmds, owners).map_err(|e| e.to_string())?;
    quiet("debugfs", Command::new("debugfs").env("E2FSPROGS_FAKE_TIME", "1").arg("-w").arg("-f").arg(&cmds).arg(&img))?;
    let mut data = fs::read(&img).map_err(|e| format!("{}: {e}", img.display()))?;
    let salt = crypto::sha256(&data);
    let (values, tree) =
        avb::Hashtree::build("lumen", &data, &salt, crypto::sha256).ok_or("programs image: not whole blocks")?;
    data.extend_from_slice(&tree);
    Ok((data, values))
}

/// What an installer has for a phone (D104): every hash-tree line of the factory's vbmeta images, as they are.
/// Whether a partition still is that image is init's call on the phone.
fn factory_pin_lines(device: &str) -> R<Vec<String>> {
    let prof = profile(device)?;
    let dir = root().join(&prof["install.stock_backup"]);
    let mut names: Vec<String> = fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".img.zst").map(str::to_string))
        .filter(|n| n.starts_with("vbmeta"))
        .collect();
    names.sort();
    let mut lines = Vec::new();
    for n in names {
        let v = avb::parse(&stock_partition(device, &n)?).map_err(|e| format!("{n}: {e}"))?;
        lines.extend(v.hashtrees.iter().map(avb::Hashtree::pin_line));
    }
    Ok(lines)
}

/// D47 (1): the pinned values come from the phone the image is for, when it runs Lumen (`lum`); else from the
/// stock backup, which is only right while `super` is unchanged since it was taken (said when used).
fn pins(device: &str) -> R<String> {
    let lum = root().join("target/debug/lum");
    quiet("build-lum", Command::new("cargo").args(["build", "-q", "-p", "lum"]))?;
    let phone = Command::new(&lum).arg("info").stdout(Stdio::null()).stderr(Stdio::null()).status();
    if !phone.is_ok_and(|s| s.success()) {
        println!("no Lumen phone on USB: dm-verity values from the stock backup (right only if `super` is unchanged)");
        let prof = profile(device)?;
        let dir = root().join(&prof["install.stock_backup"]);
        let mut names: Vec<String> = fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".img.zst").map(str::to_string))
            .filter(|n| n.starts_with("vbmeta"))
            .collect();
        names.sort();
        let sizes = stock_lp_sizes(device)?;
        return verity_pins(&PinSource { names, vbmeta: &|p| stock_partition(device, p), sizes });
    }
    let pull_dir = root().join(".private/vbmeta");
    fs::create_dir_all(&pull_dir).map_err(|e| e.to_string())?;
    let from_phone = |part: &str| -> R<Vec<u8>> {
        let to = pull_dir.join(format!("{part}.img"));
        let st = Command::new(&lum)
            .args(["pull", &format!("/dev/block/by-name/{part}"), to.to_str().unwrap_or_default()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("lum: {e}"))?;
        st.success().then(|| fs::read(&to).map_err(|e| e.to_string())).ok_or_else(|| format!("lum pull {part}"))?
    };
    // The partitions' sizes as the running Lumen mapped them (each linear map is named after its partition).
    let o = Command::new(&lum).args(["run", "ls", "/dev/block/by-name"]).output().map_err(|e| format!("lum: {e}"))?;
    let mut names: Vec<String> = String::from_utf8_lossy(&o.stdout)
        .split_whitespace()
        .filter(|w| w.starts_with("vbmeta") && !w.contains('/'))
        .map(str::to_string)
        .collect();
    names.sort();
    verity_pins(&PinSource { names, vbmeta: &from_phone, sizes: phone_lp_sizes(&lum)? })
}

fn image(device: &str, limit: &str, base: Option<&str>, extra: &Extra) -> R<PathBuf> {
    let prof = profile(device)?;
    let base = base.map(String::from).or_else(|| prof.get("boot.base").cloned()).unwrap_or_else(|| "recovery".into());
    let backup = root().join(&prof["install.stock_backup"]); // relative to the repo root
    let zst = backup.join(format!("{base}.img.zst"));
    let raw = Command::new("zstd").args(["-dc", "-q"]).arg(&zst).output().map_err(|e| format!("zstd: {e}"))?;
    if !raw.status.success() {
        return Err(format!("zstd -d {}: {}", zst.display(), String::from_utf8_lossy(&raw.stderr)));
    }
    let partition_size = raw.stdout.len(); // the backup is a whole-partition dump

    let dev = !extra.release;
    if !dev && !extra.with.is_empty() {
        return Err("a release image takes no dev crates (--with): D42".into());
    }
    let read = |p: PathBuf| fs::read(&p).map_err(|e| format!("{}: {e}", p.display()));
    let mut files = vec![("init".to_string(), read(build_as(device, "lumen-init", dev)?)?)];
    // The bridge: open in a dev image (D42); in a release image only for approved computers in developer mode (D62).
    files.push(("lumen/lumd".into(), read(build_as(device, "lumd", dev)?)?));
    files.push(("lumen/bin/hwsm".into(), read(build(device, "hwsm")?)?));
    files.push(("lumen/bin/sm".into(), read(build(device, "sm")?)?));
    files.push(("lumen/bin/appd".into(), read(build(device, "appd")?)?));
    files.push(("lumen/bin/wifid".into(), read(build(device, "wifid")?)?));
    // The sensor service (D130) loads the vendor's sensor module: in /lumen/bin, the vendor linker namespace.
    files.push(("lumen/bin/sensors".into(), read(build(device, "sensors")?)?));
    // The shell (D83) links the vendor's GPU and composer libraries: /lumen/bin is the vendor linker namespace for
    // Lumen's programs. A test image without it (to run a pushed one): `--conf shell=`.
    // Its build follows the image's (S29): the release shell takes no options.
    files.push(("lumen/bin/shell".into(), read(build_as(device, "shell", dev)?)?));
    for c in &extra.with {
        files.push((format!("lumen/{c}"), read(build(device, c)?)?));
    }
    // Lumen's kernel modules (D58), built against the module ABI read from the vendor's own .ko files; a device
    // without them collected gets none (its kernel then serves those blocks through the generic path).
    let mut modules = Vec::new();
    if root().join(".private/kabi").join(device).is_dir() {
        let mut names: Vec<String> = fs::read_dir(root().join("kmod"))
            .map_err(|e| format!("kmod: {e}"))?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("Cargo.toml").is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for n in names {
            let ko = kmod::build(device, &n)?;
            let file = ko.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            modules.push((format!("lumen/modules/{file}"), read(ko)?));
        }
    } else {
        println!("image: no .private/kabi/{device}: no Lumen kernel modules in this image");
    }
    if !dev {
        let found = dev_parts(&files);
        if !found.is_empty() {
            return Err(format!("refusing a release image with dev parts (D42): {}", found.join(", ")));
        }
    }
    // Image switches only (D44): the services and their command lines are init's table.
    let mut conf = format!("# written by `cargo xtask image`\nbuild={}\n", if dev { "dev" } else { "release" });
    if dev {
        conf += "bridge=/lumen/lumd --usb --net --allow-reboot\n";
        // A developer's own choice for their debug phone, never in the repo: no PIN, so the phone comes back on
        // its network by itself after a restart (init takes this from a dev image only).
        if Path::new(".private/no-pin").exists() {
            conf += "pin=off\n";
            eprintln!("image: this debug image runs WITHOUT a PIN (.private/no-pin exists)");
        }
    }
    if let Some(b) = prof.get("boot.bcb") {
        conf += &format!("bcb={b}\n");
    }
    if limit != "0" {
        conf += &format!("limit={limit}\n");
    }
    for c in &extra.conf {
        conf += &format!("{c}\n");
    }
    let mut a = bootimg::cpio::Archive::new();
    for d in ["dev", "proc", "sys", "tmp", "lumen", "lumen/bin", "lumen/keys", "lumen/modules"] {
        a.dir(d);
    }
    a.char_dev("dev/console", 0o600, 5, 1);
    let mut programs_pin = String::new();
    if extra.split {
        let (inside, kept): (Vec<_>, Vec<_>) = files.into_iter().partition(|(p, _)| p.starts_with(PROGRAMS_DIR));
        files = kept;
        let (image, values) = programs_image(&inside)?;
        let to = root().join(".private/boot/lumen-system.img");
        fs::create_dir_all(root().join(".private/boot")).map_err(|e| e.to_string())?;
        fs::write(&to, &image).map_err(|e| format!("{}: {e}", to.display()))?;
        println!(
            "programs {} ({} KiB, {} programs, root {})",
            to.display(),
            image.len() >> 10,
            inside.len(),
            hex8(&values.root)
        );
        programs_pin = values.pin_line() + "\n";
    }
    for (path, bytes) in &files {
        a.file(path, 0o755, bytes);
    }
    for (path, bytes) in &modules {
        a.file(path, 0o644, bytes);
    }
    a.file("lumen/boot.conf", 0o644, conf.as_bytes());
    let signed_pins = if extra.phone_values { String::new() } else { pins(device)? } + &programs_pin;
    a.file("lumen/verity", 0o644, signed_pins.as_bytes());
    // D48: the key images are signed with, for the updater that will check the next one on the phone.
    let (secret, public) = image_key()?;
    a.file("lumen/keys/image.pub", 0o644, public.text().as_bytes());
    let archive = a.finish();
    let dir = root().join(".private/boot");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // The ramdisk alone, for the corpus tool: it builds every corpus phone's image with it.
    fs::write(dir.join("lumen-ramdisk.cpio"), &archive).map_err(|e| e.to_string())?;
    // D102: the ramdisk is what a release ships; the installer takes it only with this signature.
    let ramdisk_sig = secret.sign_for(imgsig::RAMDISK_CONTEXT, &archive, random()?)?;
    fs::write(dir.join("lumen-ramdisk.cpio.sig"), ramdisk_sig).map_err(|e| e.to_string())?;
    let vendor = Command::new("zstd").args(["-dc", "-q"]).arg(backup.join("vendor_boot.img.zst")).output();
    let vendor = vendor.ok().filter(|o| o.status.success()).map(|o| o.stdout);
    let stock = bootimg::phone::Stock {
        image: &raw.stdout,
        vendor_ramdisk: vendor.as_deref().map(bootimg::phone::vendor_ramdisk).transpose()?,
        room: Some(partition_size),
        // From the phone's own command line, kept in its profile.
        skips_ramdisk: prof.get("boot.skip_initramfs").map(String::as_str) == Some("true"),
    };
    // `--try`: the ramdisk as the installer's `try` sends it, to prove try mode on a phone whose bootloader does
    // not start images from memory (the image goes to its test partition instead).
    let archive = match extra.try_secs {
        Some(_) if extra.phone_values => return Err("--try and --phone-values: one at a time".into()),
        Some(secs) => bootimg::phone::try_archive(&archive, secs),
        None if extra.phone_values => {
            let lines = factory_pin_lines(device)?;
            println!("image: {} dm-verity lines from the factory images in the installer's part (D104)", lines.len());
            bootimg::phone::phone_archive(&archive, &lines)
        }
        None => archive,
    };
    let built = bootimg::phone::image(&stock, &archive).map_err(|e| format!("{base}: {e}"))?;
    if built.kernel == bootimg::phone::Kernel::NoWord {
        println!("image: boot.skip_initramfs is set, but this kernel does not know the word");
    }
    let (out, ramdisk_len) = (built.bytes, built.ramdisk_len);
    let path = dir.join(format!("lumen-{base}.img"));
    fs::write(&path, &out).map_err(|e| e.to_string())?;
    let sig = secret.sign(&out, random()?)?;
    fs::write(sig_path(&path), sig).map_err(|e| e.to_string())?;
    println!(
        "image {} ({}, {} KiB, ramdisk {} KiB, kernel/DTB from stock {base}; limit {limit} s; signed, key {})",
        path.display(),
        if dev { "dev" } else { "release: bridge only in developer mode" },
        out.len() / 1024,
        ramdisk_len / 1024,
        public.id()
    );
    Ok(path)
}

/// An app of this tree: `apps/<name>/` holds its manifest and icon; its program is the crate `<name>` or the C file
/// `sdk/examples/<name>.c`. Gathered into target/app/<name>/ and packed like `xtask lum`.
fn app(device: &str, name: &str) -> R<()> {
    let src = root().join("apps").join(name);
    let program = if root().join("crates").join(name).is_dir() {
        build_as(device, name, false)?
    } else {
        sdk_c(device, Some(&format!("sdk/examples/{name}.c")))?
    };
    if let Ok(icon) = fs::read(src.join("icon")) {
        lumicon::Icon::parse(&icon).map_err(|e| format!("{}/icon: {e}", src.display()))?;
    }
    let dir = root().join("target/app").join(name);
    let _ = fs::remove_dir_all(&dir);
    let bin = dir.join("bin/aarch64");
    fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    for f in ["manifest", "icon"] {
        if src.join(f).exists() {
            fs::copy(src.join(f), dir.join(f)).map_err(|e| format!("{}/{f}: {e}", src.display()))?;
        }
    }
    fs::copy(&program, bin.join("main")).map_err(|e| e.to_string())?;
    lum_file(&dir, None)
}

/// A3 step 1: packs an app directory into a `.lum`, then reads it back as appd will (footer, signature, pages).
fn lum_file(dir: &Path, out: Option<PathBuf>) -> R<()> {
    let manifest = fs::read(dir.join("manifest")).map_err(|e| format!("{}/manifest: {e}", dir.display()))?;
    let m = lumfile::Manifest::parse(&manifest)?;
    let tree = ext4fmt::image::from_dir(dir).map_err(|e| e.to_string())?;
    // Same directory, same image: uuid and hash seed from the app id, time fixed.
    let d = crypto::sha256(m.id.as_bytes());
    let (mut uuid, mut seed) = ([0u8; 16], [0u8; 16]);
    uuid.copy_from_slice(&d[..16]);
    seed.copy_from_slice(&d[16..]);
    let params = ext4fmt::image::ImageParams { uuid, hash_seed: seed, time: 0, label: "lumen-app" };
    let image = ext4fmt::image::build(&tree, &params).map_err(|e| e.to_string())?;
    let (secret, public) = named_key("developer", "app signing key (D54: pinned to each app id at its first install)")?;
    let lum = lumfile::pack(&image, &m.id, m.version, random()?, &secret, &public, random()?)?;
    let out = out.unwrap_or_else(|| root().join("target/lum").join(format!("{}.lum", m.id)));
    if let Some(p) = out.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    fs::write(&out, &lum).map_err(|e| format!("{}: {e}", out.display()))?;
    let f = lumfile::read(lum.as_slice(), lum.len() as u64).map_err(|e| e.to_string())?;
    lumfile::check_pages(lum.as_slice(), &f).map_err(|e| e.to_string())?;
    println!(
        "built {} ({} {} v{}): {} KiB image + {} KiB tree, root {}…, key {}",
        out.display(),
        m.id,
        m.name,
        m.version,
        f.data_blocks * 4,
        f.hash_blocks * 4,
        &lumfile::hex(&f.root)[..16],
        public.id()
    );
    Ok(())
}

/// D48: the image signing key (`.private/keys/image.key`, secret, never leaves this machine; D16). Made on first
/// use from the OS's randomness, said when made; its public half is also written to `image.pub`.
fn image_key() -> R<(imgsig::Secret, imgsig::Public)> {
    named_key("image", "image signing key")
}

/// `.private/keys/<name>.key` (secret, mode 0600) and `<name>.pub`, made on first use.
fn named_key(name: &str, what: &str) -> R<(imgsig::Secret, imgsig::Public)> {
    let dir = root().join(".private/keys");
    let key = dir.join(format!("{name}.key"));
    if !key.exists() {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let (s, p) = imgsig::new_key(random()?);
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&key)
            .map_err(|e| format!("{}: {e}", key.display()))?;
        std::io::Write::write_all(&mut f, s.text(&p).as_bytes()).map_err(|e| e.to_string())?;
        fs::write(dir.join(format!("{name}.pub")), p.text()).map_err(|e| e.to_string())?;
        println!("made a new {what} {} (key {}); keep it: what it signed only installs with it", key.display(), p.id());
    }
    let text = fs::read_to_string(&key).map_err(|e| format!("{}: {e}", key.display()))?;
    imgsig::Secret::parse(&text).map_err(|e| format!("{}: {e}", key.display()))
}

fn sig_path(img: &Path) -> PathBuf {
    let mut s = img.as_os_str().to_owned();
    s.push(".sig");
    PathBuf::from(s)
}

/// D48: an image is written to the phone only with a signature by our key (`.private/keys/image.pub`).
fn check_signed(img: &Path) -> R<()> {
    let pub_path = root().join(".private/keys/image.pub");
    let public =
        imgsig::Public::parse(&fs::read_to_string(&pub_path).map_err(|e| format!("{}: {e}", pub_path.display()))?)?;
    let bytes = fs::read(img).map_err(|e| format!("{}: {e}", img.display()))?;
    let sig =
        fs::read_to_string(sig_path(img)).map_err(|_| format!("{} is not signed: refused (D48)", img.display()))?;
    public.verify(&bytes, &sig).map_err(|e| format!("{}: {e}: refused (D48)", img.display()))?;
    println!("signature ok (ml-dsa-87 + ed25519, key {})", public.id());
    Ok(())
}

fn random<const N: usize>() -> R<[u8; N]> {
    let mut b = [0u8; N];
    use std::io::Read;
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| format!("/dev/urandom: {e}"))?;
    Ok(b)
}

/// D4 install: Lumen on `boot` (only through our own bridge: the phone must be running Lumen).
fn install(device: &str) -> R<()> {
    let lum = root().join("target/debug/lum");
    let img = image(device, "0", Some("boot"), &Extra::default())?;
    check_signed(&img)?;
    let bdir = root().join(".private/backup");
    fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let bak = bdir.join(format!("boot-lum-{secs}.img"));
    let st = Command::new(&lum)
        .args(["flash", "boot", img.to_str().unwrap(), "--backup", bak.to_str().unwrap()])
        .status()
        .map_err(|e| format!("lum: {e}"))?;
    if !st.success() {
        return Err(format!("lum flash boot failed ({st}); the partition's old contents: {}", bak.display()));
    }
    println!("installed; previous boot partition saved as {}", bak.display());
    let st = Command::new(&lum).arg("reboot").status().map_err(|e| format!("lum: {e}"))?;
    st.success().then_some(()).ok_or_else(|| format!("lum reboot failed ({st})"))
}

/// Logical partition sizes on the phone running Lumen: device-mapper devices by their names (`/sys/block/dm-N`).
fn phone_lp_sizes(lum: &Path) -> R<HashMap<String, u64>> {
    let run = |cmd: &str| -> R<String> {
        let o = Command::new(lum).args(["run", "cat", cmd]).output().map_err(|e| format!("lum: {e}"))?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()).ok_or_else(|| cmd.into())
    };
    let o = Command::new(lum).args(["run", "ls", "/sys/block"]).output().map_err(|e| format!("lum: {e}"))?;
    let list = String::from_utf8_lossy(&o.stdout);
    let devs = list.split_whitespace().filter(|w| w.starts_with("dm-") && !w.contains('/'));
    let mut sizes = HashMap::new();
    for dm in devs {
        let name = run(&format!("/sys/block/{dm}/dm/name"))?;
        let sectors: u64 = run(&format!("/sys/block/{dm}/size"))?.parse().map_err(|_| format!("{dm} size"))?;
        if !name.ends_with("-verity") {
            sizes.insert(name, sectors * 512);
        }
    }
    Ok(sizes)
}

fn adb_out(args: &[&str]) -> R<String> {
    let o = adb(args).output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(format!("adb {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr)));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Writes the recovery partition only (device safety: CLAUDE.md), after backing up what is there now.
fn flash_recovery(device: &str, boot: bool) -> R<()> {
    let base = profile(device)?.get("boot.base").cloned().unwrap_or_else(|| "recovery".into());
    if base != "recovery" {
        return Err(format!("{device}'s images are built from `{base}`, not from recovery"));
    }
    let img = root().join(".private/boot/lumen-recovery.img");
    if !img.exists() {
        return Err("no image: run `cargo xtask image` first".into());
    }
    check_signed(&img)?;
    // A phone running Lumen has no adb: flash through our own bridge.
    let adb_ok = adb(&["get-state"]).output().is_ok_and(|o| o.status.success());
    if !adb_ok {
        quiet("build-lum", Command::new("cargo").args(["build", "-q", "-p", "lum"]))?;
        let lum = root().join("target/debug/lum");
        let bdir = root().join(".private/backup");
        fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let bak = bdir.join(format!("recovery-lum-{secs}.img"));
        let mut cmd = Command::new(&lum);
        cmd.args(["flash", "recovery", img.to_str().unwrap(), "--backup", bak.to_str().unwrap()]);
        if boot {
            cmd.args(["--reboot", "recovery"]);
        }
        let st = cmd.status().map_err(|e| format!("lum: {e}"))?;
        return st.success().then_some(()).ok_or_else(|| format!("lum flash failed ({st})"));
    }
    let id = adb_out(&["shell", "id -u"])?;
    if id != "0" {
        return Err("adb shell is not root".into());
    }
    let dev = adb_out(&["shell", "readlink -f /dev/block/by-name/recovery"])?;
    let part_bytes: usize =
        adb_out(&["shell", &format!("blockdev --getsize64 {dev}")])?.parse().map_err(|e| format!("size: {e}"))?;
    let len = fs::metadata(&img).map_err(|e| e.to_string())?.len() as usize;
    if len > part_bytes {
        return Err(format!("image {len} bytes > recovery partition {part_bytes} bytes"));
    }
    // 1. Back up what the partition holds now.
    let bdir = root().join(".private/backup");
    fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
    let stamp = adb_out(&["shell", "date +%Y%m%d-%H%M%S"])?;
    let bak = bdir.join(format!("recovery-{stamp}.img"));
    let o = adb(&["exec-out", &format!("dd if={dev} bs=1048576 2>/dev/null")]).output().map_err(|e| e.to_string())?;
    if o.stdout.len() != part_bytes {
        return Err(format!("backup read {} of {part_bytes} bytes", o.stdout.len()));
    }
    fs::write(&bak, &o.stdout).map_err(|e| e.to_string())?;
    println!("backup  {} ({} MiB)", bak.display(), part_bytes >> 20);
    // 2. Write, synced.
    quiet("flash", &mut adb(&["push", img.to_str().unwrap(), "/data/local/tmp/lumen-recovery.img"]))?;
    quiet(
        "flash",
        &mut adb(&[
            "shell",
            &format!("dd if=/data/local/tmp/lumen-recovery.img of={dev} bs=1048576 conv=fsync && sync"),
        ]),
    )?;
    // 3. Verify: read back exactly the image's length.
    let want = sha256_file(&img)?;
    let got = adb_out(&["shell", &format!("head -c {len} {dev} | sha256sum")])?;
    let got = got.split_whitespace().next().unwrap_or_default();
    let _ = adb_out(&["shell", "rm -f /data/local/tmp/lumen-recovery.img"]);
    if got != want {
        return Err(format!("read-back hash {got} != image {want}: restore with the backup above"));
    }
    println!("flashed recovery ({dev}), read-back sha256 ok");
    if boot {
        println!("rebooting into recovery (Lumen)");
        quiet("flash", &mut adb(&["reboot", "recovery"]))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_descriptor_for_a_replaced_image_does_not_fit() {
        let t = avb::Hashtree::from_pin_line(&format!(
            "system 1 2769170432 2769170432 4096 4096 2 2790981632 sha256 - {}",
            "ab".repeat(32)
        ))
        .unwrap();
        assert!(!fits(&t, 2080768 * 512)); // the GSI on the reference phone
        assert!(fits(&t, 2790981632));
        assert!(!fits(&t, 2790981632 - 4096));
    }

    #[test]
    fn a_release_image_with_dev_parts_is_named() {
        let f = |p: &str, b: &[u8]| (p.to_string(), b.to_vec());
        assert!(dev_parts(&[f("init", b"\x7fELF plain"), f("lumen/sm", b"/lumen/bin/")]).is_empty());
        assert!(dev_parts(&[f("lumen/lumd", b"lumd: approved computers only")]).is_empty());
        let found = dev_parts(&[f("init", b"..\0/tmp/lumen/\0.."), f("lumen/lumd", b"lumd: open bridge (D42): ..")]);
        assert_eq!(found, ["init names /tmp/lumen", "lumen/lumd names open bridge (D42)"]);
        // The shell that takes development options (S29) names itself too.
        let found = dev_parts(&[f("lumen/bin/shell", b"..\0shell: development build (takes options)\0")]);
        assert_eq!(found, ["lumen/bin/shell names shell: development build"]);
    }
}
