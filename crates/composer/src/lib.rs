//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! The display through the vendor's graphics HALs, the generic path of every Treble phone (D15, D17): buffers
//! from its allocator service (the mapper loaded in process), shown by its composer service. The GPU draws into
//! the buffers and the display engine scans them out: no copy.
//!
//! Covers: composers AIDL composer3 (Android 13+ vendors) and HIDL composer@2.1+ (Android 8–13); allocators AIDL
//! (with the stable C mapper `AIMapper` it names, or mapper 4.0), 4.0, 3.0, 2.0 (with their mappers). Each picked
//! from what the vendor declares. Not yet: HALs in vendor APEXes.
mod aimapper;
pub mod client;
pub mod commands;
mod composer3;
pub mod gralloc;
pub mod present;

use binder::hidl::Native;
pub use client::{Composer, Mode, vsync};
pub use present::Presenter;
use std::ffi::c_void;
use std::time::Duration;

/// HAL_PIXEL_FORMAT_RGBA_8888: bytes R, G, B, A.
pub const RGBA_8888: i32 = 1;
/// BufferUsage: GPU_RENDER_TARGET | COMPOSER_OVERLAY | GPU_TEXTURE.
pub const USAGE_SCANOUT_RENDER: u64 = 0x200 | 0x800 | 0x100;

/// One buffer from the vendor's allocator, registered with this process's mapper. `stride` in pixels.
#[derive(Debug)]
pub struct Buffer {
    /// The mapper's `native_handle_t`.
    pub handle: *const c_void,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: i32,
    pub usage: u64,
}

impl Buffer {
    /// The handle to send (its fds stay the mapper's).
    pub fn native(&self) -> Native {
        let h = binder::inproc::HandleRef::at(self.handle.cast());
        // SAFETY: a native_handle_t from the mapper, alive while the buffer is.
        let (fds, ints) = unsafe { h.parts() };
        Native { fds: fds.to_vec(), ints: ints.to_vec() }
    }
}

/// The allocator service and the mapper.
pub struct Buffers {
    mapper: gralloc::Mapper,
    alloc: gralloc::Allocator,
    _hw: binder::hidl::ServiceManager,
    _sm: Option<binder::aidl::ServiceManager>,
}

impl Buffers {
    /// The newest allocator the vendor declares, then the mapper whose descriptors it takes.
    pub fn open() -> Result<Buffers, String> {
        let hw = binder::hidl::ServiceManager::open().map_err(|e| e.to_string())?;
        let sm = binder::aidl::ServiceManager::for_device("/dev/binder", &vendorrc::prop).ok();
        let alloc = gralloc::Allocator::open(&hw, sm.as_ref(), Duration::from_secs(5))?;
        let mapper = gralloc::Mapper::open(&alloc.wants)?;
        Ok(Buffers { mapper, alloc, _hw: hw, _sm: sm })
    }

    /// "mapper …, allocator …".
    pub fn describe(&self) -> String {
        format!("{}, {}", self.mapper.interface(), self.alloc.interface)
    }

    pub fn alloc(&self, width: u32, height: u32, format: i32, usage: u64) -> Result<Buffer, String> {
        let desc = self.mapper.descriptor(width, height, format, usage)?;
        let (stride, raw) = self.alloc.allocate(&desc, 1)?;
        // The raw handle's fds close when `raw` goes; the mapper keeps its own.
        let first = raw.first().ok_or("allocate: no buffer")?;
        let handle = self.mapper.import(&first.native())?;
        Ok(Buffer { handle, width, height, stride, format, usage })
    }

    /// The buffer's pixels as the CPU sees them (rows `stride * 4` bytes apart).
    pub fn read(&self, b: &Buffer) -> Result<Vec<u8>, String> {
        const CPU_READ_OFTEN: u64 = 3;
        // SAFETY: the handle came from this mapper's import; the mapping is read before unlock.
        unsafe {
            let p = self.mapper.lock(b.handle, CPU_READ_OFTEN, b.width, b.height)?;
            // The size as a checked product: the stride is the allocator's word.
            let len = (b.stride as usize).checked_mul(4).and_then(|row| row.checked_mul(b.height as usize));
            let Some(len) = len.filter(|_| !p.is_null()) else {
                lsys::close_fd(self.mapper.unlock(b.handle)?);
                return Err("buffer size".into());
            };
            let v = std::slice::from_raw_parts(p, len).to_vec();
            lsys::close_fd(self.mapper.unlock(b.handle)?);
            Ok(v)
        }
    }

    pub fn free(&self, b: Buffer) {
        // SAFETY: the handle came from this mapper's import and is not used after.
        if let Err(e) = unsafe { self.mapper.free(b.handle) } {
            eprintln!("composer: {e}");
        }
    }
}
