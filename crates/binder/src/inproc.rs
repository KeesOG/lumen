//! HALs that run inside this process ("passthrough"): the vendor's C++ object from `HIDL_FETCH_I<Name>` in its
//! `-impl.so`, called through its vtable the way libhidl does. The graphics mapper is only ever this way.
//!
//! The C++ ABI it relies on (Itanium C++ ABI on AArch64, the libc++ every vendor builds with):
//! - A method returns `Return<T>` (non-trivial, so in memory at the address in x8): the transport status first
//!   (exception code at 0, 0 = ok), `T` at 0x24 for a 4-byte `T`. [`Ret`] is room for any of them.
//! - The vtable starts with `IBase`'s 11 methods (isRemote, interfaceChain, debug, interfaceDescriptor,
//!   getHashChain, setHALInstrumentation, linkToDeath, ping, getDebugInfo, notifySyspropsChanged,
//!   unlinkToDeath), then the two destructors, then the interface's own methods: slot [`FIRST_METHOD`] on.
//! - Results come through a `const std::function<void(Args...)>&`: 32 bytes of inline storage, then the
//!   pointer to the callable at 0x20. The callable's vtable: complete and deleting destructor, `__clone()`,
//!   `__clone(dest)`, `destroy`, `destroy_deallocate`, `operator()` (each argument by address), `target`,
//!   `target_type`. A copy the HAL makes is a heap clone it frees through `destroy_deallocate`.
use std::ffi::{c_char, c_void};

/// The first slot of an interface's own methods.
pub const FIRST_METHOD: usize = 13;
const INTERFACE_CHAIN: usize = 1;

/// `hidl_vec<T>` / `hidl_string` in memory: pointer, count, owns flag.
#[repr(C)]
pub struct Vec16<T> {
    pub ptr: *const T,
    pub len: u32,
    pub owns: bool,
    _pad: [u8; 3],
}

impl<T> Vec16<T> {
    /// A borrowed view (the callee copies what it keeps).
    pub fn of(v: &[T]) -> Vec16<T> {
        Vec16 { ptr: v.as_ptr(), len: v.len() as u32, owns: false, _pad: [0; 3] }
    }
    /// # Safety
    /// `self` is a live `hidl_vec` (one handed to a callback, during the callback).
    pub unsafe fn get(&self) -> &[T] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            // SAFETY: per the caller.
            unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) }
        }
    }
}

/// `hidl_handle` in memory: a `native_handle_t*` and an owns flag.
#[repr(C)]
pub struct HandleRef {
    pub ptr: *const i32,
    pub owns: bool,
    _pad: [u8; 7],
}

impl HandleRef {
    /// Points at a `native_handle_t` (null: none).
    pub fn at(ptr: *const i32) -> HandleRef {
        HandleRef { ptr, owns: false, _pad: [0; 7] }
    }
    /// Points at `words` (a native handle: 12, fd count, int count, fds, ints) or nothing.
    pub fn of(words: Option<&[i32]>) -> HandleRef {
        HandleRef { ptr: words.map_or(std::ptr::null(), <[i32]>::as_ptr), owns: false, _pad: [0; 7] }
    }
    /// The handle's (fds, ints), borrowed from the callee; nothing for counts no native handle can have
    /// (libcutils: 0..=1024 each).
    /// # Safety
    /// `self` is a live `hidl_handle`.
    pub unsafe fn parts(&self) -> (&[i32], &[i32]) {
        const MAX: usize = 1024; // NATIVE_HANDLE_MAX_FDS, NATIVE_HANDLE_MAX_INTS
        if self.ptr.is_null() {
            return (&[], &[]);
        }
        // SAFETY: a native_handle_t: version, fd count, int count, then that many fds and ints.
        unsafe {
            let count = |i: usize| usize::try_from(*self.ptr.add(i)).ok().filter(|&n| n <= MAX);
            let (Some(nfds), Some(nints)) = (count(1), count(2)) else { return (&[], &[]) };
            let all = std::slice::from_raw_parts(self.ptr.add(3), nfds.saturating_add(nints));
            all.split_at(nfds)
        }
    }
}

/// A native handle's words for `fds` and `ints` (the fds stay the caller's).
pub fn native_handle(fds: &[i32], ints: &[i32]) -> Vec<i32> {
    let mut v = vec![12, fds.len() as i32, ints.len() as i32];
    v.extend_from_slice(fds);
    v.extend_from_slice(ints);
    v
}

/// Room for a `Return<T>`.
#[repr(C, align(16))]
pub struct Ret([u8; 64]);

impl Ret {
    /// The transport status: 0 ok. In process a failure means the HAL itself failed.
    pub fn exception(&self) -> i32 {
        self.0.first_chunk().map_or(-1, |b| i32::from_le_bytes(*b))
    }
    /// A 4-byte `T` (an `Error`).
    pub fn u32(&self) -> u32 {
        self.0.as_chunks::<4>().0.get(9).map_or(0, |b| u32::from_le_bytes(*b))
    }
}

/// A callable as libc++'s `std::function` sees one: vtable first, then our closure.
#[repr(C)]
#[derive(Clone, Copy)]
struct Callable {
    vtable: *const usize,
    ctx: *mut c_void,
    run: unsafe fn(*mut c_void, [*const c_void; 4]),
}

/// libc++'s `std::function`: inline storage, then the callable.
#[repr(C, align(16))]
pub struct Function {
    _storage: [usize; 4],
    callable: *mut Callable,
}

mod vt {
    use super::Callable;
    use std::ffi::c_void;
    pub unsafe extern "C" fn nothing(_: *mut Callable) {}
    pub unsafe extern "C" fn clone(this: *const Callable) -> *mut Callable {
        // SAFETY: `this` is a live Callable.
        Box::into_raw(Box::new(unsafe { *this }))
    }
    pub unsafe extern "C" fn clone_into(this: *const Callable, dest: *mut Callable) {
        // SAFETY: dest is storage for one Callable.
        unsafe { dest.write(*this) }
    }
    pub unsafe extern "C" fn free(this: *mut Callable) {
        // SAFETY: only heap clones (made by `clone`) are destroyed this way.
        drop(unsafe { Box::from_raw(this) })
    }
    pub unsafe extern "C" fn call(
        this: *mut Callable,
        a: *const c_void,
        b: *const c_void,
        c: *const c_void,
        d: *const c_void,
    ) {
        // SAFETY: the closure outlives the method call that runs it.
        unsafe { ((*this).run)((*this).ctx, [a, b, c, d]) }
    }
    pub unsafe extern "C" fn target(_: *const Callable, _: *const c_void) -> *const c_void {
        std::ptr::null()
    }
    /// A stand-in `type_info` (nothing here asks for it).
    pub static TYPE: [usize; 2] = [0; 2];
    pub unsafe extern "C" fn target_type(_: *const Callable) -> *const c_void {
        TYPE.as_ptr().cast()
    }
}

/// Offset to top, type_info, then the 9 slots; `Callable::vtable` points at the slots.
#[repr(C)]
struct Table {
    top: usize,
    type_info: *const (),
    slots: [*const (); 9],
}
// SAFETY: immutable function addresses.
unsafe impl Sync for Table {}

static VTABLE: Table = Table {
    top: 0,
    type_info: std::ptr::null(),
    slots: [
        vt::nothing as *const (),
        vt::nothing as *const (),
        vt::clone as *const (),
        vt::clone_into as *const (),
        vt::nothing as *const (),
        vt::free as *const (),
        vt::call as *const (),
        vt::target as *const (),
        vt::target_type as *const (),
    ],
};

/// Run `body` with a `std::function` whose calls run `f` with the arguments' addresses (unused ones are
/// garbage).
pub fn with_function<F: FnMut([*const c_void; 4]), R>(mut f: F, body: impl FnOnce(*const Function) -> R) -> R {
    unsafe fn run<F: FnMut([*const c_void; 4])>(ctx: *mut c_void, args: [*const c_void; 4]) {
        // SAFETY: ctx is the &mut F below, alive for the whole body.
        unsafe { (*ctx.cast::<F>())(args) }
    }
    let mut callable = Callable { vtable: VTABLE.slots.as_ptr().cast(), ctx: (&raw mut f).cast(), run: run::<F> };
    let func = Function { _storage: [0; 4], callable: &mut callable };
    body(&func)
}

/// Vtable slot `n` of `obj`, as the fn pointer type `T`.
/// # Safety
/// `obj` is a live C++ object whose slot `n` has signature `T`.
pub unsafe fn method<T: Copy>(obj: *const c_void, n: usize) -> T {
    const { assert!(size_of::<T>() == size_of::<usize>()) };
    // SAFETY: per the caller.
    unsafe {
        let table = *obj.cast::<*const usize>();
        std::mem::transmute_copy(&*table.add(n))
    }
}

/// A HAL object loaded from its implementation library (never unloaded).
pub struct Hal {
    pub obj: *const c_void,
    /// Its interface chain, most derived first.
    pub chain: Vec<String>,
    pub path: String,
}

// SAFETY: HIDL HAL objects are made to be called from any thread (binderized ones are).
unsafe impl Send for Hal {}
// SAFETY: as above.
unsafe impl Sync for Hal {}

impl Hal {
    /// `HIDL_FETCH_<iface>("default")` from `path`.
    pub fn load(path: &str, iface: &str) -> Result<Hal, String> {
        let lib = lsys::Library::open(path)?;
        let sym = std::ffi::CString::new(format!("HIDL_FETCH_{iface}")).map_err(|e| e.to_string())?;
        let f = lib.sym(&sym);
        if f.is_null() {
            return Err(format!("{path}: no {}", sym.to_string_lossy()));
        }
        type Fetch = unsafe extern "C" fn(*const c_char) -> *const c_void;
        // SAFETY: the entry point libhidl calls, with this signature.
        let obj = unsafe { std::mem::transmute::<*mut c_void, Fetch>(f)(c"default".as_ptr()) };
        if obj.is_null() {
            return Err(format!("{path}: {} gave nothing", sym.to_string_lossy()));
        }
        // SAFETY: a live HIDL object.
        let chain = unsafe { chain(obj) }?;
        Ok(Hal { obj, chain, path: path.into() })
    }

    /// Every `<package>@<version>-impl*.so` where libhidl looks (odm, vendor, system), newest version first
    /// among `versions`.
    pub fn candidates(package: &str, versions: &[&str]) -> Vec<String> {
        let mut out = vec![];
        for v in versions {
            let prefix = format!("{package}@{v}-impl");
            for dir in ["/odm/lib64/hw", "/vendor/lib64/hw", "/system/lib64/hw"] {
                let mut names: Vec<String> = std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with(&prefix) && n.ends_with(".so"))
                    .collect();
                names.sort();
                out.extend(names.into_iter().map(|n| format!("{dir}/{n}")));
            }
        }
        out
    }
}

/// `interfaceChain`.
/// # Safety
/// `obj` is a live HIDL object.
unsafe fn chain(obj: *const c_void) -> Result<Vec<String>, String> {
    type F = unsafe extern "C" fn(*const c_void, *const Function) -> Ret;
    // SAFETY: IBase slot 1 has this signature.
    let f: F = unsafe { method(obj, INTERFACE_CHAIN) };
    let mut chain = vec![];
    let ret = with_function(
        |a| {
            // SAFETY: the one argument is a hidl_vec<hidl_string>, alive during the callback.
            let v = unsafe { (*a[0].cast::<Vec16<Vec16<u8>>>()).get() };
            // SAFETY: each element is a hidl_string of that vector, alive as long as it.
            chain = v.iter().map(|s| String::from_utf8_lossy(unsafe { s.get() }).into_owned()).collect();
        },
        // SAFETY: obj is live, the function outlives the call.
        |func| unsafe { f(obj, func) },
    );
    match ret.exception() {
        0 => Ok(chain),
        e => Err(format!("interfaceChain: exception {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a C++ caller does: the callable at 0x20, its vtable slot 6, arguments by address; and a copy made
    /// and freed the way libc++ does it.
    #[test]
    fn called_and_copied_through_the_cpp_layout() {
        let mut got = (0u32, 0usize);
        with_function(
            // SAFETY: the caller below passes the addresses of a u32 and a usize, alive during the call.
            |a| got = unsafe { (*a[0].cast::<u32>(), *a[1].cast::<usize>()) },
            // SAFETY: `func` has the layout with_function builds (callable at 0x20, its table's slots 2 and 6).
            |func| unsafe {
                let callable = *func.cast::<u8>().add(0x20).cast::<*mut Callable>();
                let table = *callable.cast::<*const usize>();
                let clone: unsafe extern "C" fn(*const Callable) -> *mut Callable = std::mem::transmute(*table.add(2));
                let copy = clone(callable);
                let op: unsafe extern "C" fn(*mut Callable, *const u32, *const usize) =
                    std::mem::transmute(*table.add(6));
                op(copy, &7, &0x1234);
                let free: unsafe extern "C" fn(*mut Callable) = std::mem::transmute(*table.add(5));
                free(copy);
            },
        );
        assert_eq!(got, (7, 0x1234));
        assert_eq!(size_of::<Vec16<u32>>(), 16);
        assert_eq!(size_of::<HandleRef>(), 16);
        assert_eq!(std::mem::offset_of!(Function, callable), 0x20);
    }
}
