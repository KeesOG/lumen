//! One end of an app's connection: a `SOCK_SEQPACKET` Unix socket, so every frame is one packet and the
//! descriptors sent with it arrive with it (D40). The peer's pid/uid/gid come from the kernel (`SO_PEERCRED`),
//! never from what it says.

use crate::Message;
use crate::msgs::Msg;
use crate::wire::{self, Error, Fds, MAX_FDS, MAX_FRAME};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

unsafe extern "C" {
    fn socketpair(domain: i32, ty: i32, proto: i32, sv: *mut i32) -> i32;
    fn sendmsg(fd: i32, msg: *const MsgHdr, flags: i32) -> isize;
    fn recvmsg(fd: i32, msg: *mut MsgHdr, flags: i32) -> isize;
    fn getsockopt(fd: i32, level: i32, name: i32, val: *mut u8, len: *mut u32) -> i32;
    fn socket(domain: i32, ty: i32, proto: i32) -> i32;
    fn bind(fd: i32, addr: *const SockAddrUn, len: u32) -> i32;
    fn listen(fd: i32, backlog: i32) -> i32;
    fn accept4(fd: i32, addr: *mut u8, len: *mut u32, flags: i32) -> i32;
    fn connect(fd: i32, addr: *const SockAddrUn, len: u32) -> i32;
}

/// `struct sockaddr_un`.
#[repr(C)]
struct SockAddrUn {
    family: u16,
    path: [u8; 108],
}

impl SockAddrUn {
    fn new(path: &str) -> io::Result<SockAddrUn> {
        let mut a = SockAddrUn { family: AF_UNIX as u16, path: [0; 108] };
        let dst = a.path.get_mut(..path.len()).filter(|_| path.len() < 108 && !path.contains('\0'));
        dst.ok_or_else(|| io::Error::other("socket path too long"))?.copy_from_slice(path.as_bytes());
        Ok(a)
    }
}

fn seqpacket() -> io::Result<OwnedFd> {
    // SAFETY: plain integer arguments; a new descriptor is ours.
    let fd = unsafe { socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just installed for us.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A named socket a service accepts connections on (appd's `/dev/lumen/appd`); each client's credentials come
/// from the kernel ([`Conn::peer`]).
#[derive(Debug)]
pub struct Listener {
    fd: OwnedFd,
}

impl Listener {
    /// Binds `path` (an old socket file there is replaced) with permissions `mode`, and listens.
    pub fn bind(path: &str, mode: u32) -> io::Result<Listener> {
        use std::os::unix::fs::PermissionsExt;
        let fd = seqpacket()?;
        let addr = SockAddrUn::new(path)?;
        let _ = std::fs::remove_file(path);
        // SAFETY: `addr` is a valid sockaddr_un of the size given.
        if unsafe { bind(fd.as_raw_fd(), &addr, size_of::<SockAddrUn>() as u32) } != 0 {
            return Err(io::Error::last_os_error());
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        // SAFETY: plain integer arguments.
        if unsafe { listen(fd.as_raw_fd(), 16) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Listener { fd })
    }

    /// The next client (blocks unless none is waiting and the poller said one is).
    pub fn accept(&self) -> io::Result<Conn> {
        // SAFETY: no address wanted (null pointers are allowed); a new descriptor is ours.
        let fd = unsafe { accept4(self.fd.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), SOCK_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: just installed for us.
        Ok(Conn { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }
}

impl AsRawFd for Listener {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

const AF_UNIX: i32 = 1;
const SOCK_SEQPACKET: i32 = 5;
const SOCK_CLOEXEC: i32 = 0o2000000;
const SOL_SOCKET: i32 = 1;
const SO_PEERCRED: i32 = 17;
const SCM_RIGHTS: i32 = 1;
const MSG_DONTWAIT: i32 = 0x40;
const MSG_NOSIGNAL: i32 = 0x4000;
const MSG_TRUNC: i32 = 0x20;
const MSG_CTRUNC: i32 = 0x08;
const MSG_CMSG_CLOEXEC: i32 = 0x4000_0000;

/// `struct iovec`.
#[repr(C)]
struct IoVec {
    base: *mut u8,
    len: usize,
}

/// `struct msghdr` as the 64-bit kernel lays it out (musl's padded fields line up with it on little-endian).
#[repr(C)]
struct MsgHdr {
    name: *mut u8,
    namelen: u32,
    pad0: u32,
    iov: *mut IoVec,
    iovlen: usize,
    control: *mut u8,
    controllen: usize,
    flags: i32,
    pad1: i32,
}

/// `struct cmsghdr` header (data follows, 8-byte aligned).
const CMSG_HDR: usize = 16;
const CMSG_SPACE: usize = CMSG_HDR + MAX_FDS * 4;

/// The peer's credentials as the kernel recorded them when the socket was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// What [`Conn::recv`] got.
#[derive(Debug)]
pub enum Got<M = Msg> {
    Msg(M),
    /// A frame or message this side cannot read (logged by the caller; a known-but-broken one ends the peer).
    Bad(Error),
    /// Nothing waiting (non-blocking).
    Nothing,
    /// The peer closed its end.
    Closed,
}

#[derive(Debug)]
pub struct Conn {
    fd: OwnedFd,
}

impl Conn {
    /// A connected pair (the system keeps one end, the app is handed the other).
    pub fn pair() -> io::Result<(Conn, Conn)> {
        let mut sv = [-1i32; 2];
        // SAFETY: `sv` has room for the two descriptors the call writes.
        if unsafe { socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, sv.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel just installed both descriptors for us; each is owned once.
        Ok(unsafe { (Conn { fd: OwnedFd::from_raw_fd(sv[0]) }, Conn { fd: OwnedFd::from_raw_fd(sv[1]) }) })
    }

    /// A connection to the [`Listener`] at `path`.
    pub fn connect(path: &str) -> io::Result<Conn> {
        let fd = seqpacket()?;
        let addr = SockAddrUn::new(path)?;
        // SAFETY: `addr` is a valid sockaddr_un of the size given.
        if unsafe { connect(fd.as_raw_fd(), &addr, size_of::<SockAddrUn>() as u32) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Conn { fd })
    }

    /// A connection on a descriptor the kernel installed for this process (an app's is handed to it at start).
    pub fn from_fd(fd: OwnedFd) -> Conn {
        Conn { fd }
    }

    pub fn into_fd(self) -> OwnedFd {
        self.fd
    }

    pub fn peer(&self) -> io::Result<Peer> {
        let mut c = [0u8; 12];
        let mut len = 12u32;
        // SAFETY: `c` is the 12-byte `struct ucred` the option writes, `len` says so.
        if unsafe { getsockopt(self.fd.as_raw_fd(), SOL_SOCKET, SO_PEERCRED, c.as_mut_ptr(), &mut len) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let word = |i: usize| c.get(i..).and_then(|w| w.first_chunk::<4>()).map_or(0, |w| u32::from_le_bytes(*w));
        Ok(Peer { pid: word(0) as i32, uid: word(4), gid: word(8) })
    }

    /// A second handle on the same connection (one thread reads, another writes).
    pub fn try_clone(&self) -> io::Result<Conn> {
        Ok(Conn { fd: self.fd.try_clone()? })
    }

    /// Sends, waiting while the peer's queue is full (an app's or a client's own sends: only it waits).
    pub fn send(&self, m: &impl Message) -> io::Result<()> {
        let w = m.encode().map_err(|e| io::Error::other(e.to_string()))?;
        send_raw(self, &w.buf, &w.fds, true)
    }
    /// Sends without ever waiting: `WouldBlock` when the peer's queue (the socket's buffer, the kernel's) is
    /// full, which means the peer has stopped reading. The system's side uses this for everything it tells an
    /// app, so an app that does not read cannot hold the system (AUDIT FL2); it ends that app instead.
    pub fn send_now(&self, m: &impl Message) -> io::Result<()> {
        let w = m.encode().map_err(|e| io::Error::other(e.to_string()))?;
        send_raw(self, &w.buf, &w.fds, false)
    }

    /// The next app-protocol message; `wait`: block until one comes, else return [`Got::Nothing`] at once.
    pub fn recv(&self, wait: bool) -> io::Result<Got> {
        self.recv_as(wait)
    }

    /// [`Conn::recv`] for another protocol's messages (`appd::Msg`).
    pub fn recv_as<M: Message>(&self, wait: bool) -> io::Result<Got<M>> {
        let (packet, fds) = match recv_raw(self, wait) {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(Got::Nothing),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(Got::Closed),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                return Ok(Got::Bad(Error::TooLong(MAX_FRAME + 1)));
            }
            Err(e) => return Err(e),
        };
        Ok(match wire::frame(&packet).and_then(|(id, body)| M::decode(id, body, fds)) {
            Ok(m) => Got::Msg(m),
            Err(e) => Got::Bad(e),
        })
    }
}

/// Sends one packet with `fds` attached (SCM_RIGHTS). `wait`: block while the peer's queue is full, else fail
/// with `WouldBlock`.
pub fn send_raw(c: &Conn, packet: &[u8], fds: &[RawFd], wait: bool) -> io::Result<()> {
    if fds.len() > MAX_FDS {
        return Err(io::Error::other("too many descriptors"));
    }
    let mut iov = IoVec { base: packet.as_ptr().cast_mut(), len: packet.len() };
    let mut control = [0u64; CMSG_SPACE / 8];
    let mut hdr = MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        pad0: 0,
        iov: &mut iov,
        iovlen: 1,
        control: std::ptr::null_mut(),
        controllen: 0,
        flags: 0,
        pad1: 0,
    };
    if !fds.is_empty() {
        let len = CMSG_HDR.saturating_add(fds.len().saturating_mul(4)); // at most MAX_FDS (checked above)
        let bytes = bytemut(&mut control);
        let mut head = Vec::with_capacity(len);
        head.extend_from_slice(&(len as u64).to_le_bytes());
        head.extend_from_slice(&SOL_SOCKET.to_le_bytes());
        head.extend_from_slice(&SCM_RIGHTS.to_le_bytes());
        fds.iter().for_each(|fd| head.extend_from_slice(&fd.to_le_bytes()));
        if let Some(dst) = bytes.get_mut(..len) {
            dst.copy_from_slice(&head);
        }
        hdr.control = bytes.as_mut_ptr();
        hdr.controllen = len.saturating_add(7) & !7;
    }
    // SAFETY: `hdr` points at `iov`, the packet and the control buffer, all alive for the call.
    let n = unsafe { sendmsg(c.fd.as_raw_fd(), &hdr, MSG_NOSIGNAL | if wait { 0 } else { MSG_DONTWAIT }) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n as usize != packet.len() {
        return Err(io::Error::other("short send"));
    }
    Ok(())
}

/// Receives one packet and the descriptors that came with it (each owned, closed if unused). `Ok(None)`: nothing
/// waiting (non-blocking); `UnexpectedEof`: the peer closed; `InvalidData`: a packet or its descriptors were cut.
pub fn recv_raw(c: &Conn, wait: bool) -> io::Result<Option<(Vec<u8>, Fds)>> {
    let mut buf = vec![0u8; MAX_FRAME + 4 + 1];
    let mut iov = IoVec { base: buf.as_mut_ptr(), len: buf.len() };
    let mut control = [0u64; CMSG_SPACE / 8];
    let cbytes = bytemut(&mut control);
    let mut hdr = MsgHdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        pad0: 0,
        iov: &mut iov,
        iovlen: 1,
        control: cbytes.as_mut_ptr(),
        controllen: cbytes.len(),
        flags: 0,
        pad1: 0,
    };
    let flags = MSG_CMSG_CLOEXEC | if wait { 0 } else { MSG_DONTWAIT };
    // SAFETY: `hdr` points at buffers of the lengths it gives, alive for the call.
    let n = unsafe { recvmsg(c.fd.as_raw_fd(), &mut hdr, flags) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::WouldBlock { Ok(None) } else { Err(e) };
    }
    // Descriptors first, so every one the kernel installed is owned (and closed) whatever the packet says.
    let fds = Fds(received_fds(cbytes, hdr.controllen).into_iter().map(Some).collect());
    if n == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    if hdr.flags & (MSG_TRUNC | MSG_CTRUNC) != 0 {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    buf.truncate(n as usize);
    Ok(Some((buf, fds)))
}

impl AsRawFd for Conn {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

fn bytemut(words: &mut [u64]) -> &mut [u8] {
    // SAFETY: u8 has no alignment or validity requirements; the slice covers exactly the words' bytes.
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(words)) }
}

/// The descriptors in SCM_RIGHTS messages of a received control buffer (`len` bytes of it used), each owned.
fn received_fds(control: &[u8], len: usize) -> Vec<OwnedFd> {
    let mut out = Vec::new();
    let control = control.get(..len).unwrap_or(control);
    let mut at = 0usize;
    // The kernel writes this buffer, not the peer; its lengths are still taken with checked sums.
    while let Some(h) = at.checked_add(CMSG_HDR).and_then(|end| control.get(at..end)) {
        let clen = h.get(..8).and_then(|w| w.try_into().ok()).map_or(0, u64::from_le_bytes) as usize;
        let level = h.get(8..12).and_then(|w| w.try_into().ok()).map_or(0, i32::from_le_bytes);
        let kind = h.get(12..16).and_then(|w| w.try_into().ok()).map_or(0, i32::from_le_bytes);
        if clen < CMSG_HDR {
            break;
        }
        if level == SOL_SOCKET && kind == SCM_RIGHTS {
            let range = at.checked_add(CMSG_HDR).zip(at.checked_add(clen));
            let data = range.and_then(|(a, b)| control.get(a..b)).unwrap_or_default();
            for w in data.as_chunks::<4>().0 {
                let fd = i32::from_le_bytes(*w);
                if fd >= 0 {
                    // SAFETY: the kernel installed this descriptor in our table for this message (SCM_RIGHTS).
                    out.push(unsafe { OwnedFd::from_raw_fd(fd) });
                }
            }
        }
        at = match clen.checked_add(7).and_then(|l| at.checked_add(l & !7)) {
            Some(a) => a,
            None => break,
        };
    }
    out
}
