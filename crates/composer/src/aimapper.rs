//! The stable C mapper (`AIMapper`, IMapper 5; Android 14+ vendors): a plain C library, no HIDL. The AIDL
//! allocator (version 2+) names it: `getIMapperLibrarySuffix` gives `<suffix>`, the library is
//! `/vendor/lib64/hw/mapper.<suffix>.so`, exporting `ANDROID_HAL_STABLEC_VERSION` (≥ 5) and
//! `AIMapper_loadIMapper`. It has no descriptors: buffers are described to the allocator's `allocate2` directly.
use std::ffi::c_void;

/// `ARect`.
#[repr(C)]
struct ARect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

type Buffer = *const c_void;

/// `AIMapperV5`: function pointers, in the header's order (15; the ones not called are kept opaque).
#[repr(C)]
struct V5 {
    import_buffer: unsafe extern "C" fn(handle: *const i32, out: *mut Buffer) -> i32,
    free_buffer: unsafe extern "C" fn(Buffer) -> i32,
    get_transport_size: unsafe extern "C" fn(Buffer, *mut u32, *mut u32) -> i32,
    lock: unsafe extern "C" fn(Buffer, cpu_usage: u64, region: ARect, acquire_fence: i32, out: *mut *mut c_void) -> i32,
    unlock: unsafe extern "C" fn(Buffer, release_fence: *mut i32) -> i32,
    _rest: [usize; 10],
}

/// `AIMapper`: the version (aligned as `max_align_t`, so the struct is), then the version 5 functions.
#[repr(C)]
struct AIMapper {
    version: u32,
    v5: V5,
}

const VERSION_5: u32 = 5;

fn error(call: &str, e: i32) -> Result<(), String> {
    let name = match e {
        0 => return Ok(()),
        1 => "BAD_DESCRIPTOR",
        2 => "BAD_BUFFER",
        3 => "BAD_VALUE",
        5 => "NO_RESOURCES",
        7 => "UNSUPPORTED",
        _ => "",
    };
    Err(format!("AIMapper {call}: error {e} {name}"))
}

/// The library for `suffix` (only a plain file name: a suffix never leaves `hw/`).
pub fn path(suffix: &str) -> Result<String, String> {
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) {
        return Err(format!("AIMapper: bad library suffix {suffix:?}"));
    }
    Ok(format!("/vendor/lib64/hw/mapper.{suffix}.so"))
}

/// A loaded stable mapper (never unloaded).
pub struct Stable {
    mapper: *const AIMapper,
    pub path: String,
}

// SAFETY: AIMapper's functions may be called from any thread (the header's contract for the HAL).
unsafe impl Send for Stable {}
// SAFETY: as above.
unsafe impl Sync for Stable {}

impl Stable {
    pub fn open(suffix: &str) -> Result<Stable, String> {
        let path = path(suffix)?;
        let lib = lsys::Library::open(&path)?;
        let version = lib.sym(c"ANDROID_HAL_STABLEC_VERSION");
        if version.is_null() {
            return Err(format!("{path}: no ANDROID_HAL_STABLEC_VERSION"));
        }
        // SAFETY: the exported `uint32_t`.
        let version = unsafe { *version.cast::<u32>() };
        if version < VERSION_5 {
            return Err(format!("{path}: stable C version {version}, need {VERSION_5}"));
        }
        let load = lib.sym(c"AIMapper_loadIMapper");
        if load.is_null() {
            return Err(format!("{path}: no AIMapper_loadIMapper"));
        }
        type Load = unsafe extern "C" fn(*mut *const AIMapper) -> i32;
        let mut mapper = std::ptr::null();
        // SAFETY: the loader's signature; it fills `mapper`.
        error("load", unsafe { std::mem::transmute::<*mut c_void, Load>(load)(&mut mapper) })?;
        // SAFETY: a mapper the loader returned lives as long as the library, which stays loaded.
        if mapper.is_null() || unsafe { (*mapper).version } < VERSION_5 {
            return Err(format!("{path}: loader gave no version 5 mapper"));
        }
        Ok(Stable { mapper, path })
    }

    fn v5(&self) -> &V5 {
        // SAFETY: checked at open: version 5 or newer, so `v5` is there.
        unsafe { &(*self.mapper).v5 }
    }

    /// Register a buffer received from the allocator (`words`: its native handle, staying the caller's).
    pub fn import(&self, words: &[i32]) -> Result<*const c_void, String> {
        let mut out = std::ptr::null();
        // SAFETY: a valid native handle; `out` receives the mapper's own.
        error("importBuffer", unsafe { (self.v5().import_buffer)(words.as_ptr(), &mut out) })?;
        Ok(out)
    }

    /// # Safety
    /// `buffer` came from [`Stable::import`], is not freed yet and not used after.
    pub unsafe fn free(&self, buffer: *const c_void) -> Result<(), String> {
        // SAFETY: per the caller.
        error("freeBuffer", unsafe { (self.v5().free_buffer)(buffer) })
    }

    /// # Safety
    /// `buffer` came from [`Stable::import`] and is not freed.
    pub unsafe fn lock(&self, buffer: *const c_void, usage: u64, width: u32, height: u32) -> Result<*mut u8, String> {
        let region = ARect { left: 0, top: 0, right: width as i32, bottom: height as i32 };
        let mut data = std::ptr::null_mut();
        // SAFETY: per the caller; no acquire fence.
        error("lock", unsafe { (self.v5().lock)(buffer, usage, region, -1, &mut data) })?;
        Ok(data.cast())
    }

    /// The release fence, ours (-1: none).
    /// # Safety
    /// `buffer` came from [`Stable::import`] and is locked.
    pub unsafe fn unlock(&self, buffer: *const c_void) -> Result<i32, String> {
        let mut fence = -1;
        // SAFETY: per the caller.
        error("unlock", unsafe { (self.v5().unlock)(buffer, &mut fence) })?;
        Ok(fence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_follows_the_header() {
        assert_eq!(size_of::<V5>(), 15 * size_of::<usize>());
        assert_eq!(std::mem::offset_of!(AIMapper, v5), 8);
        assert_eq!(size_of::<ARect>(), 16);
    }

    #[test]
    fn suffixes_stay_in_hw() {
        assert_eq!(path("mali").unwrap(), "/vendor/lib64/hw/mapper.mali.so");
        assert!(path("../x").is_err());
        assert!(path("").is_err());
    }
}
