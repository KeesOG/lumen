//! Parcels: the bytes and objects of one transaction. Outgoing: [`Parcel`]; incoming: [`Reader`] over the
//! driver's buffer. Values are 4-byte aligned (both libbinder and libhwbinder pad every value to 4); objects are
//! flat structs in the data whose offsets travel beside it. HIDL's embedded data (strings, vectors, handles) goes
//! in scatter-gather buffers ([`Parcel::buffer`]) that the kernel copies and links up by parent index.
use crate::sys::{self, BufferObj, FdArray, Flat};

/// Why a parcel could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadParcel(pub String);

impl std::fmt::Display for BadParcel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "bad parcel: {}", self.0)
    }
}

fn bad<T>(what: impl Into<String>) -> Result<T, BadParcel> {
    Err(BadParcel(what.into()))
}

/// An outgoing parcel.
#[derive(Default, Debug)]
pub struct Parcel {
    pub(crate) data: Vec<u8>,
    /// Byte offsets of the objects in `data`, in order: an object's index here is how a buffer names its parent.
    pub(crate) objects: Vec<u64>,
    /// Scatter-gather payloads; boxed so their addresses (written into the buffer objects) never move.
    pub(crate) buffers: Vec<Box<[u8]>>,
}

impl Parcel {
    pub fn new() -> Parcel {
        Parcel::default()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Reads this parcel back as a receiver would (tests of encodings; no kernel translates its objects).
    pub fn reader(&self) -> Reader<'_> {
        Reader::new(&self.data, &self.objects, ANY)
    }

    fn put(&mut self, b: &[u8]) {
        self.data.extend_from_slice(b);
        self.data.resize(self.data.len().next_multiple_of(4), 0);
    }

    pub fn i32(&mut self, v: i32) {
        self.put(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.put(&v.to_le_bytes());
    }
    pub fn i64(&mut self, v: i64) {
        self.put(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.put(&v.to_le_bytes());
    }
    pub fn f32(&mut self, v: f32) {
        self.put(&v.to_le_bytes());
    }
    /// A bool as both libraries write it: one value slot, 0 or 1.
    pub fn bool(&mut self, v: bool) {
        self.u32(v as u32);
    }
    /// Raw bytes, padded to 4.
    pub fn bytes(&mut self, b: &[u8]) {
        self.put(b);
    }
    /// A NUL-terminated string (HIDL's interface token).
    pub fn cstr(&mut self, s: &str) {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        self.put(&b);
    }
    /// A String16 (AIDL): length in UTF-16 units (-1: null), the units, a 0 unit, padded to 4.
    pub fn string16(&mut self, s: Option<&str>) {
        let Some(s) = s else { return self.i32(-1) };
        let units: Vec<u16> = s.encode_utf16().collect();
        self.i32(units.len() as i32);
        let mut b: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
        b.extend_from_slice(&[0, 0]);
        self.put(&b);
    }

    fn object<T: Copy>(&mut self, o: &T) -> usize {
        self.objects.push(self.data.len() as u64);
        // SAFETY: T is one of the kernel's plain repr(C) object structs.
        let b = unsafe { std::slice::from_raw_parts((o as *const T).cast::<u8>(), size_of::<T>()) };
        self.put(b);
        self.objects.len().saturating_sub(1)
    }

    /// A local object of this process (`ptr` from [`crate::Binder::add`]).
    pub fn local(&mut self, ptr: u64) {
        // No minimum priority (0x7f), as libbinder writes its own objects.
        self.object(&Flat { kind: sys::TYPE_BINDER, flags: 0x7f | sys::FLAT_ACCEPTS_FDS, value: ptr, cookie: ptr });
    }
    /// A remote object by its handle in this process.
    pub fn handle(&mut self, handle: u32) {
        self.object(&Flat {
            kind: sys::TYPE_HANDLE,
            flags: 0x7f | sys::FLAT_ACCEPTS_FDS,
            value: handle as u64,
            cookie: 0,
        });
    }
    /// The null object: an empty local object that is not listed among the objects, as libhwbinder writes it.
    /// Listed, the kernel would read pointer 0 as the context manager's own node and hand the receiver a reference
    /// to it.
    pub fn null_binder(&mut self) {
        let o = Flat { kind: sys::TYPE_BINDER, ..Flat::default() };
        // SAFETY: Flat is a plain repr(C) kernel struct.
        let b = unsafe { std::slice::from_raw_parts((&raw const o).cast::<u8>(), size_of::<Flat>()) };
        self.put(b);
    }
    /// A file descriptor; the receiver gets its own copy (ours stays ours).
    pub fn fd(&mut self, fd: i32) {
        self.object(&Flat { kind: sys::TYPE_FD, flags: 0x7f, value: fd as u32 as u64, cookie: 0 });
    }

    /// A scatter-gather buffer holding `bytes`; `parent`: the buffer object (index) and offset of the pointer
    /// field that points at it (the kernel rewrites that field for the receiver). Returns this buffer's index.
    /// The bytes do not move once boxed, so a parent built before this call may already hold their address.
    pub fn buffer(&mut self, bytes: impl Into<Box<[u8]>>, parent: Option<(usize, usize)>) -> usize {
        let b: Box<[u8]> = bytes.into();
        let (p, off) = parent.unwrap_or((0, 0));
        let o = BufferObj {
            kind: sys::TYPE_PTR,
            flags: if parent.is_some() { sys::BUFFER_HAS_PARENT } else { 0 },
            buffer: if b.is_empty() { 0 } else { b.as_ptr() as u64 },
            length: b.len() as u64,
            parent: p as u64,
            parent_offset: off as u64,
        };
        self.buffers.push(b);
        self.object(&o)
    }

    /// `num` fds stored as i32s at `offset` inside buffer `parent`: the kernel gives the receiver its copies.
    pub fn fd_array(&mut self, num: usize, parent: usize, offset: usize) {
        self.object(&FdArray {
            kind: sys::TYPE_FDA,
            pad: 0,
            num_fds: num as u64,
            parent: parent as u64,
            parent_offset: offset as u64,
        });
    }

    /// Bytes of scatter-gather payload, each buffer 8-aligned as the kernel counts them.
    pub(crate) fn buffers_size(&self) -> u64 {
        self.buffers.iter().map(|b| b.len().next_multiple_of(8) as u64).sum()
    }
}

/// An object read from a parcel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object<'a> {
    /// One of our local objects (its pointer), as the receiver of a transaction sees it.
    Local(u64),
    /// A remote object; the handle is valid while the parcel is (take a reference to keep it).
    Handle(u32),
    Null,
    /// A file descriptor the kernel installed for us: ours to close.
    Fd(i32),
    /// A scatter-gather buffer and its parent link.
    Buffer {
        data: &'a [u8],
        parent: Option<(u64, u64)>,
    },
    /// An fd array: the fds are in the parent buffer.
    FdArray {
        num: usize,
        parent: u64,
        offset: u64,
    },
}

/// Reading a parcel. `data` and `offsets` live in the driver's mapping (or a test's memory).
pub struct Reader<'a> {
    data: &'a [u8],
    offsets: &'a [u64],
    pos: usize,
    next: usize,
    /// Where scatter-gather buffers may point: the driver's mapping. A buffer object pointing elsewhere is refused.
    within: (usize, usize),
}

impl<'a> Reader<'a> {
    /// `within`: the address range buffers must lie in (start, end).
    pub fn new(data: &'a [u8], offsets: &'a [u64], within: (usize, usize)) -> Reader<'a> {
        Reader { data, offsets, pos: 0, next: 0, within }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], BadParcel> {
        // A length a peer chose may be anything: no sum that can wrap (release builds abort on a panic).
        let taken = self.pos.checked_add(n).and_then(|end| Some((end, self.data.get(self.pos..end)?)));
        let Some((end, b)) = taken else {
            return bad(format!("{n} bytes wanted at {} of {}", self.pos, self.data.len()));
        };
        self.pos = end.next_multiple_of(4).min(self.data.len());
        Ok(b)
    }

    fn word(&mut self) -> Result<[u8; 4], BadParcel> {
        self.take(4)?.first_chunk().copied().ok_or_else(|| BadParcel("short".into()))
    }
    fn wide(&mut self) -> Result<[u8; 8], BadParcel> {
        self.take(8)?.first_chunk().copied().ok_or_else(|| BadParcel("short".into()))
    }

    pub fn i32(&mut self) -> Result<i32, BadParcel> {
        Ok(i32::from_le_bytes(self.word()?))
    }
    pub fn u32(&mut self) -> Result<u32, BadParcel> {
        Ok(u32::from_le_bytes(self.word()?))
    }
    pub fn i64(&mut self) -> Result<i64, BadParcel> {
        Ok(i64::from_le_bytes(self.wide()?))
    }
    pub fn u64(&mut self) -> Result<u64, BadParcel> {
        Ok(u64::from_le_bytes(self.wide()?))
    }
    pub fn f32(&mut self) -> Result<f32, BadParcel> {
        Ok(f32::from_le_bytes(self.word()?))
    }
    pub fn bool(&mut self) -> Result<bool, BadParcel> {
        Ok(self.u32()? & 0xff != 0)
    }
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], BadParcel> {
        self.take(n)
    }
    pub fn cstr(&mut self) -> Result<String, BadParcel> {
        let rest = self.data.get(self.pos..).unwrap_or_default();
        let mut parts = rest.splitn(2, |&b| b == 0);
        let (Some(text), Some(_)) = (parts.next(), parts.next()) else {
            return bad("unterminated string".to_string());
        };
        let s = String::from_utf8_lossy(text).into_owned();
        self.take(text.len().saturating_add(1))?;
        Ok(s)
    }
    pub fn string16(&mut self) -> Result<Option<String>, BadParcel> {
        let n = self.i32()?;
        if n < 0 {
            return Ok(None);
        }
        let b = self.take((n as usize).saturating_add(1).saturating_mul(2))?;
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().take(n as usize).map(|c| u16::from_le_bytes(*c)).collect();
        Ok(Some(String::from_utf16_lossy(&units)))
    }

    /// The object at the current position (it must be the next one the offsets list).
    pub fn object(&mut self) -> Result<Object<'a>, BadParcel> {
        if self.offsets.get(self.next) != Some(&(self.pos as u64)) {
            return bad(format!("no object at {}", self.pos));
        }
        self.next = self.next.saturating_add(1);
        let kind = u32::from_le_bytes(self.take_peek()?);
        Ok(match kind {
            sys::TYPE_PTR => {
                let o: BufferObj = self.read_struct()?;
                let (start, end) = (o.buffer as usize, (o.buffer as usize).saturating_add(o.length as usize));
                let data = if o.buffer == 0 || o.length == 0 {
                    &[][..]
                } else if start < self.within.0 || end > self.within.1 {
                    return bad(format!("buffer {start:#x}+{} outside the mapping", o.length));
                } else {
                    // SAFETY: the kernel copied the buffer into the same mapping the parcel lives in and gave its
                    // address; it lives as long as the parcel.
                    unsafe { std::slice::from_raw_parts(o.buffer as *const u8, o.length as usize) }
                };
                let parent = (o.flags & sys::BUFFER_HAS_PARENT != 0).then_some((o.parent, o.parent_offset));
                Object::Buffer { data, parent }
            }
            sys::TYPE_FDA => {
                let o: FdArray = self.read_struct()?;
                Object::FdArray { num: o.num_fds as usize, parent: o.parent, offset: o.parent_offset }
            }
            _ => {
                let o: Flat = self.read_struct()?;
                match o.kind {
                    sys::TYPE_BINDER | sys::TYPE_WEAK_BINDER if o.value == 0 => Object::Null,
                    sys::TYPE_BINDER | sys::TYPE_WEAK_BINDER => Object::Local(o.value),
                    sys::TYPE_HANDLE | sys::TYPE_WEAK_HANDLE => Object::Handle(o.value as u32),
                    sys::TYPE_FD => Object::Fd(o.value as u32 as i32),
                    k => return bad(format!("object type {k:#x}")),
                }
            }
        })
    }

    /// The 4 bytes at the current position, not consumed.
    fn take_peek(&self) -> Result<[u8; 4], BadParcel> {
        match self.data.get(self.pos..).and_then(|d| d.first_chunk::<4>()) {
            Some(b) => Ok(*b),
            None => bad(format!("object header at {} of {}", self.pos, self.data.len())),
        }
    }

    /// Closes the file descriptors of objects not read yet. The kernel installs every `fd` object of a call in
    /// our table and does not take them back when the buffer is freed (only fd arrays): a call whose handler
    /// read none of them would leave them open for good, and any caller could fill the table that way.
    pub(crate) fn close_unread_fds(&self) {
        for &off in self.offsets.get(self.next..).unwrap_or(&[]) {
            let Some(o) = usize::try_from(off).ok().and_then(|o| self.data.get(o..)?.first_chunk::<16>()) else {
                continue;
            };
            if u32::from_le_bytes(*o.first_chunk::<4>().unwrap_or(&[0; 4])) == sys::TYPE_FD {
                lsys::close_fd(u32::from_le_bytes([o[8], o[9], o[10], o[11]]) as i32);
            }
        }
    }

    fn read_struct<T: Copy + Default>(&mut self) -> Result<T, BadParcel> {
        let b = self.take(size_of::<T>())?;
        let mut v = T::default();
        // SAFETY: T is a plain repr(C) kernel struct of exactly b.len() bytes.
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), (&raw mut v).cast::<u8>(), b.len()) };
        Ok(v)
    }

    /// The next object as a binder: a remote handle, a local object, or none.
    pub fn binder(&mut self) -> Result<Object<'a>, BadParcel> {
        if !self.at_object() {
            // A null binder is written without being listed (see [`Parcel::null_binder`]).
            let o: Flat = self.read_struct()?;
            return match (o.kind, o.value) {
                (sys::TYPE_BINDER, 0) => Ok(Object::Null),
                _ => bad(format!("unlisted object {:#x}", o.kind)),
            };
        }
        match self.object()? {
            o @ (Object::Handle(_) | Object::Local(_) | Object::Null) => Ok(o),
            o => bad(format!("binder expected, got {o:?}")),
        }
    }

    /// The index the next object has in the parcel's object list (how an fd array names its parent buffer).
    pub(crate) fn next_index(&self) -> u64 {
        self.next as u64
    }

    /// Whether the next object starts here.
    pub fn at_object(&self) -> bool {
        self.offsets.get(self.next) == Some(&(self.pos as u64))
    }

    /// The next object as a scatter-gather buffer.
    pub fn buffer(&mut self) -> Result<&'a [u8], BadParcel> {
        match self.object()? {
            Object::Buffer { data, .. } => Ok(data),
            o => bad(format!("buffer expected, got {o:?}")),
        }
    }
}

pub(crate) const ANY: (usize, usize) = (0, usize::MAX);

#[cfg(test)]
mod tests {
    use super::*;

    /// A null binder is not listed: the kernel would make pointer 0 a reference to the context manager.
    #[test]
    fn a_null_binder_is_not_listed() {
        let mut p = Parcel::new();
        p.null_binder();
        p.handle(3);
        assert_eq!(p.objects, [24]);
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert_eq!(r.binder().unwrap(), Object::Null);
        assert_eq!(r.binder().unwrap(), Object::Handle(3));
    }

    #[test]
    fn values_round_trip_aligned() {
        let mut p = Parcel::new();
        p.i32(-5);
        p.bool(true);
        p.cstr("android.hidl.base@1.0::IBase");
        p.string16(Some("héllo"));
        p.string16(None);
        p.u64(1 << 40);
        assert_eq!(p.len() % 4, 0);
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert_eq!(r.i32().unwrap(), -5);
        assert!(r.bool().unwrap());
        assert_eq!(r.cstr().unwrap(), "android.hidl.base@1.0::IBase");
        assert_eq!(r.string16().unwrap().as_deref(), Some("héllo"));
        assert_eq!(r.string16().unwrap(), None);
        assert_eq!(r.u64().unwrap(), 1 << 40);
        assert_eq!(r.remaining(), 0);
        assert!(r.i32().is_err());
    }

    #[test]
    fn string16_layout() {
        let mut p = Parcel::new();
        p.string16(Some("ab"));
        // length 2, 'a' 'b' and the 0 unit (6 bytes) padded to 8.
        assert_eq!(p.data, [2, 0, 0, 0, b'a', 0, b'b', 0, 0, 0, 0, 0]);
    }

    #[test]
    fn objects_and_buffers() {
        let mut p = Parcel::new();
        p.handle(7);
        let s = p.buffer(vec![1, 2, 3, 4, 5], None);
        let c = p.buffer(vec![9; 3], Some((s, 0)));
        p.fd_array(1, c, 0);
        assert_eq!((s, c), (1, 2));
        assert_eq!(p.objects, [0, 24, 64, 104]);
        assert_eq!(p.buffers_size(), 8 + 8);
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        assert_eq!(r.binder().unwrap(), Object::Handle(7));
        assert_eq!(r.buffer().unwrap(), &[1, 2, 3, 4, 5]);
        assert_eq!(r.object().unwrap(), Object::Buffer { data: &[9, 9, 9], parent: Some((1, 0)) });
        assert_eq!(r.object().unwrap(), Object::FdArray { num: 1, parent: 2, offset: 0 });
        // A value read where an object is not: refused.
        let mut r = Reader::new(&p.data, &p.objects, ANY);
        r.i32().unwrap();
        assert!(r.object().is_err());
        // A buffer pointing outside the allowed range: refused.
        let mut r = Reader::new(&p.data, &p.objects, (0, 16));
        r.binder().unwrap();
        assert!(r.buffer().is_err());
    }
}
