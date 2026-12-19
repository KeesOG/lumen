//! Graphics buffers the way every Treble vendor provides them: the allocator HAL (a binder service) hands out
//! buffers as native handles, the mapper HAL (loaded into this process) registers them here and gives CPU access.
//!
//! Which pair a vendor ships is read from its manifests, newest first:
//! - the AIDL allocator (`android.hardware.graphics.allocator.IAllocator/default`, Android 12+ vendors) with
//!   mapper 4.0, whose descriptor `allocate` takes;
//! - allocator 4.0 (HIDL) with mapper 4.0: descriptor `vec<uint8_t>`, `allocate` the only method (code 1);
//! - allocator 3.0 / 2.0 with mapper 3.0 / 2.1 / 2.0: descriptor `vec<uint32_t>`, `allocate` code 2.
//!
//! An AIDL allocator of version 2+ may name a stable C mapper (`AIMapper`, crate::aimapper; Android 14+ vendors,
//! which may ship no mapper 4.0): then buffers are described to its `allocate2` directly, no descriptor.
use crate::aimapper::Stable;
use binder::aidl::{self, Wire};
use binder::hidl::{Handle, Native, ServiceManager};
use binder::inproc::{FIRST_METHOD, Function, Hal, HandleRef, Ret, Vec16, method, native_handle, with_function};
use binder::{Parcel, Remote};
use std::ffi::c_void;

/// `IMapper` methods after `IBase`, the same in every version.
const CREATE_DESCRIPTOR: usize = FIRST_METHOD;
const IMPORT_BUFFER: usize = FIRST_METHOD + 1;
const FREE_BUFFER: usize = FIRST_METHOD + 2;
/// `lock` and `unlock`: 2.0–3.0 have `lockYCbCr` between them; 4.0 has `validateBufferSize` and
/// `getTransportSize` before `lock`, and `unlock` right after it.
fn lock_unlock(major: u32) -> (usize, usize) {
    if major >= 4 { (FIRST_METHOD + 5, FIRST_METHOD + 6) } else { (FIRST_METHOD + 3, FIRST_METHOD + 5) }
}

/// The HIDL allocators, newest first: (interface, `allocate`'s code, the mapper versions that pair with it).
const HIDL_ALLOCATORS: [(&str, u32, &[&str]); 3] = [
    ("android.hardware.graphics.allocator@4.0::IAllocator", 1, &["4.0"]),
    ("android.hardware.graphics.allocator@3.0::IAllocator", 2, &["3.0"]),
    ("android.hardware.graphics.allocator@2.0::IAllocator", 2, &["2.1", "2.0"]),
];
/// The AIDL allocator: its name, its methods, its HIDL mapper.
const AIDL_ALLOCATOR: &str = "android.hardware.graphics.allocator.IAllocator";
const AIDL_ALLOCATE: u32 = 1;
/// Version 2: `allocate2(in BufferDescriptorInfo, int count)`, `String getIMapperLibrarySuffix()`.
const AIDL_ALLOCATE2: u32 = 2;
const AIDL_MAPPER_SUFFIX: u32 = 4;
const AIDL_MAPPERS: &[&str] = &["4.0"];

/// The mapper an allocator's buffers go with: the stable C one it names (tried first), else a HIDL one.
#[derive(Debug, Clone)]
pub struct Wants {
    pub stable: Option<String>,
    pub hidl: &'static [&'static str],
}

/// A buffer descriptor from the mapper, as its allocator takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Descriptor {
    /// Mapper 2.0–3.0: `vec<uint32_t>`.
    Words(Vec<u32>),
    /// Mapper 4.0: `vec<uint8_t>`.
    Bytes(Vec<u8>),
    /// The stable C mapper has none: the allocator (`allocate2`) is told the buffer itself.
    Info { width: u32, height: u32, format: i32, usage: u64 },
}

/// `android.hardware.graphics.mapper@2.0::Error`.
fn error(what: &str, e: u32) -> String {
    let name = match e {
        1 => "BAD_DESCRIPTOR",
        2 => "BAD_BUFFER",
        3 => "BAD_VALUE",
        5 => "NO_RESOURCES",
        7 => "UNSUPPORTED",
        _ => "error",
    };
    format!("{what}: {name} ({e})")
}

fn result(what: &str, ret: &Ret, err: u32) -> Result<(), String> {
    match (ret.exception(), err) {
        (0, 0) => Ok(()),
        (0, e) => Err(error(what, e)),
        (x, _) => Err(format!("{what}: exception {x}")),
    }
}

/// `BufferDescriptorInfo` (4.0): a debug name first, a reserved region size last.
#[repr(C)]
struct DescriptorInfo4 {
    name: Vec16<u8>,
    width: u32,
    height: u32,
    layers: u32,
    format: i32,
    usage: u64,
    reserved_size: u64,
}

/// `BufferDescriptorInfo` (2.0–3.0).
#[repr(C)]
struct DescriptorInfo {
    width: u32,
    height: u32,
    layers: u32,
    format: i32,
    usage: u64,
}

/// `Rect`.
#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

/// The vendor's mapper.
pub enum Mapper {
    Hidl(HidlMapper),
    Stable(Stable),
}

impl Mapper {
    /// What `wants` names: the stable C mapper if it loads, else the newest HIDL one shipped.
    pub fn open(wants: &Wants) -> Result<Mapper, String> {
        if let Some(suffix) = &wants.stable {
            match Stable::open(suffix) {
                Ok(m) => return Ok(Mapper::Stable(m)),
                // Told by the allocator, so worth a line: the HIDL mapper may still be there.
                Err(e) => eprintln!("composer: {e}; trying mapper {}", wants.hidl.join("/")),
            }
        }
        HidlMapper::open(wants.hidl).map(Mapper::Hidl)
    }

    pub fn interface(&self) -> String {
        match self {
            Mapper::Hidl(m) => m.interface().into(),
            Mapper::Stable(m) => format!("AIMapper {}", m.path),
        }
    }

    pub fn descriptor(&self, width: u32, height: u32, format: i32, usage: u64) -> Result<Descriptor, String> {
        match self {
            Mapper::Hidl(m) => m.descriptor(width, height, format, usage),
            Mapper::Stable(_) => Ok(Descriptor::Info { width, height, format, usage }),
        }
    }

    /// Register a buffer received from the allocator: the mapper's own handle for it (`raw` stays the caller's).
    pub fn import(&self, raw: &Native) -> Result<*const c_void, String> {
        match self {
            Mapper::Hidl(m) => m.import(raw),
            Mapper::Stable(m) => m.import(&native_handle(&raw.fds, &raw.ints)),
        }
    }

    /// # Safety
    /// `buffer` came from [`Mapper::import`], is not freed yet and not used after.
    pub unsafe fn free(&self, buffer: *const c_void) -> Result<(), String> {
        // SAFETY: per the caller.
        unsafe {
            match self {
                Mapper::Hidl(m) => m.free(buffer),
                Mapper::Stable(m) => m.free(buffer),
            }
        }
    }

    /// CPU access to a whole `width`×`height` buffer: its address.
    /// # Safety
    /// `buffer` came from [`Mapper::import`] and is not freed.
    pub unsafe fn lock(&self, buffer: *const c_void, usage: u64, width: u32, height: u32) -> Result<*mut u8, String> {
        // SAFETY: per the caller.
        unsafe {
            match self {
                Mapper::Hidl(m) => m.lock(buffer, usage, width, height),
                Mapper::Stable(m) => m.lock(buffer, usage, width, height),
            }
        }
    }

    /// End CPU access: the release fence, ours (-1: none).
    /// # Safety
    /// `buffer` came from [`Mapper::import`] and is locked.
    pub unsafe fn unlock(&self, buffer: *const c_void) -> Result<i32, String> {
        // SAFETY: per the caller.
        unsafe {
            match self {
                Mapper::Hidl(m) => m.unlock(buffer),
                Mapper::Stable(m) => m.unlock(buffer),
            }
        }
    }
}

/// A HIDL mapper (2.0–4.0), loaded in process.
pub struct HidlMapper {
    hal: Hal,
    major: u32,
}

impl HidlMapper {
    /// The newest of `versions` (`"4.0"`, …) the vendor ships.
    pub fn open(versions: &[&str]) -> Result<HidlMapper, String> {
        let mut tried = vec![];
        for path in Hal::candidates("android.hardware.graphics.mapper", versions) {
            match Hal::load(&path, "IMapper") {
                Ok(hal) => {
                    let v = versions.iter().find(|v| hal.chain.iter().any(|d| d.ends_with(&format!("@{v}::IMapper"))));
                    match v.and_then(|v| v.split('.').next()?.parse().ok()) {
                        Some(major) => return Ok(HidlMapper { hal, major }),
                        None => tried.push(format!("{path}: {:?}", hal.chain)),
                    }
                }
                Err(e) => tried.push(e),
            }
        }
        Err(if tried.is_empty() {
            format!("no graphics mapper {} shipped", versions.join("/"))
        } else {
            tried.join("; ")
        })
    }

    pub fn interface(&self) -> &str {
        self.hal.chain.first().map_or("", String::as_str)
    }

    pub fn descriptor(&self, width: u32, height: u32, format: i32, usage: u64) -> Result<Descriptor, String> {
        let mut err = u32::MAX;
        let ret;
        let desc = if self.major >= 4 {
            type F = unsafe extern "C" fn(*const c_void, *const DescriptorInfo4, *const Function) -> Ret;
            // SAFETY: createDescriptor's slot and 4.0 signature.
            let f: F = unsafe { method(self.hal.obj, CREATE_DESCRIPTOR) };
            // hidl_string: its bytes NUL-terminated, the length without the NUL.
            let name = b"lumen\0";
            let mut info = DescriptorInfo4 {
                name: Vec16::of(&name[..]),
                width,
                height,
                layers: 1,
                format,
                usage,
                reserved_size: 0,
            };
            info.name.len -= 1;
            let mut desc = vec![];
            ret = with_function(
                // SAFETY: the callback's arguments: Error, const hidl_vec<uint8_t>&.
                |a| unsafe {
                    err = *a[0].cast::<u32>();
                    desc = (*a[1].cast::<Vec16<u8>>()).get().to_vec();
                },
                // SAFETY: a live mapper; the function and `info` outlive the call.
                |cb| unsafe { f(self.hal.obj, &info, cb) },
            );
            Descriptor::Bytes(desc)
        } else {
            type F = unsafe extern "C" fn(*const c_void, *const DescriptorInfo, *const Function) -> Ret;
            // SAFETY: createDescriptor's slot and 2.0–3.0 signature.
            let f: F = unsafe { method(self.hal.obj, CREATE_DESCRIPTOR) };
            let info = DescriptorInfo { width, height, layers: 1, format, usage };
            let mut desc = vec![];
            ret = with_function(
                // SAFETY: the callback's arguments: Error, const hidl_vec<uint32_t>&.
                |a| unsafe {
                    err = *a[0].cast::<u32>();
                    desc = (*a[1].cast::<Vec16<u32>>()).get().to_vec();
                },
                // SAFETY: a live mapper; the function outlives the call.
                |cb| unsafe { f(self.hal.obj, &info, cb) },
            );
            Descriptor::Words(desc)
        };
        result("createDescriptor", &ret, err)?;
        Ok(desc)
    }

    /// Register a buffer received from the allocator: the mapper's own handle for it (`raw` stays the caller's).
    pub fn import(&self, raw: &Native) -> Result<*const c_void, String> {
        type F = unsafe extern "C" fn(*const c_void, *const HandleRef, *const Function) -> Ret;
        // SAFETY: importBuffer's slot and signature.
        let f: F = unsafe { method(self.hal.obj, IMPORT_BUFFER) };
        let words = native_handle(&raw.fds, &raw.ints);
        let h = HandleRef::of(Some(&words));
        let (mut err, mut buf) = (u32::MAX, std::ptr::null());
        let ret = with_function(
            // SAFETY: Error, void* buffer.
            |a| unsafe {
                err = *a[0].cast::<u32>();
                buf = *a[1].cast::<*const c_void>();
            },
            // SAFETY: as above.
            |cb| unsafe { f(self.hal.obj, &h, cb) },
        );
        result("importBuffer", &ret, err)?;
        Ok(buf)
    }

    /// # Safety
    /// `buffer` came from [`HidlMapper::import`], is not freed yet and not used after.
    pub unsafe fn free(&self, buffer: *const c_void) -> Result<(), String> {
        type F = unsafe extern "C" fn(*const c_void, *const c_void) -> Ret;
        // SAFETY: freeBuffer's slot and signature.
        let ret = unsafe { method::<F>(self.hal.obj, FREE_BUFFER)(self.hal.obj, buffer) };
        result("freeBuffer", &ret, ret.u32())
    }

    /// CPU access to a whole `width`×`height` buffer: its address.
    /// # Safety
    /// `buffer` came from [`HidlMapper::import`] and is not freed.
    pub unsafe fn lock(&self, buffer: *const c_void, usage: u64, width: u32, height: u32) -> Result<*mut u8, String> {
        type F = unsafe extern "C" fn(
            *const c_void,
            *const c_void,
            u64,
            *const Rect,
            *const HandleRef,
            *const Function,
        ) -> Ret;
        // SAFETY: lock's slot and signature (the same in every version; 3.0 and 4.0 tell more after `data`).
        let f: F = unsafe { method(self.hal.obj, lock_unlock(self.major).0) };
        let rect = Rect { left: 0, top: 0, width: width as i32, height: height as i32 };
        let no_fence = HandleRef::of(None);
        let (mut err, mut data) = (u32::MAX, std::ptr::null_mut());
        let ret = with_function(
            // SAFETY: Error, void* data.
            |a| unsafe {
                err = *a[0].cast::<u32>();
                data = *a[1].cast::<*mut u8>();
            },
            // SAFETY: as above.
            |cb| unsafe { f(self.hal.obj, buffer, usage, &rect, &no_fence, cb) },
        );
        result("lock", &ret, err)?;
        Ok(data)
    }

    /// End CPU access: the release fence, ours (-1: none).
    /// # Safety
    /// `buffer` came from [`HidlMapper::import`] and is locked.
    pub unsafe fn unlock(&self, buffer: *const c_void) -> Result<i32, String> {
        type F = unsafe extern "C" fn(*const c_void, *const c_void, *const Function) -> Ret;
        // SAFETY: unlock's slot and signature.
        let f: F = unsafe { method(self.hal.obj, lock_unlock(self.major).1) };
        let (mut err, mut fence) = (u32::MAX, -1);
        let ret = with_function(
            // SAFETY: Error, const hidl_handle& fence. The mapper closes its fence after the callback: keep a copy.
            |a| unsafe {
                err = *a[0].cast::<u32>();
                if let Some(&fd) = (*a[1].cast::<HandleRef>()).parts().0.first() {
                    fence = lsys::dup_fd(fd);
                }
            },
            // SAFETY: as above.
            |cb| unsafe { f(self.hal.obj, buffer, cb) },
        );
        result("unlock", &ret, err)?;
        Ok(fence)
    }
}

/// The vendor's allocator service.
pub struct Allocator {
    service: Remote,
    kind: Kind,
    pub interface: &'static str,
    /// The mapper its buffers go with.
    pub wants: Wants,
}

enum Kind {
    Hidl { allocate: u32 },
    Aidl { wire: Wire, version: i32 },
}

impl Allocator {
    /// The newest allocator the vendor declares, waiting up to `wait` for it to run (it is started on demand).
    /// `aidl`: `/dev/binder`'s manager, where the AIDL allocator registers (none: HIDL only).
    pub fn open(
        hw: &ServiceManager,
        aidl: Option<&aidl::ServiceManager>,
        wait: std::time::Duration,
    ) -> Result<Allocator, String> {
        if let Some(sm) = aidl {
            let name = format!("{AIDL_ALLOCATOR}/default");
            // A manager that cannot answer (none on /dev/binder) declares nothing.
            if sm.is_declared(&name).unwrap_or(false) {
                let Some((service, _)) = sm.wait_for(&name, wait).map_err(|e| e.to_string())? else {
                    return Err(format!("{name}: declared, not running after {wait:?}"));
                };
                let wire = sm.wire;
                let version = aidl_version(&service, wire);
                // Version 2+ names its stable C mapper ("": none, use mapper 4.0).
                let stable = if version >= 2 { mapper_suffix(&service, wire).filter(|s| !s.is_empty()) } else { None };
                return Ok(Allocator {
                    service,
                    kind: Kind::Aidl { wire, version },
                    interface: AIDL_ALLOCATOR,
                    wants: Wants { stable, hidl: AIDL_MAPPERS },
                });
            }
        }
        for (fq, allocate, mappers) in HIDL_ALLOCATORS {
            if hw.transport(fq, "default").map_err(|e| e.to_string())? != binder::hidl::Transport::Hwbinder {
                continue;
            }
            return match hw.wait_for(fq, "default", wait).map_err(|e| e.to_string())? {
                Some(service) => Ok(Allocator {
                    service,
                    kind: Kind::Hidl { allocate },
                    interface: fq,
                    wants: Wants { stable: None, hidl: mappers },
                }),
                None => Err(format!("{fq}/default: declared, not running after {wait:?}")),
            };
        }
        Err("no graphics allocator declared (AIDL, 4.0, 3.0, 2.0)".into())
    }

    /// `count` buffers of `descriptor`: their row stride in pixels and their handles (fds ours).
    pub fn allocate(&self, descriptor: &Descriptor, count: u32) -> Result<(u32, Vec<Handle>), String> {
        let call = |c: &Parcel, code| self.service.call(code, c, false).map_err(|e| format!("allocate: {e}"));
        match (&self.kind, descriptor) {
            (Kind::Hidl { .. }, Descriptor::Info { .. }) => {
                Err("allocate: a HIDL allocator takes a mapper descriptor".into())
            }
            (Kind::Hidl { allocate }, d) => {
                let c = hidl_request(self.interface, d, count);
                let reply = call(&c, *allocate)?.expect("two-way");
                let mut r = reply.reader();
                let mut read = || -> Result<(u32, u32, Vec<Option<Handle>>), binder::Error> {
                    r.hidl_status()?;
                    Ok((r.u32()?, r.u32()?, r.hidl_handles()?))
                };
                let (err, stride, handles) = read().map_err(|e| format!("allocate: {e}"))?;
                if err != 0 {
                    return Err(error("allocate", err));
                }
                Ok((stride, handles.into_iter().flatten().collect()))
            }
            (Kind::Aidl { wire, version }, &Descriptor::Info { width, height, format, usage }) => {
                if *version < 2 {
                    return Err(format!("allocate: allocate2 needs allocator version 2, it is {version}"));
                }
                let c = aidl_request2(*wire, [width, height], format, usage, count);
                let reply = call(&c, AIDL_ALLOCATE2)?.expect("two-way");
                aidl_result(&mut reply.reader()).map_err(|e| format!("allocate2: {e}"))
            }
            (Kind::Aidl { wire, .. }, Descriptor::Bytes(d)) => {
                let c = aidl_request(*wire, d, count);
                let reply = call(&c, AIDL_ALLOCATE)?.expect("two-way");
                aidl_result(&mut reply.reader()).map_err(|e| format!("allocate: {e}"))
            }
            (Kind::Aidl { .. }, Descriptor::Words(_)) => {
                Err("allocate: the AIDL allocator takes a 4.0 descriptor".into())
            }
        }
    }
}

/// HIDL `allocate(descriptor, count)`.
fn hidl_request(interface: &str, d: &Descriptor, count: u32) -> Parcel {
    let mut c = Parcel::hidl(interface);
    match d {
        Descriptor::Words(w) => {
            let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
            c.hidl_vec_raw(&bytes, w.len());
        }
        Descriptor::Bytes(b) => c.hidl_vec_raw(b, b.len()),
        Descriptor::Info { .. } => unreachable!("refused before"),
    }
    c.u32(count);
    c
}

/// AIDL `AllocationResult allocate(in byte[] descriptor, in int count)`.
fn aidl_request(wire: Wire, d: &[u8], count: u32) -> Parcel {
    let mut c = Parcel::aidl(wire, AIDL_ALLOCATOR);
    c.i32(d.len() as i32);
    c.bytes(d);
    c.i32(count as i32);
    c
}

/// AIDL v2 `AllocationResult allocate2(in BufferDescriptorInfo descriptor, in int count)`. BufferDescriptorInfo:
/// `byte[128] name` (a fixed array: its length, then the bytes), width, height, layerCount, format, `long usage`,
/// `long reservedSize`, `ExtendableType[] additionalOptions`.
fn aidl_request2(wire: Wire, [width, height]: [u32; 2], format: i32, usage: u64, count: u32) -> Parcel {
    let mut c = Parcel::aidl(wire, AIDL_ALLOCATOR);
    c.i32(1);
    c.aidl_parcelable(|p| {
        let mut name = [0u8; 128];
        name[..5].copy_from_slice(b"lumen");
        p.i32(name.len() as i32);
        p.bytes(&name);
        p.i32(width as i32);
        p.i32(height as i32);
        p.i32(1);
        p.i32(format);
        p.i64(usage as i64);
        p.i64(0);
        p.i32(0);
    });
    c.i32(count as i32);
    c
}

/// Stable AIDL's `getInterfaceVersion` (1 if it will not say).
fn aidl_version(service: &Remote, wire: Wire) -> i32 {
    let ask = || -> Result<i32, binder::Error> {
        let r =
            service.call(aidl::GET_INTERFACE_VERSION, &Parcel::aidl(wire, AIDL_ALLOCATOR), false)?.expect("two-way");
        let mut d = r.reader();
        d.aidl_status()?;
        Ok(d.i32()?)
    };
    ask().unwrap_or(1)
}

/// `getIMapperLibrarySuffix` (allocator v2).
fn mapper_suffix(service: &Remote, wire: Wire) -> Option<String> {
    let ask = || -> Result<Option<String>, binder::Error> {
        let r = service.call(AIDL_MAPPER_SUFFIX, &Parcel::aidl(wire, AIDL_ALLOCATOR), false)?.expect("two-way");
        let mut d = r.reader();
        d.aidl_status()?;
        Ok(d.string16()?)
    };
    match ask() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("composer: getIMapperLibrarySuffix: {e}");
            None
        }
    }
}

/// `AllocationResult { int stride; NativeHandle[] buffers; }` after the status. A failure is a service-specific
/// `AllocationError`: 0 BAD_DESCRIPTOR, 1 NO_RESOURCES, 2 UNSUPPORTED.
fn aidl_result(r: &mut binder::Reader) -> Result<(u32, Vec<Handle>), binder::Error> {
    r.aidl_status()?;
    if r.i32()? == 0 {
        return Err(binder::Error::Exception(aidl::EX_NULL_POINTER, "null AllocationResult".into()));
    }
    Ok(r.aidl_parcelable(|r| Ok((r.i32()? as u32, r.aidl_native_handles()?)))?)
}

/// gralloc1's split usage → the HALs' `BufferUsage`: the same bits, but CPU "often" is 3 there, not 6.
pub fn usage(producer: u64, consumer: u64) -> u64 {
    let u = producer | consumer;
    let read = if u & 4 != 0 { 3 } else { u & 2 };
    let write = if u & 0x40 != 0 { 0x30 } else { u & 0x20 };
    (u & !0x66) | read | write
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapper4_info_layout() {
        // hidl_string 16 bytes, then width, height, layerCount, format, usage at 32, reservedSize at 40.
        assert_eq!(size_of::<DescriptorInfo4>(), 48);
        assert_eq!(std::mem::offset_of!(DescriptorInfo4, usage), 32);
        assert_eq!(std::mem::offset_of!(DescriptorInfo4, reserved_size), 40);
        assert_eq!(lock_unlock(4), (FIRST_METHOD + 5, FIRST_METHOD + 6));
        assert_eq!(lock_unlock(2), (FIRST_METHOD + 3, FIRST_METHOD + 5));
    }

    #[test]
    fn allocate2_wire() {
        let wire = Wire { sdk: 34, vendor: false };
        let c = aidl_request2(wire, [720, 1560], 1, 0x933, 3);
        let mut r = c.reader();
        r.aidl_token(wire).unwrap();
        assert_eq!((r.i32().unwrap(), r.i32().unwrap(), r.i32().unwrap()), (1, 4 + 4 + 128 + 4 * 4 + 8 + 8 + 4, 128));
        assert_eq!(&r.bytes(128).unwrap()[..6], b"lumen\0");
        let w: Vec<i32> = (0..4).map(|_| r.i32().unwrap()).collect();
        assert_eq!(w, [720, 1560, 1, 1]);
        assert_eq!((r.i64().unwrap(), r.i64().unwrap(), r.i32().unwrap()), (0x933, 0, 0));
        assert_eq!((r.i32().unwrap(), r.remaining()), (3, 0));
    }

    #[test]
    fn aidl_allocate_wire() {
        let wire = Wire { sdk: 33, vendor: false };
        let c = aidl_request(wire, &[1, 2, 3, 4, 5], 2);
        let token = Parcel::aidl(wire, AIDL_ALLOCATOR).len();
        assert_eq!(c.len(), token + 4 + 8 + 4, "byte[]: length, bytes padded to 4; then count");
        // A reply as the service writes it: status, present, AllocationResult { stride, NativeHandle[] }.
        let f = std::fs::File::open("/dev/null").unwrap();
        let fd = std::os::fd::AsRawFd::as_raw_fd(&f);
        let mut p = Parcel::aidl_ok();
        p.i32(1);
        p.aidl_parcelable(|p| {
            p.i32(736);
            p.aidl_native_handles(&[Native { fds: vec![fd], ints: vec![9; 3] }]);
        });
        let mut r = p.reader();
        let (stride, mut handles) = aidl_result(&mut r).unwrap();
        assert_eq!((stride, handles.len(), handles[0].ints.len()), (736, 1, 3));
        // On the host no kernel copies the fd: the number read is the one sent.
        assert_eq!(std::os::fd::IntoRawFd::into_raw_fd(handles[0].fds.pop().unwrap()), fd);
    }

    #[test]
    fn usage_maps_cpu_often() {
        // PRODUCER_CPU_WRITE_OFTEN | GPU_RENDER_TARGET, CONSUMER_CPU_READ_OFTEN | HWCOMPOSER.
        assert_eq!(super::usage(0x60 | 0x200, 0x6 | 0x800), 0x30 | 0x3 | 0x200 | 0x800);
        assert_eq!(super::usage(0x200, 0x800 | 0x1000), 0x1a00);
    }
}
