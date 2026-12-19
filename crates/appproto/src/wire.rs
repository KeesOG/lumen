//! The wire format under the generated messages. A frame is `u32 length` (of what follows), `u16 message id`, then
//! fields: `u16 number`, `u8 type`, value. Little-endian. Fixed-size values are their bytes; `string`, `bytes` and
//! lists are a `u32` count then the items; `fd` is a `u32` index into the descriptors that came with the frame.
//! Everything read here comes from another process (foreign bytes): every read is checked, nothing panics, and
//! nothing is allocated before its size is checked against the bytes that are there.

use std::os::fd::OwnedFd;

/// The largest frame either side sends or accepts (bytes after the length word).
pub const MAX_FRAME: usize = 64 * 1024;
/// The most descriptors one frame carries.
pub const MAX_FDS: usize = 8;

/// Type codes on the wire.
pub mod ty {
    pub const U8: u8 = 1;
    pub const U16: u8 = 2;
    pub const U32: u8 = 3;
    pub const U64: u8 = 4;
    pub const I32: u8 = 5;
    pub const F32: u8 = 6;
    pub const BOOL: u8 = 7;
    pub const STRING: u8 = 8;
    pub const BYTES: u8 = 9;
    pub const FD: u8 = 10;
    pub const LIST_U32: u8 = 11;
    pub const LIST_F32: u8 = 12;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The bytes end inside a value.
    Short,
    /// A field of a known number came with another type.
    Type {
        field: u16,
        got: u8,
    },
    /// A type code this reader does not know (it cannot be skipped).
    UnknownType(u8),
    BadUtf8,
    /// An `fd` field names a descriptor that did not come with the frame, or one already taken.
    NoFd(u32),
    /// A frame longer than [`MAX_FRAME`].
    TooLong(usize),
    /// A message id this reader does not know (the frame is skipped).
    UnknownMessage(u16),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Reads a frame's fields. Every `get` checks the bytes are there.
pub struct Reader<'a> {
    b: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b }
    }

    pub fn is_empty(&self) -> bool {
        self.b.is_empty()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (a, rest) = self.b.split_at_checked(n).ok_or(Error::Short)?;
        self.b = rest;
        Ok(a)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        self.take(N)?.try_into().map_err(|_| Error::Short)
    }

    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(u8::from_le_bytes(self.array()?))
    }
    pub fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    pub fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub fn i32(&mut self) -> Result<i32, Error> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    pub fn f32(&mut self) -> Result<f32, Error> {
        Ok(f32::from_le_bytes(self.array()?))
    }
    pub fn bool(&mut self) -> Result<bool, Error> {
        Ok(self.u8()? != 0)
    }

    /// `count` items of `size` bytes: checked against what is left before anything is allocated.
    fn counted(&mut self, size: usize) -> Result<&'a [u8], Error> {
        let n = usize::try_from(self.u32()?).map_err(|_| Error::Short)?;
        self.take(n.checked_mul(size).ok_or(Error::Short)?)
    }

    pub fn bytes(&mut self) -> Result<Vec<u8>, Error> {
        Ok(self.counted(1)?.to_vec())
    }
    pub fn string(&mut self) -> Result<String, Error> {
        String::from_utf8(self.bytes()?).map_err(|_| Error::BadUtf8)
    }
    pub fn list_u32(&mut self) -> Result<Vec<u32>, Error> {
        Ok(self.counted(4)?.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect())
    }
    pub fn list_f32(&mut self) -> Result<Vec<f32>, Error> {
        Ok(self.counted(4)?.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
    }
    pub fn fd(&mut self, fds: &mut Fds) -> Result<Option<OwnedFd>, Error> {
        let i = self.u32()?;
        fds.take(i).map(Some)
    }

    /// Steps over a value of type `t` (a field this reader does not know).
    pub fn skip(&mut self, t: u8) -> Result<(), Error> {
        match t {
            ty::U8 | ty::BOOL => self.take(1).map(drop),
            ty::U16 => self.take(2).map(drop),
            ty::U32 | ty::I32 | ty::F32 | ty::FD => self.take(4).map(drop),
            ty::U64 => self.take(8).map(drop),
            ty::STRING | ty::BYTES => self.counted(1).map(drop),
            ty::LIST_U32 | ty::LIST_F32 => self.counted(4).map(drop),
            t => Err(Error::UnknownType(t)),
        }
    }
}

/// The descriptors that came with one frame; a field takes each at most once. Those left are closed on drop.
#[derive(Default, Debug)]
pub struct Fds(pub Vec<Option<OwnedFd>>);

impl Fds {
    fn take(&mut self, i: u32) -> Result<OwnedFd, Error> {
        let slot = usize::try_from(i).ok().and_then(|i| self.0.get_mut(i)).ok_or(Error::NoFd(i))?;
        slot.take().ok_or(Error::NoFd(i))
    }
}

/// Builds one frame.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
    pub fds: Vec<std::os::fd::RawFd>,
}

impl Writer {
    /// Starts a frame for message `id`; [`Writer::finish`] fills in its length.
    pub fn begin(id: u16) -> Writer {
        let mut w = Writer::default();
        w.buf.extend_from_slice(&[0; 4]);
        w.buf.extend_from_slice(&id.to_le_bytes());
        w
    }

    fn head(&mut self, n: u16, t: u8) {
        self.buf.extend_from_slice(&n.to_le_bytes());
        self.buf.push(t);
    }
    pub fn u8(&mut self, n: u16, v: u8) {
        self.head(n, ty::U8);
        self.buf.push(v);
    }
    pub fn u16(&mut self, n: u16, v: u16) {
        self.head(n, ty::U16);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, n: u16, v: u32) {
        self.head(n, ty::U32);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, n: u16, v: u64) {
        self.head(n, ty::U64);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i32(&mut self, n: u16, v: i32) {
        self.head(n, ty::I32);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn f32(&mut self, n: u16, v: f32) {
        self.head(n, ty::F32);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bool(&mut self, n: u16, v: bool) {
        self.head(n, ty::BOOL);
        self.buf.push(u8::from(v));
    }
    fn count(&mut self, c: usize) {
        self.buf.extend_from_slice(&u32::try_from(c).unwrap_or(u32::MAX).to_le_bytes());
    }
    pub fn bytes(&mut self, n: u16, v: &[u8]) {
        self.head(n, ty::BYTES);
        self.count(v.len());
        self.buf.extend_from_slice(v);
    }
    pub fn string(&mut self, n: u16, v: &str) {
        self.head(n, ty::STRING);
        self.count(v.len());
        self.buf.extend_from_slice(v.as_bytes());
    }
    pub fn list_u32(&mut self, n: u16, v: &[u32]) {
        self.head(n, ty::LIST_U32);
        self.count(v.len());
        v.iter().for_each(|x| self.buf.extend_from_slice(&x.to_le_bytes()));
    }
    pub fn list_f32(&mut self, n: u16, v: &[f32]) {
        self.head(n, ty::LIST_F32);
        self.count(v.len());
        v.iter().for_each(|x| self.buf.extend_from_slice(&x.to_le_bytes()));
    }
    pub fn fd(&mut self, n: u16, v: &Option<OwnedFd>) {
        use std::os::fd::AsRawFd;
        if let Some(fd) = v {
            self.head(n, ty::FD);
            let i = self.fds.len();
            self.fds.push(fd.as_raw_fd());
            self.buf.extend_from_slice(&u32::try_from(i).unwrap_or(u32::MAX).to_le_bytes());
        }
    }

    /// The frame, or an error when it is longer than [`MAX_FRAME`] or carries more than [`MAX_FDS`] descriptors.
    pub fn finish(mut self) -> Result<Writer, Error> {
        let len = self.buf.len().saturating_sub(4);
        if len > MAX_FRAME || self.fds.len() > MAX_FDS {
            return Err(Error::TooLong(len));
        }
        let word = u32::try_from(len).map_err(|_| Error::TooLong(len))?.to_le_bytes();
        if let Some(head) = self.buf.get_mut(..4) {
            head.copy_from_slice(&word);
        }
        Ok(self)
    }
}

/// One packet as a frame: (message id, body). Its length word must say exactly the bytes that came.
pub fn frame(packet: &[u8]) -> Result<(u16, &[u8]), Error> {
    let mut r = Reader::new(packet);
    let len = usize::try_from(r.u32()?).map_err(|_| Error::Short)?;
    if len > MAX_FRAME {
        return Err(Error::TooLong(len));
    }
    if len != packet.len().saturating_sub(4) {
        return Err(Error::Short);
    }
    let id = r.u16()?;
    Ok((id, r.b))
}
