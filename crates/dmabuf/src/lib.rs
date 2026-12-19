//! dma-buf allocation (G1.2 A): buffers the GPU renders into (imported with EGL_EXT_image_dma_buf_import) and the
//! CPU or a display engine reads. Three kernel interfaces, tried in the order kernels gained them, each recognised
//! from the kernel's own answer, never from a version table:
//!
//! - dma-heap (`/dev/dma_heap/system`, Linux 5.6+, GKI): DMA_HEAP_IOCTL_ALLOC returns an fd.
//! - ION, 4.12+ ABI (`/dev/ion`): ION_IOC_HEAP_QUERY lists heaps (name, type, id); ION_IOC_ALLOC returns an fd.
//! - ION, legacy ABI (≤ 4.11, e.g. 4.9 vendor kernels): ION_IOC_ALLOC returns a handle, ION_IOC_SHARE an fd, then
//!   ION_IOC_FREE drops the handle. Told apart like libion does: ION_IOC_FREE(handle 0) is ENOTTY on the new ABI.
//!
//! CPU access goes through DMA_BUF_IOCTL_SYNC (start/end), which makes cached buffers coherent on every kernel ≥ 4.6.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const fn iowr(ty: u8, nr: u64, size: usize) -> u64 {
    (3 << 30) | ((size as u64) << 16) | ((ty as u64) << 8) | nr
}
const fn iow(ty: u8, nr: u64, size: usize) -> u64 {
    (1 << 30) | ((size as u64) << 16) | ((ty as u64) << 8) | nr
}

// dma-heap: struct dma_heap_allocation_data { u64 len; u32 fd; u32 fd_flags; u64 heap_flags; }
const DMA_HEAP_IOCTL_ALLOC: u64 = iowr(b'H', 0, 24);
// ION 4.12+: struct ion_allocation_data { u64 len; u32 heap_id_mask; u32 flags; u32 fd; u32 unused; }
const ION_IOC_ALLOC: u64 = iowr(b'I', 0, 24);
// struct ion_heap_query { u32 cnt; u32 reserved0; u64 heaps; u32 reserved1; u32 reserved2; }
const ION_IOC_HEAP_QUERY: u64 = iowr(b'I', 8, 24);
// Legacy: struct ion_allocation_data { size_t len; size_t align; u32 heap_id_mask; u32 flags; i32 handle; } (32)
const ION_IOC_ALLOC_LEGACY: u64 = iowr(b'I', 0, 32);
// struct ion_handle_data { i32 handle; }, struct ion_fd_data { i32 handle; i32 fd; }
const ION_IOC_FREE_LEGACY: u64 = iowr(b'I', 1, 4);
const ION_IOC_SHARE_LEGACY: u64 = iowr(b'I', 4, 8);
// struct dma_buf_sync { u64 flags; }
const DMA_BUF_IOCTL_SYNC: u64 = iow(b'b', 0, 8);
const SYNC_READ: u64 = 1;
const SYNC_WRITE: u64 = 2;
const SYNC_START: u64 = 0;
const SYNC_END: u64 = 4;

pub const ION_FLAG_CACHED: u32 = 1;
pub const ION_HEAP_TYPE_SYSTEM: u32 = 0;
const O_CLOEXEC: u32 = 0o2_000_000;
const O_RDWR: u32 = 2;

/// One heap as the kernel reports it (4.12+ ION only; legacy ION cannot list its heaps).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heap {
    pub name: String,
    pub kind: u32,
    pub id: u32,
}

pub enum Allocator {
    DmaHeap(File),
    Ion { dev: File, heap_mask: u32, heap: String },
    IonLegacy { dev: File, heap_mask: u32 },
}

fn ioctl<T>(f: &File, req: u64, arg: &mut T) -> io::Result<i32> {
    // SAFETY: every caller passes a struct whose size and layout match `req`.
    unsafe { lsys::ioctl_ptr(f.as_raw_fd(), req, arg as *mut T) }
}

/// True when /dev/ion speaks the legacy (handle-based) ABI.
pub fn ion_is_legacy(dev: &File) -> bool {
    let mut handle = 0i32;
    ioctl(dev, ION_IOC_FREE_LEGACY, &mut handle).err().and_then(|e| e.raw_os_error()) != Some(25) // ENOTTY
}

/// The heaps a 4.12+ ION reports.
pub fn ion_heaps(dev: &File) -> io::Result<Vec<Heap>> {
    #[repr(C)]
    #[derive(Default)]
    struct Query {
        cnt: u32,
        r0: u32,
        heaps: u64,
        r1: u32,
        r2: u32,
    }
    let mut q = Query::default();
    ioctl(dev, ION_IOC_HEAP_QUERY, &mut q)?;
    let mut raw = vec![0u8; q.cnt as usize * 48];
    q.heaps = raw.as_mut_ptr() as u64;
    ioctl(dev, ION_IOC_HEAP_QUERY, &mut q)?;
    Ok(raw
        .as_chunks::<48>()
        .0
        .iter()
        .take(q.cnt as usize)
        .map(|h| {
            let end = h[..32].iter().position(|&c| c == 0).unwrap_or(32);
            Heap {
                name: String::from_utf8_lossy(&h[..end]).into_owned(),
                kind: u32::from_ne_bytes(h[32..36].try_into().unwrap()),
                id: u32::from_ne_bytes(h[36..40].try_into().unwrap()),
            }
        })
        .collect())
}

impl Allocator {
    /// The first interface the kernel offers. `legacy_heap_mask`: which heaps legacy ION may use; legacy ION has
    /// no way to list them, so the caller passes what it read from the kernel (see `legacy_heap_ids`).
    pub fn open(legacy_heap_mask: Option<u32>) -> io::Result<Self> {
        if let Ok(f) = OpenOptions::new().read(true).open("/dev/dma_heap/system") {
            return Ok(Allocator::DmaHeap(f));
        }
        let dev = OpenOptions::new().read(true).open("/dev/ion")?;
        if ion_is_legacy(&dev) {
            let heap_mask = legacy_heap_mask.ok_or_else(|| io::Error::other("legacy ION: heap mask unknown"))?;
            return Ok(Allocator::IonLegacy { dev, heap_mask });
        }
        let heaps = ion_heaps(&dev)?;
        let h = heaps
            .iter()
            .find(|h| h.kind == ION_HEAP_TYPE_SYSTEM)
            .ok_or_else(|| io::Error::other(format!("ION: no system heap in {heaps:?}")))?;
        Ok(Allocator::Ion { heap_mask: 1 << h.id, heap: h.name.clone(), dev })
    }

    pub fn describe(&self) -> String {
        match self {
            Allocator::DmaHeap(_) => "dma-heap system".into(),
            Allocator::Ion { heap, heap_mask, .. } => format!("ION heap {heap} (mask {heap_mask:#x})"),
            Allocator::IonLegacy { heap_mask, .. } => format!("legacy ION (mask {heap_mask:#x})"),
        }
    }

    /// A CPU-cached buffer of `len` bytes.
    pub fn alloc(&self, len: usize) -> io::Result<Buffer> {
        let fd = match self {
            Allocator::DmaHeap(f) => {
                let mut d = [len as u64, u64::from(O_RDWR | O_CLOEXEC), 0]; // len, fd | fd_flags << 32, heap_flags
                d[1] <<= 32;
                ioctl(f, DMA_HEAP_IOCTL_ALLOC, &mut d)?;
                d[1] as u32 as i32
            }
            Allocator::Ion { dev, heap_mask, .. } => {
                let mut d = [len as u64, u64::from(*heap_mask) | (u64::from(ION_FLAG_CACHED) << 32), 0];
                ioctl(dev, ION_IOC_ALLOC, &mut d)?;
                d[2] as u32 as i32
            }
            Allocator::IonLegacy { dev, heap_mask } => {
                #[repr(C)]
                struct Alloc {
                    len: usize,
                    align: usize,
                    mask: u32,
                    flags: u32,
                    handle: i32,
                }
                let mut a = Alloc { len, align: 4096, mask: *heap_mask, flags: ION_FLAG_CACHED, handle: 0 };
                ioctl(dev, ION_IOC_ALLOC_LEGACY, &mut a)?;
                let mut share = [a.handle, -1];
                let r = ioctl(dev, ION_IOC_SHARE_LEGACY, &mut share);
                let mut h = a.handle;
                let _ = ioctl(dev, ION_IOC_FREE_LEGACY, &mut h); // the fd keeps the buffer alive
                r?;
                share[1]
            }
        };
        // SAFETY: the kernel just returned this fd to us; nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Buffer { file: File::from(fd), len })
    }
}

/// Every allocator this kernel offers, best first: dma-heap, then ION's system heap (4.12+), then each legacy ION
/// heap id the kernel accepts a test allocation from (legacy ION cannot list heaps, so its answer to an allocation
/// is the only fact there is). The caller keeps the first one its consumer (the GPU) accepts.
pub fn candidates() -> impl Iterator<Item = Allocator> {
    // Lazy: legacy ION logs every refused allocation in the kernel log, so ids are tried only until the caller
    // has what it needs.
    let heap = OpenOptions::new().read(true).open("/dev/dma_heap/system").ok().map(Allocator::DmaHeap);
    let ion = OpenOptions::new().read(true).open("/dev/ion").ok();
    let legacy = ion.as_ref().is_some_and(ion_is_legacy);
    let modern: Vec<Allocator> = match &ion {
        Some(dev) if !legacy => ion_heaps(dev)
            .unwrap_or_default()
            .into_iter()
            .filter(|h| h.kind == ION_HEAP_TYPE_SYSTEM)
            .filter_map(|h| Some(Allocator::Ion { heap_mask: 1 << h.id, heap: h.name, dev: dev.try_clone().ok()? }))
            .collect(),
        _ => Vec::new(),
    };
    let old = (0..32).filter_map(move |id| {
        let dev = ion.as_ref().filter(|_| legacy)?.try_clone().ok()?;
        let a = Allocator::IonLegacy { dev, heap_mask: 1 << id };
        a.alloc(4096).is_ok().then_some(a)
    });
    heap.into_iter().chain(modern).chain(old)
}

/// `struct ion_heap_data` sizes etc. are fixed by the uapi; legacy ION heap ids come from the kernel's debugfs
/// (`/sys/kernel/debug/ion/heaps/<name>`) where it exists. Returns the names found.
pub fn legacy_heap_names() -> Vec<String> {
    std::fs::read_dir("/sys/kernel/debug/ion/heaps")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

pub struct Buffer {
    pub file: File,
    pub len: usize,
}

impl Buffer {
    /// The whole buffer mapped for CPU access (bracket reads/writes with begin_*/end_*).
    pub fn map(&self) -> io::Result<lsys::Mapping> {
        lsys::Mapping::shared(self.file.as_raw_fd(), self.len)
    }

    fn sync(&self, flags: u64) -> io::Result<()> {
        let mut f = flags;
        ioctl(&self.file, DMA_BUF_IOCTL_SYNC, &mut f).map(|_| ())
    }
    /// Before the CPU reads what a device wrote.
    pub fn begin_read(&self) -> io::Result<()> {
        self.sync(SYNC_START | SYNC_READ)
    }
    pub fn end_read(&self) -> io::Result<()> {
        self.sync(SYNC_END | SYNC_READ)
    }
    /// Around CPU writes a device will read.
    pub fn begin_write(&self) -> io::Result<()> {
        self.sync(SYNC_START | SYNC_WRITE)
    }
    pub fn end_write(&self) -> io::Result<()> {
        self.sync(SYNC_END | SYNC_WRITE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel() {
        assert_eq!(DMA_HEAP_IOCTL_ALLOC, 0xc018_4800);
        assert_eq!(ION_IOC_ALLOC, 0xc018_4900);
        assert_eq!(ION_IOC_HEAP_QUERY, 0xc018_4908);
        assert_eq!(ION_IOC_ALLOC_LEGACY, 0xc020_4900);
        assert_eq!(ION_IOC_FREE_LEGACY, 0xc004_4901);
        assert_eq!(ION_IOC_SHARE_LEGACY, 0xc008_4904);
        assert_eq!(DMA_BUF_IOCTL_SYNC, 0x4008_6200);
    }
}
