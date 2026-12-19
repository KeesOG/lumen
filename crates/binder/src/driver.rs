//! One binder device opened by this process: calls out ([`Binder::call`]), objects served ([`Binder::add`] and a
//! looper thread), references to remote objects ([`Remote`]) and their death notices ([`Binder::on_death`]).
//!
//! Threads: a thread that calls waits in the driver for its reply only; a call made back to it while it waits
//! (a nested call) is served on it. Calls to our objects otherwise go to looper threads ([`Binder::spawn_looper`]),
//! the only ones the kernel hands process work to.
use crate::parcel::{BadParcel, Parcel, Reader};
use crate::sys::{self, Txn, TxnSg, WriteRead};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// What went wrong with a call.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The target's process is gone.
    Dead,
    /// The kernel could not deliver the call (bad handle, the target out of buffer space, fds not accepted…).
    Failed,
    /// The target is frozen.
    Frozen,
    /// The target answered with a bare status code (no reply parcel), e.g. unknown method.
    Status(i32),
    /// The driver returned BR_ERROR.
    Driver(i32),
    /// An exception in the reply's protocol status (HIDL or AIDL), with its message where it had one.
    Exception(i32, String),
    Parcel(BadParcel),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "binder: {e}"),
            Error::Dead => write!(f, "binder: target died"),
            Error::Failed => write!(f, "binder: call failed in the kernel"),
            Error::Frozen => write!(f, "binder: target frozen"),
            Error::Status(s) => write!(f, "binder: status {s}"),
            Error::Driver(e) => write!(f, "binder: driver error {e}"),
            Error::Exception(c, m) if m.is_empty() => write!(f, "binder: exception {c}"),
            Error::Exception(c, m) => write!(f, "binder: exception {c}: {m}"),
            Error::Parcel(e) => write!(f, "binder: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<BadParcel> for Error {
    fn from(e: BadParcel) -> Error {
        Error::Parcel(e)
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

/// Who made an incoming call.
#[derive(Debug, Clone, Copy)]
pub struct Caller {
    pub pid: i32,
    pub euid: u32,
}

/// An object this process serves. `reply` is None for one-way calls. An `Err` answers with that bare status
/// (libbinder's UNKNOWN_TRANSACTION is -74) instead of a reply parcel.
pub trait Object: Send + Sync {
    fn call(&self, code: u32, data: &mut Reader, reply: Option<&mut Parcel>, from: Caller) -> Result<(), i32>;
}

/// libbinder's `UNKNOWN_TRANSACTION` (-EBADMSG).
pub const UNKNOWN_TRANSACTION: i32 = -74;

/// A reply in the driver's buffer, given back to the driver when dropped. File descriptors read out of it are the
/// reader's to close.
pub struct Reply<'b> {
    binder: &'b Binder,
    txn: Txn,
}

impl Reply<'_> {
    pub fn reader(&self) -> Reader<'_> {
        // SAFETY: the driver put data_size bytes and offsets_size/8 offsets at these addresses in our mapping;
        // they stay until BC_FREE_BUFFER (in drop).
        unsafe { reader_of(&self.txn, self.binder.map.range()) }
    }
}

impl Drop for Reply<'_> {
    fn drop(&mut self) {
        self.binder.free(self.txn.data);
    }
}

unsafe fn reader_of<'a>(t: &Txn, within: (usize, usize)) -> Reader<'a> {
    let (d, o) = if t.data_size == 0 {
        (&[][..], &[][..])
    } else {
        // SAFETY: as the caller says.
        unsafe {
            (
                std::slice::from_raw_parts(t.data as *const u8, t.data_size as usize),
                std::slice::from_raw_parts(t.offsets as *const u64, t.offsets_size as usize / 8),
            )
        }
    };
    Reader::new(d, o, within)
}

type DeathFn = Box<dyn Fn() + Send + Sync>;

/// An open binder device.
pub struct Binder {
    fd: OwnedFd,
    map: lsys::Mapping,
    pub dev: String,
    /// Local objects: pointer (index + 1) → object. Never removed: objects live as long as the process.
    objects: RwLock<Vec<Arc<dyn Object>>>,
    /// The context manager's object, when this process is one (calls to it arrive with pointer 0).
    manager: RwLock<Option<Arc<dyn Object>>>,
    deaths: Mutex<HashMap<u64, (u32, DeathFn)>>,
    next_cookie: AtomicU64,
}

/// Mapped for incoming transactions: libbinder's size (1 MiB less two pages).
const MAP_SIZE: usize = 1024 * 1024 - 2 * 4096;

impl Binder {
    pub fn open(dev: &str) -> io::Result<Arc<Binder>> {
        use std::os::unix::fs::OpenOptionsExt;
        const O_CLOEXEC: i32 = 0o2_000_000;
        let f = std::fs::OpenOptions::new().read(true).write(true).custom_flags(O_CLOEXEC).open(dev)?;
        let fd: OwnedFd = f.into();
        let mut version: i32 = 0;
        // SAFETY: valid fd and out pointer of the ioctl's size.
        if unsafe { lsys::ioctl(fd.as_raw_fd(), sys::VERSION as u64, &mut version) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if version != sys::PROTOCOL {
            return Err(io::Error::other(format!("{dev}: binder protocol {version}, Lumen speaks {}", sys::PROTOCOL)));
        }
        // No threads asked for by the driver: this process starts its own loopers.
        let zero: u32 = 0;
        // SAFETY: as above.
        unsafe { lsys::ioctl(fd.as_raw_fd(), sys::SET_MAX_THREADS as u64, &zero) };
        let map = lsys::Mapping::read_only(fd.as_raw_fd(), MAP_SIZE)?;
        Ok(Arc::new(Binder {
            fd,
            map,
            dev: dev.into(),
            objects: RwLock::new(vec![]),
            manager: RwLock::new(None),
            deaths: Mutex::new(HashMap::new()),
            next_cookie: AtomicU64::new(1),
        }))
    }

    /// One BINDER_WRITE_READ: send `out`, then (if `inp` is not empty) read returns into it. Bytes read.
    fn talk(&self, out: &[u8], inp: &mut [u8]) -> io::Result<usize> {
        let mut wr = WriteRead {
            write_size: out.len() as u64,
            write_buffer: out.as_ptr() as u64,
            read_size: inp.len() as u64,
            read_buffer: inp.as_mut_ptr() as u64,
            ..WriteRead::default()
        };
        loop {
            // SAFETY: the buffers are valid for their sizes during the call.
            if unsafe { lsys::ioctl(self.fd.as_raw_fd(), sys::WRITE_READ as u64, &mut wr) } >= 0 {
                break;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
            // Interrupted: send what was not consumed yet, keep reading.
            wr.write_buffer = wr.write_buffer.saturating_add(wr.write_consumed);
            wr.write_size = wr.write_size.saturating_sub(wr.write_consumed);
            wr.write_consumed = 0;
        }
        Ok(wr.read_consumed as usize)
    }

    fn send(&self, out: &[u8]) {
        if let Err(e) = self.talk(out, &mut []) {
            eprintln!("binder: {}: write: {e}", self.dev);
        }
    }

    fn free(&self, data: u64) {
        if data != 0 {
            self.send(&cmd(sys::BC_FREE_BUFFER, &data.to_le_bytes()));
        }
    }

    /// Call `code` on the remote `handle`. One-way calls (`oneway`) return None once the kernel took them.
    pub fn call(&self, handle: u32, code: u32, data: &Parcel, oneway: bool) -> Result<Option<Reply<'_>>, Error> {
        let flags = sys::TF_ACCEPT_FDS | if oneway { sys::TF_ONE_WAY } else { 0 };
        let out = txn_cmd(false, handle as u64, code, flags, data);
        let mut first = Some(out);
        let mut buf = [0u8; 256];
        loop {
            let n = self.talk(first.as_deref().unwrap_or(&[]), &mut buf)?;
            first = None;
            let mut at = 0;
            while let Some((code, body)) = next_command(&buf, n, &mut at) {
                match code {
                    sys::BR_TRANSACTION_COMPLETE if oneway => return Ok(None),
                    sys::BR_REPLY => {
                        let t: Txn = read_struct(body);
                        if t.flags & sys::TF_STATUS_CODE != 0 {
                            // SAFETY: the reply's data is in our mapping until freed.
                            let st = unsafe { reader_of(&t, self.map.range()) }.i32().unwrap_or(-1);
                            self.free(t.data);
                            return Err(Error::Status(st));
                        }
                        return Ok(Some(Reply { binder: self, txn: t }));
                    }
                    sys::BR_DEAD_REPLY => return Err(Error::Dead),
                    sys::BR_FAILED_REPLY => return Err(Error::Failed),
                    sys::BR_FROZEN_REPLY => return Err(Error::Frozen),
                    sys::BR_ERROR => return Err(Error::Driver(i32::from_le_bytes(body.try_into().unwrap_or([0; 4])))),
                    sys::BR_TRANSACTION | sys::BR_TRANSACTION_SEC_CTX => self.serve_one(read_struct(body)),
                    other => self.housekeeping(other, body),
                }
            }
        }
    }

    /// Returns that need an answer whatever the thread was doing: references to our objects, death notices.
    fn housekeeping(&self, code: u32, body: &[u8]) {
        match code {
            sys::BR_INCREFS | sys::BR_ACQUIRE => {
                // Our objects live for the whole process: every reference is granted, none tracked.
                let done = if code == sys::BR_INCREFS { sys::BC_INCREFS_DONE } else { sys::BC_ACQUIRE_DONE };
                self.send(&cmd(done, body.get(..16).unwrap_or(body)));
            }
            sys::BR_DEAD_BINDER => {
                let cookie = u64::from_le_bytes(body.try_into().unwrap_or([0; 8]));
                let f = self.deaths.lock().unwrap_or_else(|p| p.into_inner()).remove(&cookie);
                if let Some((handle, f)) = f {
                    f();
                    let mut c = cmd(sys::BC_CLEAR_DEATH_NOTIFICATION, &handle.to_le_bytes());
                    c.extend_from_slice(&cookie.to_le_bytes());
                    c.extend(cmd(sys::BC_DEAD_BINDER_DONE, &cookie.to_le_bytes()));
                    self.send(&c);
                } else {
                    self.send(&cmd(sys::BC_DEAD_BINDER_DONE, &cookie.to_le_bytes()));
                }
            }
            // Nothing to do: no-ops, references dropped (objects stay), looper requests (we start our own).
            _ => {}
        }
    }

    /// Serve one incoming call and answer it.
    fn serve_one(&self, t: Txn) {
        let obj = if t.target == 0 {
            self.manager.read().unwrap_or_else(|p| p.into_inner()).clone()
        } else {
            self.objects.read().unwrap_or_else(|p| p.into_inner()).get((t.target as usize).wrapping_sub(1)).cloned()
        };
        let oneway = t.flags & sys::TF_ONE_WAY != 0;
        let from = Caller { pid: t.sender_pid, euid: t.sender_euid };
        // SAFETY: the call's data is in our mapping until freed below.
        let mut r = unsafe { reader_of(&t, self.map.range()) };
        let mut reply = Parcel::new();
        let res = match obj {
            Some(o) => o.call(t.code, &mut r, (!oneway).then_some(&mut reply), from),
            None => Err(UNKNOWN_TRANSACTION),
        };
        r.close_unread_fds();
        let mut out = cmd(sys::BC_FREE_BUFFER, &t.data.to_le_bytes());
        if !oneway {
            match res {
                Ok(()) => out.extend(txn_cmd(true, 0, 0, 0, &reply)),
                Err(st) => {
                    let mut p = Parcel::new();
                    p.i32(st);
                    out.extend(txn_cmd(true, 0, 0, sys::TF_STATUS_CODE, &p));
                }
            }
        }
        // The reply's completion comes back as BR_TRANSACTION_COMPLETE on a later read.
        self.send(&out);
    }

    /// Serve `obj` to others: its pointer, to write into parcels ([`Parcel::local`]).
    pub fn add(&self, obj: Arc<dyn Object>) -> u64 {
        let mut v = self.objects.write().unwrap_or_else(|p| p.into_inner());
        v.push(obj);
        v.len() as u64
    }

    /// Become this device's context manager (handle 0 for everyone else), served by `obj`. Start a looper first
    /// ([`Binder::spawn_looper`]): a manager started right after the previous one ended may find it still
    /// registered, because the driver releases a dead process on a work queue (`binder_deferred_release`); this
    /// then waits for the old manager's death notice, which the driver sends once that release has cleared the
    /// context manager. An event, not a delay or a retry loop (D18).
    pub fn become_manager(&self, obj: Arc<dyn Object>) -> io::Result<()> {
        let ptr = self.add(obj.clone());
        *self.manager.write().unwrap_or_else(|p| p.into_inner()) = Some(obj);
        let flat = sys::Flat { kind: sys::TYPE_BINDER, flags: sys::FLAT_ACCEPTS_FDS, value: ptr, cookie: ptr };
        let set = || -> io::Result<()> {
            // SAFETY: valid fd and argument of the ioctl's size.
            if unsafe { lsys::ioctl(self.fd.as_raw_fd(), sys::SET_CONTEXT_MGR_EXT as u64, &flat) } < 0 {
                // Kernels before 4.14 have only the plain form; calls then arrive with pointer 0 (also served).
                let zero: i32 = 0;
                // SAFETY: as above.
                if unsafe { lsys::ioctl(self.fd.as_raw_fd(), sys::SET_CONTEXT_MGR as u64, &zero) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        };
        const EBUSY: i32 = 16;
        match set() {
            Err(e) if e.raw_os_error() == Some(EBUSY) => {}
            r => return r,
        }
        // Another manager is registered. A reference to handle 0 binds to it while it is (BC_ACQUIRE of handle 0
        // is the one way to reach the context manager's node); its death notice comes once the driver released it,
        // at once if that already happened. If it was cleared before the reference was taken there is no
        // reference and no notice, but then the second attempt succeeds.
        let (tx, rx) = std::sync::mpsc::channel();
        self.send(&cmd(sys::BC_ACQUIRE, &0u32.to_le_bytes()));
        let cookie = self.on_death(0, move || {
            let _ = tx.send(());
        });
        let r = set().or_else(|e| {
            if e.raw_os_error() != Some(EBUSY) {
                return Err(e);
            }
            eprintln!("binder: {}: the previous context manager is still being released; waiting for it", self.dev);
            rx.recv().map_err(|_| io::Error::other("no death notice for the previous context manager"))?;
            set()
        });
        self.forget_death(cookie);
        self.send(&cmd(sys::BC_RELEASE, &0u32.to_le_bytes()));
        r
    }

    /// A thread serving calls to our objects (and death notices) for as long as the process lives.
    pub fn spawn_looper(self: &Arc<Self>) {
        let b = self.clone();
        std::thread::spawn(move || b.looper());
    }

    /// Serve on this thread, forever.
    pub fn run_looper(&self) {
        self.looper()
    }

    fn looper(&self) {
        let mut buf = [0u8; 256];
        let mut out = cmd(sys::BC_ENTER_LOOPER, &[]);
        loop {
            let n = match self.talk(&out, &mut buf) {
                Ok(n) => n,
                Err(e) => return eprintln!("binder: {}: looper: {e}", self.dev),
            };
            out.clear();
            let mut at = 0;
            while let Some((code, body)) = next_command(&buf, n, &mut at) {
                match code {
                    sys::BR_TRANSACTION | sys::BR_TRANSACTION_SEC_CTX => self.serve_one(read_struct(body)),
                    other => self.housekeeping(other, body),
                }
            }
        }
    }

    /// Keep a reference to the remote object `handle` (one received in a parcel, or 0).
    pub fn remote(self: &Arc<Self>, handle: u32) -> Remote {
        if handle != 0 {
            self.send(&cmd(sys::BC_ACQUIRE, &handle.to_le_bytes()));
        }
        Remote { binder: self.clone(), handle }
    }

    /// Run `f` once when the remote object `handle` dies (needs a looper thread). The returned cookie cancels it.
    pub fn on_death(&self, handle: u32, f: impl Fn() + Send + Sync + 'static) -> u64 {
        let cookie = self.next_cookie.fetch_add(1, Ordering::Relaxed);
        self.deaths.lock().unwrap_or_else(|p| p.into_inner()).insert(cookie, (handle, Box::new(f)));
        let mut c = cmd(sys::BC_REQUEST_DEATH_NOTIFICATION, &handle.to_le_bytes());
        c.extend_from_slice(&cookie.to_le_bytes());
        self.send(&c);
        cookie
    }

    /// Cancel an [`Binder::on_death`].
    pub fn forget_death(&self, cookie: u64) {
        if let Some((handle, _)) = self.deaths.lock().unwrap_or_else(|p| p.into_inner()).remove(&cookie) {
            let mut c = cmd(sys::BC_CLEAR_DEATH_NOTIFICATION, &handle.to_le_bytes());
            c.extend_from_slice(&cookie.to_le_bytes());
            self.send(&c);
        }
    }

    /// The mapping's size (for tests and logs).
    pub fn mapped(&self) -> usize {
        self.map.len()
    }
}

/// A strong reference to a remote object, released when dropped.
pub struct Remote {
    pub binder: Arc<Binder>,
    pub handle: u32,
}

impl Remote {
    pub fn call(&self, code: u32, data: &Parcel, oneway: bool) -> Result<Option<Reply<'_>>, Error> {
        self.binder.call(self.handle, code, data, oneway)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        if self.handle != 0 {
            self.binder.send(&cmd(sys::BC_RELEASE, &self.handle.to_le_bytes()));
        }
    }
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Remote({} on {})", self.handle, self.binder.dev)
    }
}

fn cmd(code: u32, body: &[u8]) -> Vec<u8> {
    let mut v = code.to_le_bytes().to_vec();
    v.extend_from_slice(body);
    v
}

fn as_bytes<T>(v: &T) -> &[u8] {
    // SAFETY: plain repr(C) kernel structs.
    unsafe { std::slice::from_raw_parts((v as *const T).cast::<u8>(), size_of::<T>()) }
}

/// The next command in what the kernel wrote (`buf[..n]`), from `*at` on: its code and its body (cut short only if
/// the kernel's count is). None at the end.
fn next_command<'b>(buf: &'b [u8], n: usize, at: &mut usize) -> Option<(u32, &'b [u8])> {
    let rest = buf.get(..n)?.get(*at..)?;
    let (code, body) = rest.split_first_chunk::<4>()?;
    let code = u32::from_le_bytes(*code);
    let len = sys::payload(code);
    *at = at.saturating_add(4).saturating_add(len);
    Some((code, body.get(..len).unwrap_or(body)))
}

fn read_struct<T: Copy + Default>(b: &[u8]) -> T {
    let mut v = T::default();
    let n = b.len().min(size_of::<T>());
    // SAFETY: at most size_of::<T>() bytes into a plain struct.
    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), (&raw mut v).cast::<u8>(), n) };
    v
}

/// BC_TRANSACTION / BC_REPLY (the _SG forms when the parcel carries scatter-gather buffers). The parcel must
/// outlive the write that sends this.
fn txn_cmd(reply: bool, target: u64, code: u32, flags: u32, p: &Parcel) -> Vec<u8> {
    let t = Txn {
        target,
        code,
        flags,
        data_size: p.data.len() as u64,
        offsets_size: (p.objects.len() as u64).saturating_mul(8),
        data: p.data.as_ptr() as u64,
        offsets: p.objects.as_ptr() as u64,
        ..Txn::default()
    };
    if p.buffers.is_empty() {
        cmd(if reply { sys::BC_REPLY } else { sys::BC_TRANSACTION }, as_bytes(&t))
    } else {
        let sg = TxnSg { txn: t, buffers_size: p.buffers_size() };
        cmd(if reply { sys::BC_REPLY_SG } else { sys::BC_TRANSACTION_SG }, as_bytes(&sg))
    }
}
