//! HIDL's encoding on top of parcels (`/dev/hwbinder`): its strings, vectors and native handles as
//! scatter-gather buffers, its reply status, the codes every interface inherits from `IBase`, and a client for
//! the hwbinder service manager.
use crate::driver::{Binder, Caller, Error, Object, Remote};
use crate::parcel::{BadParcel, Object as Obj, Parcel, Reader};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const HWBINDER: &str = "/dev/hwbinder";
pub const BASE: &str = "android.hidl.base@1.0::IBase";
pub const MANAGER: &str = "android.hidl.manager@1.0::IServiceManager";
pub const NOTIFICATION: &str = "android.hidl.manager@1.0::IServiceNotification";

/// `IBase` methods: reserved codes `0x0f` followed by three letters.
const fn reserved(name: &[u8; 3]) -> u32 {
    0x0f << 24 | (name[0] as u32) << 16 | (name[1] as u32) << 8 | name[2] as u32
}
pub const INTERFACE_CHAIN: u32 = reserved(b"CHN");
pub const INTERFACE_DESCRIPTOR: u32 = reserved(b"DSC");
pub const PING: u32 = reserved(b"PNG");
pub const DEBUG: u32 = reserved(b"DBG");
pub const HASH_CHAIN: u32 = reserved(b"HSH");
pub const DEBUG_INFO: u32 = reserved(b"REF");
pub const HAL_INSTRUMENTATION: u32 = reserved(b"INT");
pub const SYSPROPS_CHANGED: u32 = reserved(b"SYS");

/// `IServiceManager` methods (1.0 in declaration order from 1, then 1.1 and 1.2).
pub mod manager {
    pub const GET: u32 = 1;
    pub const ADD: u32 = 2;
    pub const GET_TRANSPORT: u32 = 3;
    pub const LIST: u32 = 4;
    pub const LIST_BY_INTERFACE: u32 = 5;
    pub const REGISTER_FOR_NOTIFICATIONS: u32 = 6;
    pub const DEBUG_DUMP: u32 = 7;
    pub const REGISTER_PASSTHROUGH_CLIENT: u32 = 8;
    pub const UNREGISTER_FOR_NOTIFICATIONS: u32 = 9;
    pub const REGISTER_CLIENT_CALLBACK: u32 = 10;
    pub const UNREGISTER_CLIENT_CALLBACK: u32 = 11;
    pub const ADD_WITH_CHAIN: u32 = 12;
    pub const LIST_MANIFEST_BY_INTERFACE: u32 = 13;
    pub const TRY_UNREGISTER: u32 = 14;
}
/// `IServiceNotification::onRegistration`.
pub const ON_REGISTRATION: u32 = 1;

/// HIDL status codes (`android::hardware::Status`).
pub const EX_NONE: i32 = 0;
pub const EX_ILLEGAL_ARGUMENT: i32 = -3;
pub const EX_TRANSACTION_FAILED: i32 = -129;

/// `hidl_string`, `hidl_vec`: pointer, element count, owns-buffer flag; 16 bytes.
pub const HEADER: usize = 16;
/// `native_handle_t`: version (its header size), fd count, int count; then the fds and ints.
const NATIVE_HANDLE_HEADER: usize = 12;

fn header(child: &[u8], count: usize) -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    let ptr = if child.is_empty() { 0 } else { child.as_ptr() as u64 };
    h[..8].copy_from_slice(&ptr.to_le_bytes());
    h[8..12].copy_from_slice(&(count as u32).to_le_bytes());
    h
}

/// A `native_handle_t` received or to send: fds the handle owns and plain ints.
#[derive(Debug, Default)]
pub struct Handle {
    pub fds: Vec<OwnedFd>,
    pub ints: Vec<i32>,
}

/// A native handle to send whose fds stay their owner's (the kernel gives the receiver copies).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Native {
    pub fds: Vec<i32>,
    pub ints: Vec<i32>,
}

impl Native {
    pub(crate) fn bytes(&self) -> Box<[u8]> {
        let words = [NATIVE_HANDLE_HEADER as i32, self.fds.len() as i32, self.ints.len() as i32];
        words.iter().chain(&self.fds).chain(&self.ints).flat_map(|v| v.to_le_bytes()).collect()
    }
}

impl Handle {
    /// This handle, to send (it keeps its fds).
    pub fn native(&self) -> Native {
        Native { fds: self.fds.iter().map(AsRawFd::as_raw_fd).collect(), ints: self.ints.clone() }
    }

    /// The handle in `b`, a received buffer. The kernel closes the fds of a buffer's fd arrays when the buffer is
    /// freed, so the handle holds duplicates (as libhidl clones a received handle).
    /// `fds_installed`: the parcel carries this buffer's fd array for exactly its fds, so the numbers in it are
    /// fds the kernel put in our table. Without it they would be the sender's numbers, naming our own fds.
    fn parse(b: &[u8], fds_installed: bool) -> Result<Option<Handle>, BadParcel> {
        if b.is_empty() {
            return Ok(None);
        }
        let word = |i: usize| -> Result<i32, BadParcel> {
            b.as_chunks::<4>()
                .0
                .get(i)
                .map(|w| i32::from_le_bytes(*w))
                .ok_or_else(|| BadParcel(format!("native handle of {} bytes", b.len())))
        };
        // The sender wrote these counts: they must describe this buffer (a handle starts with its 12-byte header)
        // before anything is allocated or duplicated by them.
        let (nfds, nints, first) = (word(1)?, word(2)?, word(0)?);
        let fits = nfds >= 0
            && nints >= 0
            && (nfds as usize)
                .checked_add(nints as usize)
                .is_some_and(|n| n <= b.len().saturating_sub(NATIVE_HANDLE_HEADER) / 4);
        if first as usize != NATIVE_HANDLE_HEADER || b.len() < NATIVE_HANDLE_HEADER || !fits {
            return Err(BadParcel(format!("native handle ({first}, {nfds}, {nints}) in {} bytes", b.len())));
        }
        let (nfds, nints, first) = (nfds as usize, nints as usize, NATIVE_HANDLE_HEADER / 4);
        if nfds > 0 && !fds_installed {
            return Err(BadParcel("native handle with fds but no fd array".into()));
        }
        let mut fds = Vec::with_capacity(nfds);
        for i in 0..nfds {
            let raw = word(first.saturating_add(i))?;
            if raw < 0 {
                return Err(BadParcel(format!("native handle fd {raw}")));
            }
            // SAFETY: the kernel installed this fd for the transaction (the buffer's fd array says so, checked
            // by the caller); it stays open while the buffer lives.
            let fd = unsafe { BorrowedFd::borrow_raw(raw) };
            fds.push(fd.try_clone_to_owned().map_err(|e| BadParcel(format!("dup of a received fd: {e}")))?);
        }
        let ints = (0..nints).map(|i| word(first.saturating_add(nfds).saturating_add(i))).collect::<Result<_, _>>()?;
        Ok(Some(Handle { fds, ints }))
    }

    #[cfg(test)]
    pub(crate) fn parse_bytes(b: &[u8], fds_installed: bool) -> Result<Option<Handle>, BadParcel> {
        Handle::parse(b, fds_installed)
    }

    /// How many fds the handle in `b` says it has (0 for none or a malformed one).
    fn fd_count(b: &[u8]) -> usize {
        b.as_chunks::<4>().0.get(1).map_or(0, |w| i32::from_le_bytes(*w).max(0) as usize)
    }
}

/// Writing HIDL values.
impl Parcel {
    /// A HIDL call's first value: the interface's descriptor.
    pub fn hidl(descriptor: &str) -> Parcel {
        let mut p = Parcel::new();
        p.cstr(descriptor);
        p
    }

    /// A successful reply's status.
    pub fn hidl_ok() -> Parcel {
        let mut p = Parcel::new();
        p.i32(EX_NONE);
        p
    }

    pub fn hidl_string(&mut self, s: &str) {
        let chars = nul_terminated(s);
        let h = self.buffer(header(&chars, s.len()), None);
        self.buffer(chars, Some((h, 0)));
    }

    pub fn hidl_bytes(&mut self, b: &[u8]) {
        let data: Box<[u8]> = b.into();
        let h = self.buffer(header(&data, b.len()), None);
        self.buffer(data, Some((h, 0)));
    }

    /// A `vec<T>` of plain (pointer-free) elements given as their bytes.
    pub fn hidl_vec_raw(&mut self, elems: &[u8], count: usize) {
        let data: Box<[u8]> = elems.into();
        let h = self.buffer(header(&data, count), None);
        self.buffer(data, Some((h, 0)));
    }

    pub fn hidl_strings(&mut self, v: &[&str]) {
        let chars: Vec<Box<[u8]>> = v.iter().map(|s| nul_terminated(s)).collect();
        let elems: Box<[u8]> = chars.iter().zip(v).flat_map(|(c, s)| header(c, s.len())).collect();
        let h = self.buffer(header(&elems, v.len()), None);
        let e = self.buffer(elems, Some((h, 0)));
        for (i, c) in chars.into_iter().enumerate() {
            self.buffer(c, Some((e, i.saturating_mul(HEADER))));
        }
    }

    /// A native handle as libhwbinder writes one: its size as a u64 (0: null, and nothing follows), the handle
    /// as a buffer (inside `parent` at its offset, or top level), then an fd array for its fds.
    pub fn native_handle(&mut self, h: Option<&Native>, parent: Option<(usize, usize)>) {
        let Some(h) = h else { return self.u64(0) };
        let bytes = h.bytes();
        self.u64(bytes.len() as u64);
        let b = self.buffer(bytes, parent);
        if !h.fds.is_empty() {
            self.fd_array(h.fds.len(), b, NATIVE_HANDLE_HEADER);
        }
    }

    /// A `handle` argument (null: none).
    pub fn hidl_handle(&mut self, h: Option<&Native>) {
        self.native_handle(h, None);
    }

    /// A `vec<handle>`: the vector, its `hidl_handle` elements (pointer, owns flag: 16 bytes), then each handle
    /// embedded in its element.
    pub fn hidl_handles(&mut self, v: &[Option<&Native>]) {
        let elems: Box<[u8]> = vec![0u8; v.len().saturating_mul(HEADER)].into();
        let vh = self.buffer(header(&elems, v.len()), None);
        let e = self.buffer(elems, Some((vh, 0)));
        for (i, h) in v.iter().enumerate() {
            self.native_handle(*h, Some((e, i.saturating_mul(HEADER))));
        }
    }
}

fn nul_terminated(s: &str) -> Box<[u8]> {
    let mut b = Vec::new();
    b.extend_from_slice(s.as_bytes());
    b.push(0);
    b.into()
}

fn count_of(header: &[u8]) -> Result<usize, BadParcel> {
    header
        .as_chunks::<4>()
        .0
        .get(2)
        .map(|c| u32::from_le_bytes(*c) as usize)
        .ok_or_else(|| BadParcel(format!("hidl header of {} bytes", header.len())))
}

fn text(b: &[u8], len: usize) -> Result<String, BadParcel> {
    let b = b.get(..len).ok_or_else(|| BadParcel(format!("string of {len} in {} bytes", b.len())))?;
    Ok(String::from_utf8_lossy(b).into_owned())
}

/// Reading HIDL values.
impl<'a> Reader<'a> {
    /// A reply's status: Ok, or the exception and its message.
    pub fn hidl_status(&mut self) -> Result<(), Error> {
        match self.i32()? {
            EX_NONE => Ok(()),
            code => Err(Error::Exception(code, self.cstr().unwrap_or_default())),
        }
    }

    /// A call's descriptor, checked against the interface (or any of the interfaces) it should be.
    pub fn hidl_check(&mut self, descriptors: &[&str]) -> Result<(), BadParcel> {
        let d = self.cstr()?;
        if descriptors.contains(&d.as_str()) { Ok(()) } else { Err(BadParcel(format!("call for {d}"))) }
    }

    pub fn hidl_string(&mut self) -> Result<String, BadParcel> {
        let len = count_of(self.buffer()?)?;
        text(self.buffer()?, len)
    }

    pub fn hidl_bytes(&mut self) -> Result<Vec<u8>, BadParcel> {
        let len = count_of(self.buffer()?)?;
        let b = self.buffer()?;
        b.get(..len).map(<[u8]>::to_vec).ok_or_else(|| BadParcel(format!("{len} bytes in a buffer of {}", b.len())))
    }

    /// A `vec<T>` of plain elements: its count and bytes.
    /// A vector's header, then its element buffer: (count, elements). An empty vector may come without one.
    fn vector(&mut self) -> Result<(usize, &'a [u8]), BadParcel> {
        let n = count_of(self.buffer()?)?;
        if n == 0 && !self.at_object() {
            return Ok((0, &[]));
        }
        Ok((n, self.buffer()?))
    }

    pub fn hidl_vec_raw(&mut self) -> Result<(usize, &'a [u8]), BadParcel> {
        self.vector()
    }

    pub fn hidl_strings(&mut self) -> Result<Vec<String>, BadParcel> {
        let (n, elems) = self.vector()?;
        (0..n)
            .map(|i| {
                let len = count_of(elems.get(i.saturating_mul(HEADER)..).unwrap_or(&[]))?;
                text(self.buffer()?, len)
            })
            .collect()
    }

    /// A native handle as [`Parcel::native_handle`] writes it; its fds are ours now.
    pub fn native_handle(&mut self) -> Result<Option<Handle>, BadParcel> {
        if self.u64()? == 0 {
            return Ok(None);
        }
        let index = self.next_index();
        let b = self.buffer()?;
        let nfds = Handle::fd_count(b);
        if nfds > 0 {
            // The fd array must be this buffer's, over exactly the handle's fds: only then did the kernel
            // translate the numbers in the buffer.
            match self.object()? {
                Obj::FdArray { num, parent, offset }
                    if num == nfds && parent == index && offset == NATIVE_HANDLE_HEADER as u64 => {}
                o => return Err(BadParcel(format!("fd array of {nfds} at buffer {index} expected, got {o:?}"))),
            }
        }
        Handle::parse(b, nfds > 0)
    }

    pub fn hidl_handle(&mut self) -> Result<Option<Handle>, BadParcel> {
        self.native_handle()
    }

    pub fn hidl_handles(&mut self) -> Result<Vec<Option<Handle>>, BadParcel> {
        let (n, elems) = self.vector()?;
        if elems.len() < n.saturating_mul(HEADER) {
            return Err(BadParcel(format!("{n} handles in {} bytes", elems.len())));
        }
        (0..n).map(|_| self.native_handle()).collect()
    }
}

/// The interface chain `service` reports (most derived first, `IBase` last).
pub fn chain(service: &Remote) -> Result<Vec<String>, Error> {
    let r = service.call(INTERFACE_CHAIN, &Parcel::hidl(BASE), false)?.ok_or(Error::Failed)?;
    let mut p = r.reader();
    p.hidl_status()?;
    Ok(p.hidl_strings()?)
}

/// How the device's manifests say a HAL is reached (`IServiceManager::Transport`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Undeclared = 0,
    Hwbinder = 1,
    Passthrough = 2,
}

/// The hwbinder service manager (handle 0), as a client.
pub struct ServiceManager {
    pub binder: Arc<Binder>,
    looper: std::sync::Once,
}

impl ServiceManager {
    pub fn open() -> Result<ServiceManager, Error> {
        Ok(ServiceManager { binder: Binder::open(HWBINDER)?, looper: std::sync::Once::new() })
    }

    fn ask(&self, code: u32, p: &Parcel) -> Result<crate::Reply<'_>, Error> {
        let r = self.binder.call(0, code, p, false)?.ok_or(Error::Failed)?;
        r.reader().hidl_status()?;
        Ok(r)
    }

    /// Every registered `package@version::IName/instance`.
    pub fn list(&self) -> Result<Vec<String>, Error> {
        let r = self.ask(manager::LIST, &Parcel::hidl(MANAGER))?;
        let mut p = r.reader();
        p.i32()?;
        Ok(p.hidl_strings()?)
    }

    /// The instances registered for `fq_name`.
    pub fn instances(&self, fq_name: &str) -> Result<Vec<String>, Error> {
        let mut c = Parcel::hidl(MANAGER);
        c.hidl_string(fq_name);
        let r = self.ask(manager::LIST_BY_INTERFACE, &c)?;
        let mut p = r.reader();
        p.i32()?;
        Ok(p.hidl_strings()?)
    }

    pub fn transport(&self, fq_name: &str, instance: &str) -> Result<Transport, Error> {
        let mut c = Parcel::hidl(MANAGER);
        c.hidl_string(fq_name);
        c.hidl_string(instance);
        let r = self.ask(manager::GET_TRANSPORT, &c)?;
        let mut p = r.reader();
        p.i32()?;
        Ok(match p.u32()? & 0xff {
            1 => Transport::Hwbinder,
            2 => Transport::Passthrough,
            _ => Transport::Undeclared,
        })
    }

    /// `fq_name/instance` if it is registered now. Asking also starts a lazy HAL (the manager tells init).
    pub fn get(&self, fq_name: &str, instance: &str) -> Result<Option<Remote>, Error> {
        let mut c = Parcel::hidl(MANAGER);
        c.hidl_string(fq_name);
        c.hidl_string(instance);
        let r = self.ask(manager::GET, &c)?;
        let mut p = r.reader();
        p.i32()?;
        // The reference is taken while the reply (which holds one too) is still alive.
        Ok(match p.binder()? {
            Obj::Handle(h) => Some(self.binder.remote(h)),
            _ => None,
        })
    }

    /// Make sure a thread serves calls to this process's objects (callbacks).
    pub fn serve(&self) {
        self.looper.call_once(|| self.binder.spawn_looper());
    }

    /// `fq_name/instance`, waiting up to `wait` for it to register: told by the manager the moment it does
    /// (`registerForNotifications`), no polling.
    pub fn wait_for(&self, fq_name: &str, instance: &str, wait: Duration) -> Result<Option<Remote>, Error> {
        if let Some(r) = self.get(fq_name, instance)? {
            return Ok(Some(r));
        }
        self.serve();
        let seen = Arc::new(Waiter::default());
        let ptr = self.binder.add(seen.clone());
        let mut c = Parcel::hidl(MANAGER);
        c.hidl_string(fq_name);
        c.hidl_string(instance);
        c.local(ptr);
        let r = self.ask(manager::REGISTER_FOR_NOTIFICATIONS, &c)?;
        let mut p = r.reader();
        p.i32()?;
        if !p.bool()? {
            return Err(Error::Exception(EX_ILLEGAL_ARGUMENT, format!("notifications for {fq_name} refused")));
        }
        drop(r);
        let deadline = Instant::now().checked_add(wait);
        let mut got = seen.registered.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if got.iter().any(|i| i == instance) {
                drop(got);
                return self.get(fq_name, instance);
            }
            let left = deadline.map_or(wait, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Ok(None);
            }
            got = seen.changed.wait_timeout(got, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
}

/// Our `IServiceNotification`: collects the instances registered.
#[derive(Default)]
struct Waiter {
    registered: Mutex<Vec<String>>,
    changed: Condvar,
}

impl Object for Waiter {
    fn call(&self, code: u32, data: &mut Reader, reply: Option<&mut Parcel>, _: Caller) -> Result<(), i32> {
        match code {
            ON_REGISTRATION => {
                data.hidl_check(&[NOTIFICATION]).map_err(|_| EX_ILLEGAL_ARGUMENT)?;
                let _fq = data.hidl_string().map_err(|_| EX_ILLEGAL_ARGUMENT)?;
                let name = data.hidl_string().map_err(|_| EX_ILLEGAL_ARGUMENT)?;
                self.registered.lock().unwrap_or_else(|p| p.into_inner()).push(name);
                self.changed.notify_all();
                if let Some(r) = reply {
                    r.i32(EX_NONE);
                }
                Ok(())
            }
            INTERFACE_CHAIN => {
                let r = reply.ok_or(EX_ILLEGAL_ARGUMENT)?;
                r.i32(EX_NONE);
                r.hidl_strings(&[NOTIFICATION, BASE]);
                Ok(())
            }
            PING => reply.map(|r| r.i32(EX_NONE)).ok_or(EX_ILLEGAL_ARGUMENT),
            _ => Err(crate::UNKNOWN_TRANSACTION),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parcel::ANY;

    fn read_back(p: &Parcel) -> Reader<'_> {
        Reader::new(&p.data, &p.objects, ANY)
    }

    #[test]
    fn reserved_codes() {
        assert_eq!(INTERFACE_CHAIN, 0x0f43_484e);
        assert_eq!(PING, 0x0f50_4e47);
    }

    #[test]
    fn strings_are_a_header_and_its_characters() {
        let mut p = Parcel::hidl(MANAGER);
        p.hidl_string("android.hardware.graphics.composer@2.1::IComposer");
        p.hidl_strings(&["default", "", "secondary"]);
        p.hidl_bytes(&[1, 2, 3]);
        // 1 + 1 for the string, 2 + 3 for the vector, 2 for the bytes.
        assert_eq!(p.objects.len(), 9);
        // The vector's second string points into the element buffer at 16.
        let mut r = read_back(&p);
        assert_eq!(r.cstr().unwrap(), MANAGER);
        assert_eq!(r.hidl_string().unwrap(), "android.hardware.graphics.composer@2.1::IComposer");
        assert_eq!(r.hidl_strings().unwrap(), ["default", "", "secondary"]);
        assert_eq!(r.hidl_bytes().unwrap(), [1, 2, 3]);
    }

    #[test]
    fn a_string_header_points_at_its_characters() {
        let mut p = Parcel::new();
        p.hidl_string("ab");
        let chars = p.buffers[1].as_ptr() as u64;
        assert_eq!(&p.buffers[0][..8], chars.to_le_bytes());
        assert_eq!(count_of(&p.buffers[0]).unwrap(), 2);
        assert_eq!(&*p.buffers[1], b"ab\0");
    }

    #[test]
    fn handles_carry_their_fds_in_an_array() {
        let fd = std::fs::File::open("/dev/null").unwrap();
        let h = Handle { fds: vec![fd.into()], ints: vec![7, 8] };
        let n = h.native();
        let mut p = Parcel::new();
        p.hidl_handle(Some(&n));
        p.hidl_handle(None);
        p.hidl_handles(&[None, Some(&n)]);
        let mut r = read_back(&p);
        // Reading duplicates the fds it finds (here the sender's own; the kernel would install copies).
        let a = r.hidl_handle().unwrap().unwrap();
        assert_eq!((a.fds.len(), a.ints.clone()), (1, vec![7, 8]));
        assert!(r.hidl_handle().unwrap().is_none());
        let v = r.hidl_handles().unwrap();
        assert!(v[0].is_none());
        let b = v.into_iter().nth(1).unwrap().unwrap();
        assert_eq!(b.ints, [7, 8]);
        assert_ne!(a.fds[0].as_raw_fd(), fd_raw(&n));
        drop((a, b));
        assert_eq!(r.remaining(), 0);
    }

    fn fd_raw(n: &Native) -> i32 {
        n.fds[0]
    }

    #[test]
    fn an_empty_vector_may_come_without_elements() {
        let mut p = Parcel::new();
        p.buffer(header(&[], 0), None);
        p.u32(9);
        let mut r = read_back(&p);
        assert!(r.hidl_handles().unwrap().is_empty());
        assert_eq!(r.u32().unwrap(), 9);
    }
}
