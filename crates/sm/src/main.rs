//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! `sm`: Lumen's AIDL service manager, the context manager of a binder device. On `/dev/binder` the stable AIDL
//! HALs of newer vendors (Android 11+) register with it; `/dev/vndbinder` carries vendor-internal services.
//! It speaks `android.os.IServiceManager` in the encoding and method order of the peer libbinder's release, read
//! from what the phone ships (`binder::aidl::Wire`, `Codes`); Android 10 and older, the `svcmgr` protocol.
//!
//! `sm [--dev /dev/binder] [--root DIR]`: DIR (default `/`) holds the VINTF manifests that answer `isDeclared`
//! and friends, and that a VINTF-stable service must be declared in (on `/dev/binder`, as AOSP checks). It tells
//! init on stdout, one line each: `ready` once it serves, `start aidl/<name>` when a client asks for a service
//! that is not registered (init starts the vendor service whose `interface aidl` line names it), `owner …` to ask
//! whether a caller may register a name (D37, D46: only the vendor service whose script declares it, as that
//! script's user; AOSP asks SELinux). Logs: stderr.
//!
//! Not done: client callbacks (accepted, never fired: a lazy HAL stays up),
//! `getConnectionInfo` (always null: no accessor or RPC services).
// Every program on the phone may call this manager: no index, no unwrap.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

mod registry;

use binder::aidl::{self, Level, Method, Wire};
use binder::parcel::Object as Obj;
use binder::{Binder, Caller, Object, Parcel, Reader, Remote};
use registry::{Registry, Service};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// A binder the manager holds: a strong reference (`None` in a probe made only to compare), equal by handle.
#[derive(Clone)]
struct Held {
    handle: u32,
    _strong: Option<Arc<Remote>>,
}

impl PartialEq for Held {
    fn eq(&self, o: &Held) -> bool {
        self.handle == o.handle
    }
}

fn probe(handle: u32) -> Held {
    Held { handle, _strong: None }
}

/// Why a call failed: an AIDL exception.
struct Fail(i32, String);

fn fail<T>(code: i32, msg: impl Into<String>) -> Result<T, Fail> {
    Err(Fail(code, msg.into()))
}

fn malformed(e: impl std::fmt::Display) -> Fail {
    Fail(aidl::EX_ILLEGAL_ARGUMENT, e.to_string())
}

struct Manager {
    binder: Arc<Binder>,
    wire: Wire,
    codes: aidl::Codes,
    /// Empty on `/dev/vndbinder` (vndservicemanager declares nothing).
    manifest: vintf::Manifest,
    vintf_checks: bool,
    registry: Mutex<Registry<Held>>,
    watched: Mutex<HashSet<u32>>,
    init: Arc<lsys::initlink::InitLink>,
}

fn log(s: &str) {
    eprintln!("sm: {s}");
}

fn tell_init(line: &str) {
    lsys::initlink::say(line);
}

impl Manager {
    fn registry(&self) -> std::sync::MutexGuard<'_, Registry<Held>> {
        self.registry.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A strong reference to `handle`, its death watched once.
    fn hold(self: &Arc<Self>, handle: u32) -> Held {
        if self.watched.lock().unwrap_or_else(|p| p.into_inner()).insert(handle) {
            let me = Arc::downgrade(self);
            self.binder.on_death(handle, move || {
                if let Some(m) = me.upgrade() {
                    let names = m.registry().forget(&probe(handle));
                    m.watched.lock().unwrap_or_else(|p| p.into_inner()).remove(&handle);
                    if !names.is_empty() {
                        log(&format!("died: {}", names.join(", ")));
                    }
                }
            });
        }
        Held { handle, _strong: Some(Arc::new(self.binder.remote(handle))) }
    }

    /// `IServiceCallback::onRegistration` (one-way; made with no lock held).
    fn tell(&self, callbacks: &[Held], name: &str, s: (u32, u32)) {
        for cb in callbacks {
            let mut p = Parcel::aidl(self.wire, aidl::SERVICE_CALLBACK);
            p.string16(Some(name));
            p.aidl_remote(self.wire, Some(s));
            if let Err(e) = self.binder.call(cb.handle, 1, &p, true) {
                log(&format!("telling a callback of {name}: {e}"));
            }
        }
    }

    fn name(&self, d: &mut Reader) -> Result<String, Fail> {
        let n = d.string16().map_err(malformed)?.unwrap_or_default();
        if !registry::valid_name(&n) {
            return fail(aidl::EX_ILLEGAL_ARGUMENT, format!("invalid service name {n:?}"));
        }
        Ok(n)
    }

    fn remote(&self, d: &mut Reader, what: &str) -> Result<(u32, u32), Fail> {
        match d.aidl_binder(self.wire).map_err(malformed)? {
            (Obj::Handle(h), word) => Ok((h, word)),
            (Obj::Null, _) => fail(aidl::EX_NULL_POINTER, format!("null {what}")),
            _ => fail(aidl::EX_ILLEGAL_ARGUMENT, format!("{what} is not a remote binder")),
        }
    }

    /// One manager call; `ok` writes the success status (none in `svcmgr`) once arguments are checked.
    fn serve(self: &Arc<Self>, m: Method, d: &mut Reader, r: &mut Parcel, from: Caller) -> Result<(), Fail> {
        let status = self.codes.status;
        let ok = |r: &mut Parcel| {
            if status {
                r.i32(aidl::EX_NONE)
            }
        };
        match m {
            Method::Get | Method::Check => {
                let name = d.string16().map_err(malformed)?.unwrap_or_default();
                let found = self.registry().get(&name).map(|s| (s.binder.handle, s.word));
                if found.is_none() && m == Method::Get && registry::valid_name(&name) && lsys::initlink::plain(&name) {
                    tell_init(&format!("start aidl/{name}"));
                }
                ok(r);
                r.aidl_remote(self.wire, found);
            }
            Method::Add => {
                let name = self.name(d)?;
                let (h, word) = self.remote(d, "service")?;
                if status {
                    d.bool().map_err(malformed)?;
                } else {
                    d.i32().map_err(malformed)?;
                }
                let priority = d.i32().unwrap_or(aidl::PRIORITY_ALL);
                if self.vintf_checks
                    && self.wire.level_of(word) == Level::Vintf as u32
                    && self.manifest.aidl(&name).is_none()
                {
                    return fail(aidl::EX_ILLEGAL_ARGUMENT, format!("{name} is VINTF-stable but not declared"));
                }
                // D37, D46: only the vendor service whose script declares the name, as that script's user.
                if !self.init.may_register(from.pid, from.euid, &name) {
                    log(&format!("{name}: refused from pid {} (uid {}): not its declared owner", from.pid, from.euid));
                    return fail(aidl::EX_SECURITY, format!("{name}: not its declared owner"));
                }
                let held = self.hold(h);
                let tell = self.registry().add(&name, Service { binder: held, word, pid: from.pid, priority });
                log(&format!("{name} registered (pid {})", from.pid));
                self.tell(&tell, &name, (h, word));
                if status {
                    ok(r);
                } else {
                    r.i32(0);
                }
            }
            Method::List => {
                if status {
                    let names = self.registry().list(d.i32().map_err(malformed)?);
                    ok(r);
                    r.aidl_strings(Some(&names.iter().map(String::as_str).collect::<Vec<_>>()));
                } else {
                    // svcmgr: the name at an index; past the end, a failed call.
                    let i = d.i32().map_err(malformed)?;
                    let names = self.registry().list(aidl::PRIORITY_ALL);
                    let Some(n) = usize::try_from(i).ok().and_then(|i| names.get(i)) else {
                        return fail(aidl::EX_ILLEGAL_ARGUMENT, "no such index");
                    };
                    r.string16(Some(n));
                }
            }
            Method::RegisterForNotifications => {
                let name = self.name(d)?;
                let (h, _) = self.remote(d, "callback")?;
                let cb = self.hold(h);
                let now = self.registry().listen(&name, cb.clone()).map(|s| (s.binder.handle, s.word));
                ok(r);
                if let Some(s) = now {
                    self.tell(&[cb], &name, s);
                }
            }
            Method::UnregisterForNotifications => {
                let name = self.name(d)?;
                let (h, _) = self.remote(d, "callback")?;
                if !self.registry().unlisten(&name, &probe(h)) {
                    return fail(aidl::EX_ILLEGAL_STATE, "no such callback");
                }
                ok(r);
            }
            Method::IsDeclared => {
                let name = d.string16().map_err(malformed)?.unwrap_or_default();
                ok(r);
                r.bool(self.manifest.aidl(&name).is_some());
            }
            Method::GetDeclaredInstances => {
                let ty = d.string16().map_err(malformed)?.unwrap_or_default();
                let v = self.manifest.aidl_instances(&ty);
                ok(r);
                r.aidl_strings(Some(&v.iter().map(String::as_str).collect::<Vec<_>>()));
            }
            Method::UpdatableViaApex => {
                let name = d.string16().map_err(malformed)?.unwrap_or_default();
                ok(r);
                r.string16(self.manifest.aidl(&name).and_then(|e| e.apex.as_deref()));
            }
            Method::GetUpdatableNames => {
                let apex = d.string16().map_err(malformed)?.unwrap_or_default();
                let v: Vec<String> = self
                    .manifest
                    .entries
                    .iter()
                    .filter(|e| e.format == vintf::Format::Aidl && e.apex.as_deref() == Some(apex.as_str()))
                    .map(|e| format!("{}.{}/{}", e.package, e.interface, e.instance))
                    .collect();
                ok(r);
                r.aidl_strings(Some(&v.iter().map(String::as_str).collect::<Vec<_>>()));
            }
            Method::GetConnectionInfo => {
                ok(r);
                r.i32(0); // null ConnectionInfo
            }
            Method::RegisterClientCallback => {
                self.name(d)?;
                self.remote(d, "service")?;
                self.remote(d, "callback")?;
                ok(r);
            }
            Method::TryUnregisterService => {
                let name = self.name(d)?;
                let (h, _) = self.remote(d, "service")?;
                if !self.registry().remove(&name, &probe(h)) {
                    return fail(aidl::EX_ILLEGAL_STATE, format!("{name} is not that binder's"));
                }
                log(&format!("{name} unregistered"));
                ok(r);
            }
            Method::GetServiceDebugInfo => {
                let v = self.registry().debug();
                ok(r);
                r.i32(v.len() as i32);
                for (name, pid) in v {
                    r.i32(1);
                    r.aidl_parcelable(|p| {
                        p.string16(Some(&name));
                        p.i32(pid);
                    });
                }
            }
        }
        Ok(())
    }
}

/// The served object.
struct Served(Arc<Manager>);

impl Object for Served {
    fn call(&self, code: u32, d: &mut Reader, reply: Option<&mut Parcel>, from: Caller) -> Result<(), i32> {
        let m = &self.0;
        let mut scratch = Parcel::new();
        let r = reply.unwrap_or(&mut scratch);
        match code {
            aidl::PING => return Ok(()),
            aidl::INTERFACE => {
                r.string16(Some(aidl::MANAGER));
                return Ok(());
            }
            _ => {}
        }
        let Some(method) = m.codes.method(code) else { return Err(binder::UNKNOWN_TRANSACTION) };
        if let Err(e) = d.aidl_token(m.wire) {
            log(&format!("code {code} from pid {}: {e}", from.pid));
            return Err(BAD_TYPE);
        }
        let res = m.serve(method, d, r, from);
        if let Err(Fail(code, msg)) = &res {
            log(&format!("{method:?} from pid {}: {msg} (exception {code})", from.pid));
        }
        match res {
            Ok(()) => Ok(()),
            Err(Fail(code, msg)) if m.codes.status => {
                *r = Parcel::aidl_exception(code, &msg);
                Ok(())
            }
            // svcmgr answers a failure with a bare error status.
            Err(Fail(_, _)) => Err(-22),
        }
    }
}

/// libbinder's `BAD_TYPE`: generated code's answer to a token it does not accept.
const BAD_TYPE: i32 = i32::MIN + 1;

fn main() {
    // init starts this with a seccomp allow-list (D45): name a refused syscall, then end by SIGSYS.
    lsys::sandbox::report_violations();
    let (mut dev, mut root) = ("/dev/binder".to_string(), "/".to_string());
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--dev" => dev = args.next().unwrap_or(dev),
            "--root" => root = args.next().unwrap_or(root),
            _ => return eprintln!("usage: sm [--dev /dev/binder] [--root DIR]"),
        }
    }
    let t = std::time::Instant::now();
    let wire = Wire::for_device(&dev, &vendorrc::prop);
    let vnd = dev.ends_with("vndbinder");
    let manifest = if vnd { vintf::Manifest::default() } else { vintf::Manifest::load(std::path::Path::new(&root)) };
    let declared = manifest.entries.iter().filter(|e| e.format == vintf::Format::Aidl).count();
    log(&format!(
        "{dev}: Android SDK {} wire ({}), {declared} AIDL instances declared",
        wire.sdk,
        if wire.vendor { "VNDR" } else { "SYST" }
    ));
    let binder = match Binder::open(&dev) {
        Ok(b) => b,
        Err(e) => return log(&format!("{dev}: {e}")),
    };
    let m = Arc::new(Manager {
        binder: binder.clone(),
        wire,
        codes: aidl::Codes::for_sdk(wire.sdk),
        manifest,
        vintf_checks: !vnd,
        registry: Mutex::default(),
        watched: Mutex::default(),
        init: lsys::initlink::InitLink::start(),
    });
    // Before becoming the manager: it may wait for the previous one's death notice, which a looper receives.
    binder.spawn_looper();
    if let Err(e) = binder.become_manager(Arc::new(Served(m))) {
        log(&format!("becoming the context manager of {dev}: {e}"));
        std::process::exit(1);
    }
    log(&format!("serving ({:.1} ms)", t.elapsed().as_secs_f64() * 1e3));
    tell_init("ready");
    binder.run_looper();
}
