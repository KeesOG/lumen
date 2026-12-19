//! HIDL fast message queues (`fmq_sync<T>`): a byte ring in shared memory with a 64-bit read counter and write
//! counter, one writer and one reader, described across binder by an `MQDescriptor`: a list of grantors (fd
//! index, offset, extent: 0 the read counter, 1 the write counter, 2 the ring) and the native handle with the fds.
use crate::hidl::{HEADER, Handle};
use crate::parcel::{BadParcel, Parcel, Reader};
use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};

/// `MQDescriptor` (64-bit): grantors `hidl_vec`, native handle pointer, quantum, flags.
const DESCRIPTOR: usize = 32;
/// `GrantorDescriptor`: flags, fd index, offset (u32 each), padding, extent (u64).
const GRANTOR: usize = 24;
/// `MQFlavor::kSynchronizedReadWrite`.
pub const SYNCHRONIZED: u32 = 1;
const PAGE: u64 = 4096;

/// One region of a queue: which fd of the handle, where in it, how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grantor {
    pub fd: u32,
    pub offset: u32,
    pub extent: u64,
}

/// A queue's description as it crosses binder.
#[derive(Debug)]
pub struct Descriptor {
    pub grantors: Vec<Grantor>,
    pub handle: Handle,
    /// Bytes per element.
    pub quantum: u32,
    pub flags: u32,
}

impl Parcel {
    /// An `fmq_sync<T>` argument.
    pub fn fmq(&mut self, d: &Descriptor) {
        let mut g = Vec::new();
        for x in &d.grantors {
            let mut e = [0u8; GRANTOR];
            e[4..8].copy_from_slice(&x.fd.to_le_bytes());
            e[8..12].copy_from_slice(&x.offset.to_le_bytes());
            e[16..24].copy_from_slice(&x.extent.to_le_bytes());
            g.extend_from_slice(&e);
        }
        let g: Box<[u8]> = g.into();
        let mut s = [0u8; DESCRIPTOR];
        s[..8].copy_from_slice(&(g.as_ptr() as u64).to_le_bytes());
        s[8..12].copy_from_slice(&(d.grantors.len() as u32).to_le_bytes());
        s[24..28].copy_from_slice(&d.quantum.to_le_bytes());
        s[28..32].copy_from_slice(&d.flags.to_le_bytes());
        let top = self.buffer(s, None);
        self.buffer(g, Some((top, 0)));
        self.native_handle(Some(&d.handle.native()), Some((top, HEADER)));
    }
}

impl Reader<'_> {
    /// An `fmq_sync<T>`; its fds are ours now.
    pub fn fmq(&mut self) -> Result<Descriptor, BadParcel> {
        let s = self.buffer()?;
        if s.len() < DESCRIPTOR {
            return Err(BadParcel(format!("queue descriptor of {} bytes", s.len())));
        }
        let word =
            |b: &[u8], at: usize| b.get(at..).and_then(|b| b.first_chunk()).map_or(0, |w| u32::from_le_bytes(*w));
        let (n, quantum, flags) = (word(s, 8) as usize, word(s, 24), word(s, 28));
        let g = self.buffer()?;
        if n.checked_mul(GRANTOR).is_none_or(|need| g.len() < need) {
            return Err(BadParcel(format!("{n} grantors in {} bytes", g.len())));
        }
        let grantors = g
            .as_chunks::<GRANTOR>()
            .0
            .iter()
            .take(n)
            .map(|e| Grantor {
                fd: word(e, 4),
                offset: word(e, 8),
                extent: e.get(16..).and_then(|b| b.first_chunk()).map_or(0, |w| u64::from_le_bytes(*w)),
            })
            .collect();
        let handle = self.native_handle()?.ok_or_else(|| BadParcel("queue without a handle".into()))?;
        Ok(Descriptor { grantors, handle, quantum, flags })
    }
}

/// A mapped region of a queue (mapped from the page its offset falls in).
struct Region {
    map: lsys::Mapping,
    at: usize,
}

impl Region {
    fn map(d: &Descriptor, g: &Grantor) -> io::Result<Region> {
        let fd = d.handle.fds.get(g.fd as usize).ok_or_else(|| io::Error::other("grantor names a missing fd"))?;
        // The other side wrote the descriptor: a region sits 8-aligned (the counters are read as atomics) and has
        // a size a mapping can have. (Its file's length cannot be asked for every kind of fd: ashmem reports none.)
        if !g.offset.is_multiple_of(8) || g.extent > u32::MAX as u64 {
            return Err(io::Error::other(format!("grantor at {} of {} bytes", g.offset, g.extent)));
        }
        let base = g.offset as u64 & !(PAGE - 1);
        let at = (g.offset as u64).saturating_sub(base) as usize;
        let map = lsys::Mapping::shared_at(fd.as_raw_fd(), base, at.saturating_add(g.extent as usize))?;
        Ok(Region { map, at })
    }
    fn ptr(&self) -> *mut u8 {
        // SAFETY: `at` is inside the mapping.
        unsafe { self.map.as_ptr().add(self.at) }
    }
    fn counter(&self) -> &AtomicU64 {
        // SAFETY: an 8-aligned 64-bit counter shared with the other side, which uses it atomically too.
        unsafe { &*self.ptr().cast::<AtomicU64>() }
    }
}

/// A synchronized queue, either end.
pub struct Queue {
    read: Region,
    write: Region,
    ring: Region,
    size: u64,
    /// Present for a queue we made: what to send the other side.
    pub descriptor: Option<Descriptor>,
}

impl Queue {
    /// A new queue of `size` bytes (`quantum` bytes per element): counters in the first page, the ring after.
    pub fn create(name: &str, size: u64, quantum: u32) -> io::Result<Queue> {
        let fd = lsys::shared_memory(name, PAGE.saturating_add(size))?;
        let d = Descriptor {
            grantors: vec![
                Grantor { fd: 0, offset: 0, extent: 8 },
                Grantor { fd: 0, offset: 8, extent: 8 },
                Grantor { fd: 0, offset: PAGE as u32, extent: size },
            ],
            handle: Handle { fds: vec![fd], ints: vec![] },
            quantum,
            flags: SYNCHRONIZED,
        };
        let mut q = Queue::open(&d)?;
        q.descriptor = Some(d);
        Ok(q)
    }

    /// The queue another process described.
    pub fn open(d: &Descriptor) -> io::Result<Queue> {
        let [read, write, ring, ..] = d.grantors.as_slice() else {
            return Err(io::Error::other(format!("queue with {} grantors", d.grantors.len())));
        };
        if d.flags != SYNCHRONIZED {
            return Err(io::Error::other(format!("queue flavor {}", d.flags)));
        }
        let size = ring.extent;
        if size == 0 || read.extent < 8 || write.extent < 8 {
            return Err(io::Error::other("queue without a ring or counters"));
        }
        Ok(Queue {
            read: Region::map(d, read)?,
            write: Region::map(d, write)?,
            ring: Region::map(d, ring)?,
            size,
            descriptor: None,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Bytes waiting to be read.
    pub fn available(&self) -> u64 {
        match self.used(self.write.counter().load(Ordering::Acquire), self.read.counter().load(Ordering::Acquire)) {
            u64::MAX => 0,
            n => n,
        }
    }

    /// Bytes between the counters, or `u64::MAX` when they are not a ring's (the other process owns one of them
    /// and may write anything there): then nothing fits and nothing is there, and no copy leaves the ring.
    fn used(&self, w: u64, r: u64) -> u64 {
        let n = w.wrapping_sub(r);
        if n > self.size { u64::MAX } else { n }
    }

    /// Append `bytes` whole, or nothing if they do not fit.
    pub fn write(&self, bytes: &[u8]) -> bool {
        let w = self.write.counter().load(Ordering::Relaxed);
        let r = self.read.counter().load(Ordering::Acquire);
        let used = self.used(w, r);
        if used == u64::MAX || bytes.len() as u64 > self.size.saturating_sub(used) {
            return false;
        }
        self.copy_in(w, bytes);
        self.write.counter().store(w.wrapping_add(bytes.len() as u64), Ordering::Release);
        true
    }

    /// Take exactly `out.len()` bytes, or nothing if fewer are there.
    pub fn read(&self, out: &mut [u8]) -> bool {
        let r = self.read.counter().load(Ordering::Relaxed);
        let w = self.write.counter().load(Ordering::Acquire);
        let used = self.used(w, r);
        if used == u64::MAX || out.len() as u64 > used {
            return false;
        }
        self.copy_out(r, out);
        self.read.counter().store(r.wrapping_add(out.len() as u64), Ordering::Release);
        true
    }

    fn split(&self, at: u64, n: usize) -> (usize, usize) {
        // `size` is not 0 ([`Queue::open`], [`Queue::create`]); were it, nothing is copied.
        let start = at.checked_rem(self.size).unwrap_or(0) as usize;
        let first = n.min((self.size as usize).saturating_sub(start));
        (start, first)
    }

    fn copy_in(&self, at: u64, b: &[u8]) {
        let (start, first) = self.split(at, b.len());
        // SAFETY: both pieces are inside the ring; the space is ours until the write counter moves.
        unsafe {
            let (head, tail) = b.split_at(first);
            std::ptr::copy_nonoverlapping(head.as_ptr(), self.ring.ptr().add(start), head.len());
            std::ptr::copy_nonoverlapping(tail.as_ptr(), self.ring.ptr(), tail.len());
        }
    }

    fn copy_out(&self, at: u64, out: &mut [u8]) {
        let (start, first) = self.split(at, out.len());
        // SAFETY: as copy_in; the bytes are ours until the read counter moves.
        unsafe {
            let (head, tail) = out.split_at_mut(first);
            std::ptr::copy_nonoverlapping(self.ring.ptr().add(start), head.as_mut_ptr(), head.len());
            std::ptr::copy_nonoverlapping(self.ring.ptr(), tail.as_mut_ptr(), tail.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parcel::ANY;

    /// The layout libhwbinder reads (an embedded native handle is preceded by its size as a u64): after a
    /// 56-byte token, the descriptor, its grantors, the size, the handle, its fd array.
    #[test]
    fn wire_layout() {
        let q = Queue::create("layout", 4096, 4).unwrap();
        let mut p = crate::Parcel::hidl("android.hardware.graphics.composer@2.1::IComposerClient");
        p.fmq(q.descriptor.as_ref().unwrap());
        assert_eq!(p.objects, [56, 96, 144, 184]);
        assert_eq!(p.data[136..144], 16u64.to_le_bytes());
    }

    #[test]
    fn a_ring_wraps_and_refuses_overflow() {
        let q = Queue::create("lumen-fmq-test", 16, 4).unwrap();
        let peer = Queue::open(q.descriptor.as_ref().unwrap()).unwrap();
        assert!(q.write(&[1; 12]));
        assert!(!q.write(&[2; 8]));
        let mut b = [0u8; 12];
        assert!(peer.read(&mut b));
        assert_eq!(b, [1; 12]);
        // Wraps around the end of the ring.
        let data: Vec<u8> = (0..16).collect();
        assert!(q.write(&data));
        let mut out = [0u8; 16];
        assert!(!peer.read(&mut [0u8; 17]));
        assert!(peer.read(&mut out));
        assert_eq!(out.to_vec(), data);
        assert_eq!(peer.available(), 0);
    }

    /// The other process owns one counter: whatever it writes there, no copy leaves the ring.
    #[test]
    fn counters_that_are_no_ring_move_nothing() {
        let q = Queue::create("lumen-fmq-test", 16, 4).unwrap();
        let mut big = [0u8; 4096];
        q.write.counter().store(u64::MAX - 3, Ordering::Release); // "a lot waiting"
        assert!(!q.read(&mut big) && !q.read(&mut [0u8; 4]));
        q.write.counter().store(0, Ordering::Release);
        q.read.counter().store(1 << 40, Ordering::Release); // read counter ahead of the write counter
        assert!(!q.write(&big) && !q.write(&[0u8; 4]) && !q.read(&mut [0u8; 4]));
    }

    #[test]
    fn a_misplaced_region_is_refused() {
        let q = Queue::create("lumen-fmq-test", 16, 4).unwrap();
        let mut d = q.descriptor.unwrap();
        d.grantors[2].extent = 1 << 40;
        assert!(Queue::open(&d).is_err());
        d.grantors[2].extent = 16;
        d.grantors[1].offset = 9;
        assert!(Queue::open(&d).is_err());
    }

    #[test]
    fn a_descriptor_crosses_a_parcel() {
        let q = Queue::create("lumen-fmq-test", 64, 4).unwrap();
        let mut p = Parcel::new();
        p.fmq(q.descriptor.as_ref().unwrap());
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        let d = r.fmq().unwrap();
        assert_eq!(d.grantors, q.descriptor.as_ref().unwrap().grantors);
        assert_eq!((d.quantum, d.flags), (4, SYNCHRONIZED));
        // The fd read back is the sender's own (no kernel in between): not ours to close.
        std::mem::forget(d.handle);
    }
}
