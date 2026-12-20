//! `probe hal [secs]` (G1.2 B2/B3 on the device, before init does it): Lumen's own hwservicemanager (`hwsm`, next
//! to this binary) as handle 0 of /dev/hwbinder, the vendor's display HALs started when it asks for them (the
//! service that serves the interface, found in the vendor's scripts by `interface` line or by the binary's own
//! `registerAsService` imports), then the allocator and composer the VINTF manifest declares fetched, asked for their
//! interface chains, and everything stopped after `secs` (default 3). Generic: nothing here names a vendor.
use binder::hidl::ServiceManager;
use std::io::BufRead;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use vintf::{Format, Manifest, Transport};

/// The display HAL packages Lumen needs from a HIDL vendor, most wanted first.
const WANT: [&str; 2] = ["android.hardware.graphics.allocator", "android.hardware.graphics.composer"];

pub fn run(secs: u64) {
    let t0 = Instant::now();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let manifest = Manifest::load(Path::new("/"));
    // The newest declared version of each wanted package, over hwbinder.
    let mut targets = vec![];
    for pkg in WANT {
        let best = manifest
            .entries
            .iter()
            .filter(|e| e.package == pkg && e.transport == Some(Transport::Hwbinder))
            .max_by_key(|e| e.version);
        match best {
            Some(e) => targets
                .push((format!("{}@{}.{}::{}", e.package, e.version.0, e.version.1, e.interface), e.instance.clone())),
            None => println!("manifest: no HIDL {pkg} declared"),
        }
    }
    for a in manifest
        .entries
        .iter()
        .filter(|a| a.format == Format::Aidl && a.package.starts_with("android.hardware.graphics."))
    {
        println!("manifest: AIDL {}.{}/{} declared (AIDL composer3 path: not yet)", a.package, a.interface, a.instance);
    }
    // Init runs the manager (G1.2 B3 boot): only the client part here.
    let area = std::fs::read("/dev/__properties__").unwrap_or_default();
    if props::get(&area, "hwservicemanager.ready").as_deref() == Some("true") {
        println!("init's hwservicemanager is serving: client only");
        return fetch(&targets);
    }
    // ueventd's part (init does it at boot once it carries this): node owners and modes from the rules.
    let (rules, warn) = vendorrc::ueventd::Rules::load();
    let (n, errs) = rules.apply_tree("/dev");
    println!("ueventd rules: {} lines, {n} nodes set, {} warnings, {} errors", rules.len(), warn.len(), errs.len());
    for w in warn.iter().chain(&errs).take(8) {
        println!("  {w}");
    }
    let scripts = vendorrc::Scripts::vendor();
    let names = vendorrc::Names::android();
    let own = scripts.ownership();
    let (n, errs) = vendorrc::apply_ownership(&own, &names, Path::new("/"));
    println!("vendor ownership lines: {} in boot blocks, {n} applied, {} errors", own.len(), errs.len());
    for e in errs.iter().take(8) {
        println!("  {e}");
    }
    println!(
        "vendor scripts: {} services; manifest: {} HIDL + {} AIDL instances ({:.1} ms)",
        scripts.services.len(),
        manifest.entries.iter().filter(|e| e.format == Format::Hidl).count(),
        manifest.entries.iter().filter(|e| e.format == Format::Aidl).count(),
        ms(t0)
    );

    let me = std::env::current_exe().unwrap_or_default();
    let hwsm = me.with_file_name("hwsm");
    let mut mgr = match std::process::Command::new(&hwsm).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn() {
        Ok(c) => c,
        Err(e) => return println!("{}: {e}", hwsm.display()),
    };
    let children: Arc<Mutex<Vec<(String, Child)>>> = Arc::default();
    let (ready_tx, ready_rx) = mpsc::channel();
    {
        // The manager's control lines: `ready`, `start <interface>` (a declared HAL a client asked for).
        let out = mgr.stdout.take().expect("piped");
        let children = children.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if line == "ready" {
                    // init's part once it carries this: the property libhidl waits for before registering.
                    let r = set_property("hwservicemanager.ready", "true");
                    println!("hwservicemanager.ready=true: {r:?}");
                    let _ = ready_tx.send(());
                } else if let Some(iface) = line.strip_prefix("start ") {
                    let Some(sv) = scripts.serving(iface) else {
                        println!("start {iface}: no vendor service serves it");
                        continue;
                    };
                    let mut ch = children.lock().unwrap();
                    if ch.iter().any(|(n, _)| *n == sv.name) {
                        continue;
                    }
                    match sv.command(&names).and_then(|mut c| c.spawn().map_err(|e| e.to_string())) {
                        Ok(c) => {
                            println!(
                                "start {iface}: service {} ({}, user {}, pid {}) at {:.1} ms",
                                sv.name,
                                sv.argv[0],
                                sv.user.as_deref().unwrap_or("root"),
                                c.id(),
                                ms(t0)
                            );
                            ch.push((sv.name.clone(), c));
                        }
                        Err(e) => println!("start {iface}: {e}"),
                    }
                }
            }
        });
    }
    if ready_rx.recv_timeout(Duration::from_secs(2)).is_err() {
        println!("hwsm never said ready");
    } else {
        println!("hwsm ready at {:.1} ms", ms(t0));
        fetch(&targets);
        std::thread::sleep(Duration::from_secs(secs));
    }
    let mut ch = children.lock().unwrap();
    ch.push(("hwsm".into(), mgr));
    for (name, c) in ch.iter_mut() {
        let _ = lsys::signal(c.id() as i32, lsys::SIGTERM);
        let st = c.wait();
        println!("{name}: ended {st:?}");
    }
}

/// Each target fetched from the manager (started on demand by whoever runs it), its chain asked; then the list.
fn fetch(targets: &[(String, String)]) {
    match ServiceManager::open() {
        Err(e) => println!("open /dev/hwbinder: {e:?}"),
        Ok(sm) => {
            for (fq, inst) in targets {
                let t = Instant::now();
                match sm.wait_for(fq, inst, Duration::from_secs(5)) {
                    Ok(Some(o)) => {
                        let chain = binder::hidl::chain(&o);
                        println!(
                            "{fq}/{inst}: registered in {:.1} ms, chain {chain:?}",
                            t.elapsed().as_secs_f64() * 1e3
                        );
                    }
                    Ok(None) => println!("{fq}/{inst}: not registered within 5 s"),
                    Err(e) => println!("{fq}/{inst}: {e:?}"),
                }
            }
            match sm.list() {
                Ok(l) => println!("registered: {l:?}"),
                Err(e) => println!("list: {e:?}"),
            }
        }
    }
}

/// Keymaster 4.0 `getHardwareInfo` (transaction 1): security level (0 software, 1 TEE, 2 StrongBox), name, author.
pub fn keymaster() {
    let sm = match ServiceManager::open() {
        Ok(sm) => sm,
        Err(e) => return println!("open /dev/hwbinder: {e:?}"),
    };
    let fq = "android.hardware.keymaster@4.0::IKeymasterDevice";
    let t = Instant::now();
    let km = match sm.wait_for(fq, "default", Duration::from_secs(5)) {
        Ok(Some(o)) => o,
        other => return println!("{fq}/default: {other:?}"),
    };
    println!("{fq}/default in {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    let r = match km.call(1, &binder::parcel::Parcel::hidl(fq), false) {
        Ok(Some(r)) => r,
        other => return println!("getHardwareInfo: {:?}", other.map(|r| r.is_some())),
    };
    let mut p = r.reader();
    let status = p.hidl_status();
    let level = p.u32();
    let name = p.hidl_string();
    let author = p.hidl_string();
    println!("getHardwareInfo: status {status:?} level {level:?} name {name:?} author {author:?}");
}

/// Sets a property by asking init's property socket, as every program on the phone does (AUDIT O6: init is
/// the only writer of the property area, and what a second process writes there init no longer sees). The
/// request as bionic sends it: command, then name and value each with its length, little-endian; the answer is
/// one number, 0 for done.
fn set_property(name: &str, value: &str) -> Result<(), String> {
    use std::io::{Read, Write};
    const SOCKET: &str = "/dev/socket/property_service";
    const SETPROP2: u32 = 0x0002_0001;
    let mut m = SETPROP2.to_le_bytes().to_vec();
    for part in [name, value] {
        m.extend_from_slice(&(part.len() as u32).to_le_bytes());
        m.extend_from_slice(part.as_bytes());
    }
    let mut s = std::os::unix::net::UnixStream::connect(SOCKET).map_err(|e| format!("{SOCKET}: {e}"))?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(5))).map_err(|e| e.to_string())?;
    s.write_all(&m).map_err(|e| e.to_string())?;
    let mut answer = [0u8; 4];
    s.read_exact(&mut answer).map_err(|e| format!("no answer from init: {e}"))?;
    match u32::from_le_bytes(answer) {
        0 => Ok(()),
        code => Err(format!("init refused it (code {code:#x})")),
    }
}
