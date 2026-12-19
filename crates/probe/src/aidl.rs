//! `probe aidl SM [DEV]`: Lumen's AIDL service manager end to end on a binder device the phone has free. Starts
//! `SM --dev DEV`, has a child process register a service, then as a client: finds it, calls it, lists, reads the
//! debug info, waits for a notification, sees a VINTF-stable service refused when undeclared, and sees `getService`
//! of an unknown name turn into a `start aidl/...` request. `probe aidl SM DEV -- CMD...` also runs CMD while the
//! service is registered: a real libbinder as the peer.
use binder::aidl::{self, Level, ServiceManager, Wire};
use binder::parcel::Object as Obj;
use binder::{Caller, Object, Parcel, Reader};
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const ECHO: &str = "lumen.probe.IEcho";

/// A service answering code 1 with its argument prefixed.
struct Echo(Wire);

impl Object for Echo {
    fn call(&self, code: u32, d: &mut Reader, reply: Option<&mut Parcel>, _: Caller) -> Result<(), i32> {
        if code != 1 {
            return Err(binder::UNKNOWN_TRANSACTION);
        }
        d.aidl_token(self.0).map_err(|_| binder::UNKNOWN_TRANSACTION)?;
        let s = d.string16().map_err(|_| binder::UNKNOWN_TRANSACTION)?.unwrap_or_default();
        if let Some(r) = reply {
            *r = Parcel::aidl_ok();
            r.string16(Some(&format!("echo: {s}")));
        }
        Ok(())
    }
}

/// `IServiceCallback`: forwards each `onRegistration` name.
struct Callback(Wire, mpsc::Sender<String>);

impl Object for Callback {
    fn call(&self, code: u32, d: &mut Reader, _: Option<&mut Parcel>, _: Caller) -> Result<(), i32> {
        if code != 1 || d.aidl_token(self.0).is_err() {
            return Err(binder::UNKNOWN_TRANSACTION);
        }
        let name = d.string16().ok().flatten().unwrap_or_default();
        let ok = matches!(d.aidl_binder(self.0), Ok((Obj::Handle(_), _)));
        let _ = self.1.send(format!("{name}{}", if ok { "" } else { " (no binder)" }));
        Ok(())
    }
}

/// The child: register ECHO services under `names` and serve until killed.
pub fn serve(dev: &str, names: &[String]) {
    let wire = Wire::for_device(dev, &vendorrc::prop);
    let sm = match ServiceManager::open(dev, wire) {
        Ok(s) => s,
        Err(e) => return println!("serve: {dev}: {e}"),
    };
    sm.binder.spawn_looper();
    for n in names {
        let ptr = sm.binder.add(Arc::new(Echo(wire)));
        match sm.add(n, ptr, Level::System) {
            Ok(()) => println!("serve: {n} registered"),
            Err(e) => println!("serve: {n}: {e}"),
        }
    }
    sm.binder.run_looper();
}

/// `peer`: a command (another libbinder, e.g. the system's `service list`) run while the service is up.
pub fn run(sm_path: &str, dev: &str, peer: &[String]) {
    let t0 = Instant::now();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let mut sm_child =
        match Command::new(sm_path).args(["--dev", dev]).stdout(Stdio::piped()).stdin(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => return println!("{sm_path}: {e}"),
        };
    let (lines_tx, lines) = mpsc::channel();
    let out = sm_child.stdout.take().expect("piped");
    let mut answers = sm_child.stdin.take().expect("piped");
    // This probe stands in for init (D46): a name may be registered by the server child, not by the probe itself.
    let me_pid = std::process::id().to_string();
    std::thread::spawn(move || {
        for l in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let ["owner", id, pid, _uid, _name] = l.split_whitespace().collect::<Vec<_>>().as_slice() {
                let _ = writeln!(answers, "owner {id} {}", if *pid == me_pid { "no" } else { "yes" });
                continue;
            }
            let _ = lines_tx.send(l);
        }
    });
    let next = |what: &str| lines.recv_timeout(Duration::from_secs(2)).map_err(|_| format!("no {what}"));
    let mut fails = 0;
    let mut check = |ok: bool, what: String| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        fails += usize::from(!ok);
    };
    let ready = next("ready line");
    check(ready.as_deref() == Ok("ready"), format!("sm ready: {ready:?} ({:.1} ms)", ms(t0)));

    let me = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let mut child =
        Command::new(&me).args(["aidl-serve", dev, "lumen.probe.IEcho/default"]).spawn().expect("spawn the server");
    let wire = Wire::for_device(dev, &vendorrc::prop);
    let sm = ServiceManager::open(dev, wire).expect("client");
    sm.binder.spawn_looper();
    println!("wire: SDK {}, {}", wire.sdk, if wire.vendor { "VNDR" } else { "SYST" });

    // Registration from the child, heard through a notification.
    let (tx, rx) = mpsc::channel();
    let cb = sm.binder.add(Arc::new(Callback(wire, tx)));
    if let Some(code) = sm.codes.register_for_notifications {
        let mut p = Parcel::aidl(wire, aidl::MANAGER);
        p.string16(Some("lumen.probe.IEcho/default"));
        p.aidl_local(wire, cb, Level::System);
        let r = sm.binder.call(0, code, &p, false).map_err(|e| e.to_string());
        let r = r.and_then(|r| r.expect("two-way").reader().aidl_status().map_err(|e| e.to_string()));
        check(r.is_ok(), format!("registerForNotifications: {r:?}"));
        let heard = rx.recv_timeout(Duration::from_secs(2));
        check(heard.as_deref() == Ok("lumen.probe.IEcho/default"), format!("notified: {heard:?} ({:.1} ms)", ms(t0)));
    } else {
        std::thread::sleep(Duration::from_millis(300));
    }

    let found = sm.check("lumen.probe.IEcho/default");
    match &found {
        Ok(Some((remote, word))) => {
            check(true, format!("checkService: handle {}, stability word {word:#x}", remote.handle));
            let mut p = Parcel::aidl(wire, ECHO);
            p.string16(Some("hi"));
            let t = Instant::now();
            let got = remote.call(1, &p, false).map_err(|e| e.to_string()).and_then(|r| {
                let r = r.expect("two-way");
                let mut d = r.reader();
                d.aidl_status().map_err(|e| e.to_string())?;
                d.string16().map_err(|e| e.to_string())
            });
            check(got.as_ref().ok() == Some(&Some("echo: hi".into())), format!("call: {got:?} ({:.3} ms)", ms(t)));
        }
        other => check(false, format!("checkService: {:?}", other.as_ref().map(|o| o.is_some()))),
    }
    // A name from a caller init would not vouch for is refused (D37).
    let mine = sm.binder.add(Arc::new(Echo(wire)));
    let refused = sm.add("lumen.probe.ISelf/default", mine, Level::System);
    check(refused.is_err(), format!("a name from an unvouched caller is refused: {refused:?}"));
    let list = sm.list();
    check(
        list.as_ref().is_ok_and(|l| l.iter().any(|n| n == "lumen.probe.IEcho/default")),
        format!("listServices: {list:?}"),
    );
    if let Some((cmd, args)) = peer.split_first() {
        let t = Instant::now();
        match Command::new(cmd).args(args).output() {
            Ok(o) => {
                print!("peer {cmd} ({:.1} ms, {}):\n{}", ms(t), o.status, String::from_utf8_lossy(&o.stdout));
                eprint!("{}", String::from_utf8_lossy(&o.stderr));
            }
            Err(e) => check(false, format!("peer {cmd}: {e}")),
        }
    }
    if let Some(code) = sm.codes.get_service_debug_info {
        let r = sm.binder.call(0, code, &Parcel::aidl(wire, aidl::MANAGER), false);
        let info = r.map_err(|e| e.to_string()).and_then(|r| {
            let r = r.expect("two-way");
            let mut d = r.reader();
            d.aidl_status().map_err(|e| e.to_string())?;
            let n = d.i32().map_err(|e| e.to_string())?;
            (0..n)
                .map(|_| {
                    d.i32()?;
                    d.aidl_parcelable(|d| Ok((d.string16()?.unwrap_or_default(), d.i32()?)))
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())
        });
        let pid = child.id() as i32;
        check(info.as_ref().is_ok_and(|v| v.iter().any(|(_, p)| *p == pid)), format!("getServiceDebugInfo: {info:?}"));
    }

    // A VINTF-stable service nobody declared is refused (on /dev/binder, as AOSP).
    if !dev.ends_with("vndbinder") && wire.sdk >= 30 {
        let ptr = sm.binder.add(Arc::new(Echo(wire)));
        let r = sm.add("lumen.probe.IUndeclared/default", ptr, Level::Vintf);
        check(
            matches!(r, Err(binder::Error::Exception(aidl::EX_ILLEGAL_ARGUMENT, _))),
            format!("undeclared VINTF service refused: {r:?}"),
        );
    }

    // getService of an unknown name asks init to start it.
    let mut p = Parcel::aidl(wire, aidl::MANAGER);
    p.string16(Some("lumen.probe.IMissing/default"));
    let r = sm.binder.call(0, sm.codes.get, &p, false);
    drop(r);
    let line = next("start line");
    check(line.as_deref() == Ok("start aidl/lumen.probe.IMissing/default"), format!("start request: {line:?}"));

    // The child dies: its service goes.
    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(Duration::from_millis(50));
    let gone = sm.check("lumen.probe.IEcho/default").map(|o| o.is_none());
    check(matches!(gone, Ok(true)), format!("dead service forgotten: {gone:?}"));

    let _ = sm_child.kill();
    let _ = sm_child.wait();
    println!(
        "aidl {dev}: {} ({:.1} ms)",
        if fails == 0 { "all ok".to_string() } else { format!("{fails} failed") },
        ms(t0)
    );
}
