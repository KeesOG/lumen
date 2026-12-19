//! AIDL over binder: libbinder's encoding and the service managers of `/dev/binder` and `/dev/vndbinder`.
//!
//! Values are 4-byte aligned in the data; there are no scatter-gather buffers. Strings are String16 on the wire
//! (`@utf8InCpp` changes only the C++ type). What differs between peers is the peer libbinder's release
//! ([`Wire`]): the interface token heading a call, and the stability word following a binder. On `/dev/binder` the
//! peer libbinder is the system partition's (stable AIDL HALs link the LL-NDK `libbinder_ndk` from there); on
//! `/dev/vndbinder` it is the vendor's VNDK copy. Both are read from what the phone ships, never from its name.
use crate::driver::{Binder, Error, Remote};
use crate::hidl::{Handle, Native};
use crate::parcel::{BadParcel, Object as Obj, Parcel, Reader};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

/// libbinder's `B_PACK_CHARS`.
const fn chars(s: &[u8; 4]) -> u32 {
    (s[0] as u32) << 24 | (s[1] as u32) << 16 | (s[2] as u32) << 8 | s[3] as u32
}

/// Calls every binder object answers.
pub const PING: u32 = chars(b"_PNG");
pub const INTERFACE: u32 = chars(b"_NTF");
/// Stable AIDL's meta calls: the frozen version a service implements, and its frozen hash.
pub const GET_INTERFACE_VERSION: u32 = 0x00ff_ffff;
pub const GET_INTERFACE_HASH: u32 = 0x00ff_fffe;

/// `binder::Status` exception codes.
pub const EX_NONE: i32 = 0;
pub const EX_SECURITY: i32 = -1;
pub const EX_ILLEGAL_ARGUMENT: i32 = -3;
pub const EX_NULL_POINTER: i32 = -4;
pub const EX_ILLEGAL_STATE: i32 = -5;
pub const EX_UNSUPPORTED_OPERATION: i32 = -7;
pub const EX_SERVICE_SPECIFIC: i32 = -8;
/// A reply header precedes the real status (`EX_HAS_REPLY_HEADER`).
const EX_HAS_REPLY_HEADER: i32 = -128;

/// `IPCThreadState::kUnsetWorkSource`.
const UNSET_WORK_SOURCE: i32 = -1;

/// `Stability::Level`: what a binder object promises about its interface. A process may call a binder only if
/// the binder's level contains the caller's own (`provided & required == required`): a vendor process can call
/// VENDOR and VINTF binders, so a callback handed to a vendor HAL must be VINTF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Undeclared = 0,
    Vendor = 0b000011,
    System = 0b001100,
    Vintf = 0b111111,
}

/// A peer libbinder's encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wire {
    /// The peer's Android SDK level (29 = Android 10).
    pub sdk: u32,
    /// The peer is the vendor's libbinder (its token header is `VNDR`, not `SYST`).
    pub vendor: bool,
}

impl Wire {
    /// Android 10 added the work source to the token.
    fn work_source(self) -> bool {
        self.sdk >= 29
    }

    /// Android 11 added a header naming the libbinder copy.
    fn header(self) -> Option<u32> {
        (self.sdk >= 30).then_some(if self.vendor { chars(b"VNDR") } else { chars(b"SYST") })
    }

    /// The word after a binder object (Android 11 on): the level; in Android 12 `Stability::Category` (wire version
    /// 1 in the low byte, the level in the high byte); from Android 13 the level again.
    fn stability(self, level: Level) -> Option<u32> {
        match self.sdk {
            0..=29 => None,
            31 | 32 => Some(1 | (level as u32) << 24),
            _ => Some(level as u32),
        }
    }

    /// The level a stability word names.
    pub fn level_of(self, word: u32) -> u32 {
        if matches!(self.sdk, 31 | 32) { word >> 24 } else { word }
    }

    /// What `dev` speaks: `/dev/vndbinder` the vendor's VNDK release, the others the system's. `prop` reads the
    /// partitions' build properties.
    pub fn for_device(dev: &str, prop: &dyn Fn(&str) -> Option<String>) -> Wire {
        let num = |k: &str| prop(k).and_then(|v| v.trim().parse::<u32>().ok());
        if dev.ends_with("vndbinder") {
            // `ro.vndk.version` is a number from Android 9 (27 and 28 too); without it, the vendor's SDK.
            let sdk = num("ro.vndk.version").or_else(|| num("ro.vendor.build.version.sdk")).unwrap_or(26);
            Wire { sdk, vendor: true }
        } else {
            // The system partition's libbinder; with no system build properties, the vendor's own release.
            let sdk = num("ro.build.version.sdk").or_else(|| num("ro.vendor.build.version.sdk")).unwrap_or(26);
            Wire { sdk, vendor: false }
        }
    }
}

/// Writing AIDL values.
impl Parcel {
    /// `writeInterfaceToken`: strict-mode policy, the work source (Android 10+), the header (11+), the descriptor.
    pub fn aidl(wire: Wire, descriptor: &str) -> Parcel {
        let mut p = Parcel::new();
        p.i32(0);
        if wire.work_source() {
            p.i32(UNSET_WORK_SOURCE);
        }
        if let Some(h) = wire.header() {
            p.u32(h);
        }
        p.string16(Some(descriptor));
        p
    }

    /// A successful reply's status.
    pub fn aidl_ok() -> Parcel {
        let mut p = Parcel::new();
        p.i32(EX_NONE);
        p
    }

    /// A failed reply: `Status::writeToParcel` (exception, message, an empty remote stack trace header).
    pub fn aidl_exception(code: i32, message: &str) -> Parcel {
        Parcel::aidl_error(code, message, 0)
    }

    /// A failed reply with a service-specific error code (used with [`EX_SERVICE_SPECIFIC`]).
    pub fn aidl_error(code: i32, message: &str, service_error: i32) -> Parcel {
        let mut p = Parcel::new();
        p.i32(code);
        p.string16(Some(message));
        p.i32(0);
        if code == EX_SERVICE_SPECIFIC {
            p.i32(service_error);
        }
        p
    }

    /// A `String[]` (`None`: null).
    pub fn aidl_strings(&mut self, v: Option<&[&str]>) {
        let Some(v) = v else { return self.i32(-1) };
        self.i32(v.len() as i32);
        v.iter().for_each(|s| self.string16(Some(s)));
    }

    /// A parcelable (`writeToParcel` of generated code): its size in bytes, itself included, then its fields.
    /// In an array or as a nullable value it follows a 1 (present) or stands as a 0 (null).
    pub fn aidl_parcelable(&mut self, fields: impl FnOnce(&mut Parcel)) {
        let start = self.data.len();
        self.i32(0);
        fields(self);
        let size = self.data.len().saturating_sub(start) as i32;
        if let Some(slot) = self.data.get_mut(start..).and_then(|d| d.first_chunk_mut::<4>()) {
            *slot = size.to_le_bytes();
        }
    }

    /// A `ParcelFileDescriptor` as libbinder_ndk writes one: 1 (present), 0 (no comm channel), the fd object. The
    /// receiver gets its own copy; `fd` stays ours.
    pub fn aidl_fd(&mut self, fd: i32) {
        self.i32(1);
        self.i32(0);
        self.fd(fd);
    }

    /// `android.hardware.common.NativeHandle { ParcelFileDescriptor[] fds; int[] ints; }`, the parcelable itself.
    pub fn aidl_native_handle(&mut self, h: &Native) {
        self.aidl_parcelable(|p| {
            p.i32(h.fds.len() as i32);
            h.fds.iter().for_each(|&fd| p.aidl_fd(fd));
            p.i32(h.ints.len() as i32);
            h.ints.iter().for_each(|&v| p.i32(v));
        });
    }

    /// A `NativeHandle[]`: the count, then each element after its present marker.
    pub fn aidl_native_handles(&mut self, v: &[Native]) {
        self.i32(v.len() as i32);
        for h in v {
            self.i32(1);
            self.aidl_native_handle(h);
        }
    }

    /// One of this process's objects ([`Binder::add`]) as a strong binder of `level`.
    pub fn aidl_local(&mut self, wire: Wire, ptr: u64, level: Level) {
        self.local(ptr);
        if let Some(w) = wire.stability(level) {
            self.u32(w);
        }
    }

    /// A binder this process holds as `handle`, passed on with the stability word it came with (a service
    /// manager hands a HAL out as the HAL marked itself). `None`: null.
    pub fn aidl_remote(&mut self, wire: Wire, held: Option<(u32, u32)>) {
        match held {
            Some((handle, word)) => {
                self.handle(handle);
                if wire.stability(Level::Undeclared).is_some() {
                    self.u32(word);
                }
            }
            None => {
                self.null_binder();
                if let Some(w) = wire.stability(Level::Undeclared) {
                    self.u32(w);
                }
            }
        }
    }
}

/// Reading AIDL values.
impl<'a> Reader<'a> {
    /// `enforceInterface`: the descriptor heading an incoming call. A header from another libbinder copy is
    /// refused, as libbinder refuses it.
    pub fn aidl_token(&mut self, wire: Wire) -> Result<String, BadParcel> {
        self.i32()?;
        if wire.work_source() {
            self.i32()?;
        }
        if let Some(h) = wire.header() {
            let got = self.u32()?;
            if got != h {
                return Err(BadParcel(format!("token header {got:#x}, not {h:#x}")));
            }
        }
        Ok(self.string16()?.unwrap_or_default())
    }

    /// A reply's `binder::Status`.
    pub fn aidl_status(&mut self) -> Result<(), Error> {
        let mut code = self.i32()?;
        if code == EX_HAS_REPLY_HEADER {
            let size = self.i32()?.max(4) as usize;
            for _ in 0..size.saturating_sub(4).div_ceil(4) {
                self.u32()?;
            }
            code = self.i32()?;
        }
        if code == EX_NONE {
            return Ok(());
        }
        let mut message = self.string16().ok().flatten().unwrap_or_default();
        // The remote stack trace header (its size counts itself), then a service-specific error's own code.
        if let Ok(h) = self.i32()
            && h > 4
        {
            let _ = self.bytes((h as usize).saturating_sub(4));
        }
        if code == EX_SERVICE_SPECIFIC
            && let Ok(e) = self.i32()
        {
            message = format!("service error {e}{}{message}", if message.is_empty() { "" } else { ": " });
        }
        Err(Error::Exception(code, message))
    }

    /// A parcelable's fields (`read` them), skipping fields a newer peer added.
    pub fn aidl_parcelable<T>(
        &mut self,
        read: impl FnOnce(&mut Reader<'a>) -> Result<T, BadParcel>,
    ) -> Result<T, BadParcel> {
        let before = self.remaining();
        let size = self.i32()?;
        if size < 4 || size as usize > before {
            return Err(BadParcel(format!("parcelable of {size} bytes in {before}")));
        }
        let v = read(self)?;
        let used = before.saturating_sub(self.remaining());
        if used > size as usize {
            return Err(BadParcel(format!("parcelable of {size} bytes read {used}")));
        }
        self.bytes((size as usize).saturating_sub(used))?;
        Ok(v)
    }

    pub fn aidl_strings(&mut self) -> Result<Option<Vec<String>>, BadParcel> {
        let n = self.i32()?;
        if n < 0 {
            return Ok(None);
        }
        if n as usize > self.remaining() / 4 {
            return Err(BadParcel(format!("{n} strings in {} bytes", self.remaining())));
        }
        (0..n).map(|_| Ok(self.string16()?.unwrap_or_default())).collect::<Result<_, _>>().map(Some)
    }

    /// A `ParcelFileDescriptor` (`None`: null). The kernel installed the fd for us: it is ours.
    pub fn aidl_fd(&mut self) -> Result<Option<OwnedFd>, BadParcel> {
        if self.i32()? == 0 {
            return Ok(None);
        }
        if self.i32()? != 0 {
            return Err(BadParcel("a file descriptor with a comm channel".into()));
        }
        match self.object()? {
            // SAFETY: the kernel installed this fd in our table for this transaction; nobody else owns it.
            Obj::Fd(fd) => Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) })),
            o => Err(BadParcel(format!("{o:?} where a file descriptor belongs"))),
        }
    }

    /// A `NativeHandle` parcelable.
    pub fn aidl_native_handle(&mut self) -> Result<Handle, BadParcel> {
        self.aidl_parcelable(|r| {
            let n = r.i32()?;
            if n < 0 || n as usize > r.remaining() / 8 {
                return Err(BadParcel(format!("{n} fds")));
            }
            let mut fds = Vec::with_capacity(n as usize);
            for _ in 0..n {
                fds.push(r.aidl_fd()?.ok_or_else(|| BadParcel("null fd in a native handle".into()))?);
            }
            let n = r.i32()?;
            if n < 0 || n as usize > r.remaining() / 4 {
                return Err(BadParcel(format!("{n} ints")));
            }
            let ints = (0..n).map(|_| r.i32()).collect::<Result<_, _>>()?;
            Ok(Handle { fds, ints })
        })
    }

    /// A `NativeHandle[]`.
    pub fn aidl_native_handles(&mut self) -> Result<Vec<Handle>, BadParcel> {
        let n = self.i32()?;
        if n < 0 || n as usize > self.remaining() / 4 {
            return Err(BadParcel(format!("{n} native handles")));
        }
        (0..n)
            .map(|_| {
                if self.i32()? == 0 {
                    return Err(BadParcel("null native handle".into()));
                }
                self.aidl_native_handle()
            })
            .collect()
    }

    /// A strong binder and its stability word (0 where the wire has none).
    pub fn aidl_binder(&mut self, wire: Wire) -> Result<(Obj<'a>, u32), BadParcel> {
        let b = self.binder()?;
        let word = if wire.stability(Level::Undeclared).is_some() { self.u32()? } else { 0 };
        Ok((b, word))
    }
}

/// Whether a binder that came with stability `word` may be called by code of `level`.
pub fn callable(wire: Wire, word: u32, level: Level) -> bool {
    wire.stability(level).is_none() || wire.level_of(word) & level as u32 == level as u32
}

/// `IServiceManager::DUMP_FLAG_PRIORITY_ALL`.
pub const PRIORITY_ALL: i32 = 15;
/// The service manager's descriptor, in both protocols.
pub const MANAGER: &str = "android.os.IServiceManager";
pub const SERVICE_CALLBACK: &str = "android.os.IServiceCallback";
pub const CLIENT_CALLBACK: &str = "android.os.IClientCallback";

/// The transaction codes of a release's service manager. Its interface is not frozen: codes follow the method
/// order of AOSP's `IServiceManager.aidl`, which changed in Android 12, 13 and 14. Android 10 and older run the C
/// `servicemanager` (`svcmgr`): the first four codes only, and replies without a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Codes {
    pub get: u32,
    pub check: u32,
    pub add: u32,
    pub list: u32,
    pub register_for_notifications: Option<u32>,
    pub unregister_for_notifications: Option<u32>,
    pub is_declared: Option<u32>,
    pub get_declared_instances: Option<u32>,
    pub updatable_via_apex: Option<u32>,
    pub get_updatable_names: Option<u32>,
    pub get_connection_info: Option<u32>,
    pub register_client_callback: Option<u32>,
    pub try_unregister_service: Option<u32>,
    pub get_service_debug_info: Option<u32>,
    /// Replies begin with a `binder::Status` (the AIDL service manager, Android 11+).
    pub status: bool,
}

/// A service manager method, by the name its code stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Check,
    Add,
    List,
    RegisterForNotifications,
    UnregisterForNotifications,
    IsDeclared,
    GetDeclaredInstances,
    UpdatableViaApex,
    GetUpdatableNames,
    GetConnectionInfo,
    RegisterClientCallback,
    TryUnregisterService,
    GetServiceDebugInfo,
}

impl Codes {
    /// The method `code` calls in this release.
    pub fn method(&self, code: u32) -> Option<Method> {
        use Method as M;
        let all = [
            (Some(self.get), M::Get),
            (Some(self.check), M::Check),
            (Some(self.add), M::Add),
            (Some(self.list), M::List),
            (self.register_for_notifications, M::RegisterForNotifications),
            (self.unregister_for_notifications, M::UnregisterForNotifications),
            (self.is_declared, M::IsDeclared),
            (self.get_declared_instances, M::GetDeclaredInstances),
            (self.updatable_via_apex, M::UpdatableViaApex),
            (self.get_updatable_names, M::GetUpdatableNames),
            (self.get_connection_info, M::GetConnectionInfo),
            (self.register_client_callback, M::RegisterClientCallback),
            (self.try_unregister_service, M::TryUnregisterService),
            (self.get_service_debug_info, M::GetServiceDebugInfo),
        ];
        all.into_iter().find(|(c, _)| *c == Some(code)).map(|(_, m)| m)
    }

    pub fn for_sdk(sdk: u32) -> Codes {
        let c = Codes {
            get: 1,
            check: 2,
            add: 3,
            list: 4,
            register_for_notifications: None,
            unregister_for_notifications: None,
            is_declared: None,
            get_declared_instances: None,
            updatable_via_apex: None,
            get_updatable_names: None,
            get_connection_info: None,
            register_client_callback: None,
            try_unregister_service: None,
            get_service_debug_info: None,
            status: false,
        };
        if sdk <= 29 {
            return c;
        }
        let c = Codes {
            register_for_notifications: Some(5),
            unregister_for_notifications: Some(6),
            is_declared: Some(7),
            status: true,
            ..c
        };
        match sdk {
            30 => Codes { register_client_callback: Some(8), try_unregister_service: Some(9), ..c },
            31 | 32 => Codes {
                get_declared_instances: Some(8),
                updatable_via_apex: Some(9),
                register_client_callback: Some(10),
                try_unregister_service: Some(11),
                get_service_debug_info: Some(12),
                ..c
            },
            33 => Codes {
                get_declared_instances: Some(8),
                updatable_via_apex: Some(9),
                get_connection_info: Some(10),
                register_client_callback: Some(11),
                try_unregister_service: Some(12),
                get_service_debug_info: Some(13),
                ..c
            },
            _ => Codes {
                get_declared_instances: Some(8),
                updatable_via_apex: Some(9),
                get_updatable_names: Some(10),
                get_connection_info: Some(11),
                register_client_callback: Some(12),
                try_unregister_service: Some(13),
                get_service_debug_info: Some(14),
                ..c
            },
        }
    }
}

/// A binder device's service manager (handle 0), as a client.
pub struct ServiceManager {
    pub binder: Arc<Binder>,
    pub wire: Wire,
    pub codes: Codes,
    looper: std::sync::Once,
}

impl ServiceManager {
    pub fn open(dev: &str, wire: Wire) -> std::io::Result<ServiceManager> {
        let binder = Binder::open(dev)?;
        Ok(ServiceManager { binder, wire, codes: Codes::for_sdk(wire.sdk), looper: std::sync::Once::new() })
    }

    /// `dev`'s manager in the encoding the phone's partitions say it speaks.
    pub fn for_device(dev: &str, prop: &dyn Fn(&str) -> Option<String>) -> std::io::Result<ServiceManager> {
        ServiceManager::open(dev, Wire::for_device(dev, prop))
    }

    /// Make sure a thread serves calls to this process's objects (callbacks).
    pub fn serve(&self) {
        self.looper.call_once(|| self.binder.spawn_looper());
    }

    /// `getService`: the service if registered; asking also has a lazy or declared HAL started.
    pub fn get(&self, name: &str) -> Result<Option<(Remote, u32)>, Error> {
        self.lookup(self.codes.get, name)
    }

    /// Whether the VINTF manifests declare `name` (`false` where the manager has no such call).
    pub fn is_declared(&self, name: &str) -> Result<bool, Error> {
        let Some(code) = self.codes.is_declared else { return Ok(false) };
        let mut p = Parcel::aidl(self.wire, MANAGER);
        p.string16(Some(name));
        let r = self.ask(code, &p)?;
        let mut d = r.reader();
        d.aidl_status()?;
        Ok(d.bool()?)
    }

    /// `name`, waiting up to `wait` for it to register: told by the manager the moment it does, no polling.
    pub fn wait_for(&self, name: &str, wait: std::time::Duration) -> Result<Option<(Remote, u32)>, Error> {
        if let Some(s) = self.get(name)? {
            return Ok(Some(s));
        }
        let Some(code) = self.codes.register_for_notifications else { return Ok(None) };
        self.serve();
        let (tx, rx) = std::sync::mpsc::channel();
        let ptr = self.binder.add(Arc::new(Notified(self.wire, Mutex::new(tx))));
        let mut p = Parcel::aidl(self.wire, MANAGER);
        p.string16(Some(name));
        p.aidl_local(self.wire, ptr, Level::System);
        self.ask(code, &p)?.reader().aidl_status()?;
        // A manager tells at once when the service is already there, so nothing registered in between is missed.
        let deadline = std::time::Instant::now().checked_add(wait);
        loop {
            let left = deadline.map_or(wait, |d| d.saturating_duration_since(std::time::Instant::now()));
            match rx.recv_timeout(left) {
                Ok(n) if n == name => return self.check(name),
                Ok(_) => {}
                Err(_) => return Ok(None),
            }
        }
    }

    fn ask(&self, code: u32, p: &Parcel) -> Result<crate::Reply<'_>, Error> {
        self.binder.call(0, code, p, false)?.ok_or(Error::Failed)
    }

    /// The service registered as `name`, without waiting or starting it (`checkService`).
    pub fn check(&self, name: &str) -> Result<Option<(Remote, u32)>, Error> {
        self.lookup(self.codes.check, name)
    }

    fn lookup(&self, code: u32, name: &str) -> Result<Option<(Remote, u32)>, Error> {
        let mut p = Parcel::aidl(self.wire, MANAGER);
        p.string16(Some(name));
        let r = self.ask(code, &p)?;
        let mut d = r.reader();
        if self.codes.status {
            d.aidl_status()?;
        }
        // The reference is taken while the reply, which holds one too, is alive.
        Ok(match d.aidl_binder(self.wire)? {
            (Obj::Handle(h), word) => Some((self.binder.remote(h), word)),
            _ => None,
        })
    }

    /// Register one of this process's objects ([`Binder::add`]) as `name`.
    pub fn add(&self, name: &str, ptr: u64, level: Level) -> Result<(), Error> {
        let mut p = Parcel::aidl(self.wire, MANAGER);
        p.string16(Some(name));
        p.aidl_local(self.wire, ptr, level);
        p.bool(false);
        p.i32(PRIORITY_ALL);
        let r = self.ask(self.codes.add, &p)?;
        let mut d = r.reader();
        if self.codes.status {
            d.aidl_status()
        } else {
            match d.i32()? {
                0 => Ok(()),
                e => Err(Error::Exception(EX_ILLEGAL_STATE, format!("addService: {e}"))),
            }
        }
    }

    /// Every registered name.
    pub fn list(&self) -> Result<Vec<String>, Error> {
        if self.codes.status {
            let mut p = Parcel::aidl(self.wire, MANAGER);
            p.i32(PRIORITY_ALL);
            let r = self.ask(self.codes.list, &p)?;
            let mut d = r.reader();
            d.aidl_status()?;
            return Ok(d.aidl_strings()?.unwrap_or_default());
        }
        // svcmgr: one name per call, by index, until a call fails.
        let mut out = vec![];
        loop {
            let mut p = Parcel::aidl(self.wire, MANAGER);
            p.i32(out.len() as i32);
            p.i32(PRIORITY_ALL);
            let Ok(r) = self.ask(self.codes.list, &p) else { return Ok(out) };
            match r.reader().string16() {
                Ok(Some(n)) => out.push(n),
                _ => return Ok(out),
            }
        }
    }
}

/// Our `IServiceCallback`: forwards the names registered.
struct Notified(Wire, Mutex<std::sync::mpsc::Sender<String>>);

impl crate::Object for Notified {
    fn call(&self, code: u32, d: &mut Reader, _: Option<&mut Parcel>, _: crate::Caller) -> Result<(), i32> {
        if code != 1 || d.aidl_token(self.0).is_err() {
            return Err(crate::UNKNOWN_TRANSACTION);
        }
        let name = d.string16().ok().flatten().unwrap_or_default();
        let _ = self.1.lock().unwrap_or_else(|p| p.into_inner()).send(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parcel::ANY;

    #[test]
    fn tokens_by_release() {
        let len = |sdk, vendor| Parcel::aidl(Wire { sdk, vendor }, MANAGER).len();
        let s16 = 4 + (MANAGER.len() + 1) * 2;
        assert_eq!(len(28, true), 4 + s16.next_multiple_of(4));
        assert_eq!(len(29, false), 8 + s16.next_multiple_of(4));
        assert_eq!(len(30, false), 12 + s16.next_multiple_of(4));
        let w = Wire { sdk: 34, vendor: true };
        let p = Parcel::aidl(w, "x.IFoo");
        assert_eq!(p.data[8..12], chars(b"VNDR").to_le_bytes());
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert_eq!(r.aidl_token(w).unwrap(), "x.IFoo");
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert!(r.aidl_token(Wire { vendor: false, ..w }).is_err(), "another libbinder copy");
    }

    #[test]
    fn stability_words() {
        let word = |sdk| Wire { sdk, vendor: false }.stability(Level::Vintf);
        assert_eq!(word(29), None);
        assert_eq!(word(30), Some(63));
        assert_eq!(word(31), Some(1 | 63 << 24));
        assert_eq!(word(33), Some(63));
        let w12 = Wire { sdk: 32, vendor: false };
        assert!(callable(w12, 1 | 63 << 24, Level::Vendor));
        assert!(!callable(w12, 1 | 12 << 24, Level::Vendor), "a system binder is not a vendor's to call");
        let mut p = Parcel::new();
        p.aidl_local(w12, 7, Level::Vintf);
        p.aidl_remote(w12, None);
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert_eq!(r.aidl_binder(w12).unwrap(), (Obj::Local(7), 1 | 63 << 24));
        assert_eq!(r.aidl_binder(w12).unwrap().0, Obj::Null);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn service_specific_errors() {
        let p = Parcel::aidl_error(EX_SERVICE_SPECIFIC, "", 2);
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert!(matches!(r.aidl_status(), Err(Error::Exception(EX_SERVICE_SPECIFIC, m)) if m == "service error 2"));
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn statuses() {
        let p = Parcel::aidl_exception(EX_ILLEGAL_ARGUMENT, "no");
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert!(matches!(r.aidl_status(), Err(Error::Exception(EX_ILLEGAL_ARGUMENT, m)) if m == "no"));
        let mut p = Parcel::new();
        p.i32(EX_HAS_REPLY_HEADER);
        p.i32(12);
        p.u32(0);
        p.u32(0);
        p.i32(EX_NONE);
        p.aidl_strings(Some(&["a", "bc"]));
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        r.aidl_status().unwrap();
        assert_eq!(r.aidl_strings().unwrap().unwrap(), ["a", "bc"]);
    }

    #[test]
    fn parcelables_skip_newer_fields() {
        let mut p = Parcel::new();
        p.aidl_parcelable(|p| {
            p.string16(Some("name"));
            p.i32(42);
            p.i64(7); // a field this reader does not know
        });
        p.i32(-1);
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        let v = r.aidl_parcelable(|r| Ok((r.string16()?.unwrap(), r.i32()?))).unwrap();
        assert_eq!(v, ("name".into(), 42));
        assert_eq!(r.i32().unwrap(), -1);
    }

    #[test]
    fn native_handles() {
        use std::os::fd::{AsRawFd, IntoRawFd};
        let f = std::fs::File::open("/dev/null").unwrap();
        let fd = f.as_raw_fd();
        let h = Native { fds: vec![fd], ints: vec![7, -1] };
        let mut p = Parcel::new();
        p.aidl_native_handles(&[h.clone(), Native::default()]);
        // count, present, size, 1 fd: present, no comm, 24-byte object; 2 ints; then the empty one.
        assert_eq!(p.len(), 4 + 4 + (4 + 4 + 8 + 24 + 4 + 8) + 4 + (4 + 4 + 4));
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        let got = r.aidl_native_handles().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].fds.len() + got[1].ints.len(), 0);
        assert_eq!(got[0].ints, [7, -1]);
        // On the host no kernel copies the fd: the number read is ours already.
        let mut got = got;
        assert_eq!(got[0].fds.pop().unwrap().into_raw_fd(), fd);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn manager_codes_follow_each_release() {
        let c = |sdk| Codes::for_sdk(sdk);
        assert_eq!((c(29).status, c(29).register_for_notifications), (false, None));
        assert_eq!(c(30).register_client_callback, Some(8));
        assert_eq!(c(31).register_client_callback, Some(10));
        assert_eq!(c(33).register_client_callback, Some(11));
        assert_eq!(c(34).register_client_callback, Some(12));
        assert_eq!(c(35).get_service_debug_info, Some(14));
        assert_eq!(c(33).get_connection_info, Some(10));
        assert_eq!(c(34).method(10), Some(Method::GetUpdatableNames));
        assert_eq!(c(33).method(10), Some(Method::GetConnectionInfo));
        assert_eq!(c(29).method(5), None);
    }
}
