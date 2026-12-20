//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! `hwsm`: Lumen's hwbinder service manager, the context manager of `/dev/hwbinder`. HIDL HALs register with it
//! and clients find them through it (`android.hidl.manager@1.2::IServiceManager`, which libhidl in the vendor's
//! processes speaks).
//!
//! `hwsm [--root DIR]` reads the VINTF manifests under DIR (default `/`) to answer `getTransport` and to know
//! which HALs may be started on demand. It talks to init on stdout, one line each: `ready` once it serves (init
//! then sets `hwservicemanager.ready`), `start <fqName>/<instance>` when a client asks for a declared HAL that
//! is not registered, `owner …` to ask whether a caller may register a name (D37, D46: only the vendor service
//! whose script declares it, as that script's user; refused and logged otherwise). Logs go to stderr.
//!
//! Not served: `ITokenManager` (no Lumen user). Client callbacks (lazy HALs) are accepted but never fire, so a
//! lazy HAL stays up once started.
// The maker's programs call this manager: no index, no unwrap.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

mod book;

use binder::hidl::{self, manager as code};
use binder::parcel::Object as Obj;
use binder::{Binder, Caller, Object, Parcel, Reader, Remote};
use book::Book;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

const CHAIN: [&str; 4] = [
    "android.hidl.manager@1.2::IServiceManager",
    "android.hidl.manager@1.1::IServiceManager",
    hidl::MANAGER,
    hidl::BASE,
];

/// A service or listener held by the manager: one strong reference per remote object, shared.
#[derive(Clone)]
struct Held(Arc<Remote>);

impl PartialEq for Held {
    fn eq(&self, o: &Held) -> bool {
        self.0.handle == o.0.handle
    }
}

struct Manager {
    binder: Arc<Binder>,
    manifest: vintf::Manifest,
    book: Mutex<Book<Held>>,
    /// Handles whose death we already watch.
    watched: Mutex<HashSet<u32>>,
    init: Arc<lsys::initlink::InitLink>,
}

fn log(s: &str) {
    eprintln!("hwsm: {s}");
}

/// The bad-argument answer for a malformed call.
fn bad<T>(_: impl std::fmt::Debug) -> Result<T, i32> {
    Err(hidl::EX_ILLEGAL_ARGUMENT)
}

impl Manager {
    /// Keep a strong reference to `handle` and remember it, watching its death.
    fn hold(self: &Arc<Self>, handle: u32) -> Held {
        let held = Held(Arc::new(self.binder.remote(handle)));
        if self.watched.lock().unwrap_or_else(|p| p.into_inner()).insert(handle) {
            let me = Arc::downgrade(self);
            let gone = held.clone();
            self.binder.on_death(handle, move || {
                if let Some(m) = me.upgrade() {
                    m.died(&gone);
                }
            });
        }
        held
    }

    fn died(&self, gone: &Held) {
        let names = self.book.lock().unwrap_or_else(|p| p.into_inner()).forget(gone);
        self.watched.lock().unwrap_or_else(|p| p.into_inner()).remove(&gone.0.handle);
        if !names.is_empty() {
            log(&format!("died: {}", names.join(", ")));
        }
    }

    /// Tell listeners (one-way calls, made with no lock held).
    fn tell(&self, tell: Vec<book::Tell<Held>>, preexisting: bool) {
        for (l, fq, instance) in tell {
            let mut p = Parcel::hidl(hidl::NOTIFICATION);
            p.hidl_string(&fq);
            p.hidl_string(&instance);
            p.bool(preexisting);
            if let Err(e) = l.0.call(hidl::ON_REGISTRATION, &p, true) {
                log(&format!("telling a listener of {fq}/{instance}: {e}"));
            }
        }
    }

    fn register(self: &Arc<Self>, chain: Vec<String>, instance: &str, handle: u32, from: Caller) -> bool {
        let Some(top) = chain.first() else { return false };
        // The most derived interface names the service; its parents come with it, as a HAL registers its chain.
        let name = format!("{top}/{instance}");
        // A script declares the interface version it was written for; the HAL may register a newer minor version
        // of it, which extends it (its chain holds the declared one), as Android's manager allows.
        // Oldest first: a script usually names the first version.
        let declared = chain
            .iter()
            .rev()
            .filter(|c| extends(top, c))
            .any(|c| self.init.may_register(from.pid, from.euid, &format!("{c}/{instance}")));
        if !declared {
            log(&format!("{name}: refused from pid {} (uid {}): not its declared owner", from.pid, from.euid));
            return false;
        }
        let s = self.hold(handle);
        let tell = self.book.lock().unwrap_or_else(|p| p.into_inner()).add(&chain, instance, s);
        log(&format!("{name} registered"));
        self.tell(tell, false);
        true
    }

    /// The interface chain a service reports (asked while its registration call waits for us: binder serves our
    /// call on the thread that made it).
    fn chain_of(&self, handle: u32) -> Option<Vec<String>> {
        let r = self.binder.call(handle, hidl::INTERFACE_CHAIN, &Parcel::hidl(hidl::BASE), false).ok()??;
        let mut p = r.reader();
        p.hidl_status().ok()?;
        p.hidl_strings().ok()
    }

    fn serve(self: &Arc<Self>, code: u32, d: &mut Reader, r: &mut Parcel, from: Caller) -> Result<(), i32> {
        let manager_call = code < 0x0f00_0000;
        if manager_call {
            d.hidl_check(&CHAIN[..3]).map_err(|_| hidl::EX_ILLEGAL_ARGUMENT)?;
        } else {
            d.cstr().map_err(|_| hidl::EX_ILLEGAL_ARGUMENT)?;
        }
        r.i32(hidl::EX_NONE);
        let book = || self.book.lock().unwrap_or_else(|p| p.into_inner());
        match code {
            code::GET => {
                let (fq, inst) = (d.hidl_string().or_else(bad)?, d.hidl_string().or_else(bad)?);
                let found = book().get(&fq, &inst).map(|s| s.0.handle);
                match found {
                    Some(h) => r.handle(h),
                    None => {
                        if self.manifest.transport(&fq, &inst) == Some(vintf::Transport::Hwbinder)
                            && lsys::initlink::plain(&fq)
                            && lsys::initlink::plain(&inst)
                        {
                            lsys::initlink::say(&format!("start {fq}/{inst}"));
                        }
                        r.null_binder()
                    }
                }
            }
            code::ADD | code::ADD_WITH_CHAIN => {
                let inst = d.hidl_string().or_else(bad)?;
                let Obj::Handle(h) = d.binder().or_else(bad)? else { return bad("local or null service") };
                let chain = if code == code::ADD { self.chain_of(h) } else { d.hidl_strings().ok() };
                r.bool(self.register(chain.unwrap_or_default(), &inst, h, from));
            }
            code::GET_TRANSPORT => {
                let (fq, inst) = (d.hidl_string().or_else(bad)?, d.hidl_string().or_else(bad)?);
                let t = match self.manifest.transport(&fq, &inst) {
                    Some(vintf::Transport::Hwbinder) => hidl::Transport::Hwbinder,
                    Some(vintf::Transport::Passthrough) => hidl::Transport::Passthrough,
                    None => hidl::Transport::Undeclared,
                };
                r.u32(t as u32);
            }
            code::LIST => r.hidl_strings(&book().list().iter().map(String::as_str).collect::<Vec<_>>()),
            code::LIST_BY_INTERFACE => {
                let v = book().instances(&d.hidl_string().or_else(bad)?);
                r.hidl_strings(&v.iter().map(String::as_str).collect::<Vec<_>>());
            }
            code::LIST_MANIFEST_BY_INTERFACE => {
                let v = self.manifest.instances(&d.hidl_string().or_else(bad)?);
                r.hidl_strings(&v.iter().map(String::as_str).collect::<Vec<_>>());
            }
            code::REGISTER_FOR_NOTIFICATIONS => {
                let (fq, inst) = (d.hidl_string().or_else(bad)?, d.hidl_string().or_else(bad)?);
                let Obj::Handle(h) = d.binder().or_else(bad)? else { return bad("local or null listener") };
                let l = self.hold(h);
                let tell = book().listen(&fq, &inst, l);
                r.bool(true);
                self.tell(tell, true);
            }
            code::UNREGISTER_FOR_NOTIFICATIONS => {
                let (fq, inst) = (d.hidl_string().or_else(bad)?, d.hidl_string().or_else(bad)?);
                let Obj::Handle(h) = d.binder().or_else(bad)? else { return bad("local or null listener") };
                let l = Held(Arc::new(self.binder.remote(h)));
                r.bool(book().unlisten(&fq, &inst, &l));
            }
            code::TRY_UNREGISTER => {
                let (fq, inst) = (d.hidl_string().or_else(bad)?, d.hidl_string().or_else(bad)?);
                let Obj::Handle(h) = d.binder().or_else(bad)? else { return bad("local or null service") };
                let s = Held(Arc::new(self.binder.remote(h)));
                let gone = book().remove(&fq, &inst, &s);
                if gone {
                    log(&format!("{fq}/{inst} unregistered"));
                }
                r.bool(gone);
            }
            code::REGISTER_CLIENT_CALLBACK | code::UNREGISTER_CLIENT_CALLBACK => r.bool(true),
            code::REGISTER_PASSTHROUGH_CLIENT => {}
            code::DEBUG_DUMP => r.hidl_vec_raw(&[], 0),
            hidl::INTERFACE_CHAIN => r.hidl_strings(&CHAIN),
            hidl::INTERFACE_DESCRIPTOR => r.hidl_string(CHAIN[0]),
            hidl::PING | hidl::SYSPROPS_CHANGED | hidl::HAL_INSTRUMENTATION => {}
            _ => return Err(binder::UNKNOWN_TRANSACTION),
        }
        Ok(())
    }
}

/// The served object: forwards to the manager it belongs to.
struct Served(Arc<Manager>);

impl Object for Served {
    fn call(&self, code: u32, d: &mut Reader, reply: Option<&mut Parcel>, from: Caller) -> Result<(), i32> {
        let mut scratch = Parcel::new();
        self.0.serve(code, d, reply.unwrap_or(&mut scratch), from)
    }
}

fn main() {
    // init starts this with a seccomp allow-list (D45): name a refused syscall, then end by SIGSYS.
    lsys::sandbox::report_violations();
    let mut root = "/".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => root = args.next().unwrap_or(root),
            _ => return eprintln!("usage: hwsm [--root DIR]"),
        }
    }
    let t = std::time::Instant::now();
    let manifest = vintf::Manifest::load(std::path::Path::new(&root));
    log(&format!("{} manifest files, {} HAL instances declared", manifest.files.len(), manifest.entries.len()));
    let binder = match Binder::open(hidl::HWBINDER) {
        Ok(b) => b,
        Err(e) => return log(&format!("{}: {e}", hidl::HWBINDER)),
    };
    let init = lsys::initlink::InitLink::start();
    let m =
        Arc::new(Manager { binder: binder.clone(), manifest, book: Mutex::default(), watched: Mutex::default(), init });
    // Before becoming the manager: it may wait for the previous one's death notice, which a looper receives. It
    // also stays a second looper, so a service's registration (which calls back into it) never waits on a busy one.
    binder.spawn_looper();
    if let Err(e) = binder.become_manager(Arc::new(Served(m))) {
        log(&format!("becoming the context manager: {e}"));
        std::process::exit(1);
    }
    log(&format!("serving ({:.1} ms)", t.elapsed().as_secs_f64() * 1e3));
    lsys::initlink::say("ready");
    binder.run_looper();
}

/// Whether interface `top` (`pkg@M.m::IName`) is `base` or a newer minor version of it: same package, major
/// version and name, minor version at least `base`'s (HIDL: a minor version extends the one before it).
fn extends(top: &str, base: &str) -> bool {
    fn parts(fq: &str) -> Option<(&str, u32, u32, &str)> {
        let (pkg, rest) = fq.split_once('@')?;
        let (ver, name) = rest.split_once("::")?;
        let (major, minor) = ver.split_once('.')?;
        Some((pkg, major.parse().ok()?, minor.parse().ok()?, name))
    }
    match (parts(top), parts(base)) {
        (Some((p, ma, mi, n)), Some((bp, bma, bmi, bn))) => p == bp && ma == bma && n == bn && mi >= bmi,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::extends;

    #[test]
    fn newer_minor_extends_declared() {
        let w = "android.hardware.wifi@1.0::IWifi";
        assert!(extends("android.hardware.wifi@1.3::IWifi", w));
        assert!(extends(w, w));
        assert!(!extends("android.hardware.wifi@1.0::IWifi", "android.hardware.wifi@1.3::IWifi"), "older");
        assert!(!extends("android.hardware.wifi@2.0::IWifi", w), "other major");
        assert!(!extends("android.hardware.wifi@1.3::IWifiChip", w), "other interface");
        assert!(!extends("android.hardware.light@1.3::IWifi", w), "other package");
        assert!(!extends("android.hidl.base@1.0::IBase", w));
        for broken in ["", "@", "a@1::I", "a@x.y::I", "a@1.0", "a@1.99999999999::I"] {
            assert!(!extends(broken, w), "{broken}");
        }
    }
}
