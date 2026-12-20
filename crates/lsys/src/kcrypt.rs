//! The kernel's crypto API (AF_ALG) and key retention service, through raw syscalls.
//!
//! What uses them:
//! - Lumen's self-tests of the disk-encryption layer (D52) compute the ciphertext a layer must produce with these
//!   calls: the kernel's own `xts(aes)` and `ecb(aes)`, not code of ours (D16).
//! - fscrypt's master keys go into a keyring.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

unsafe extern "C" {
    fn syscall(n: i64, ...) -> i64;
}

const ARM: bool = cfg!(target_arch = "aarch64");
const SYS_SOCKET: i64 = if ARM { 198 } else { 41 };
const SYS_BIND: i64 = if ARM { 200 } else { 49 };
const SYS_SETSOCKOPT: i64 = if ARM { 208 } else { 54 };
const SYS_ACCEPT: i64 = if ARM { 202 } else { 43 };
const SYS_SENDMSG: i64 = if ARM { 211 } else { 46 };
const SYS_READ: i64 = if ARM { 63 } else { 0 };
const SYS_ADD_KEY: i64 = if ARM { 217 } else { 248 };
const SYS_KEYCTL: i64 = if ARM { 219 } else { 250 };

const AF_ALG: i64 = 38;
const SOCK_SEQPACKET: i64 = 5;
const SOCK_CLOEXEC: i64 = 0o2000000;
const SOL_ALG: i32 = 279;
const ALG_SET_KEY: i64 = 1;
const ALG_SET_IV: i32 = 2;
const ALG_SET_OP: i32 = 3;
const ALG_OP_ENCRYPT: u32 = 1;

fn ret(r: i64) -> io::Result<i64> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

#[repr(C)]
struct SockaddrAlg {
    family: u16,
    kind: [u8; 14],
    feat: u32,
    mask: u32,
    name: [u8; 64],
}

#[repr(C)]
struct Iovec {
    base: *const u8,
    len: usize,
}

/// The kernel's `struct msghdr` on 64-bit.
#[repr(C)]
struct Msghdr {
    name: *const u8,
    namelen: u32,
    iov: *const Iovec,
    iovlen: usize,
    control: *const u8,
    controllen: usize,
    flags: u32,
}

/// One control message: header (len, level, type) then data, padded to 8 bytes.
fn cmsg(out: &mut Vec<u8>, kind: i32, data: &[u8]) {
    let len = 16 + data.len();
    out.extend_from_slice(&(len as u64).to_ne_bytes());
    out.extend_from_slice(&SOL_ALG.to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(8), 0);
}

/// Encrypts `data` with the kernel's skcipher `alg` (e.g. `xts(aes)`, `ecb(aes)`) under `key`; `iv` empty for none.
pub fn encrypt(alg: &str, key: &[u8], iv: &[u8], data: &[u8]) -> io::Result<Vec<u8>> {
    if alg.len() >= 64 {
        return Err(io::Error::other("algorithm name too long"));
    }
    // SAFETY: plain syscall with integer arguments.
    let tfm = ret(unsafe { syscall(SYS_SOCKET, AF_ALG, SOCK_SEQPACKET | SOCK_CLOEXEC, 0i64) })?;
    // SAFETY: the kernel just gave us this descriptor.
    let tfm = unsafe { OwnedFd::from_raw_fd(tfm as i32) };
    let mut addr = SockaddrAlg { family: AF_ALG as u16, kind: [0; 14], feat: 0, mask: 0, name: [0; 64] };
    addr.kind[..8].copy_from_slice(b"skcipher");
    // Room for the name and its NUL, or it is no algorithm's name.
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "algorithm name too long");
    addr.name.get_mut(..alg.len()).filter(|_| alg.len() < 64).ok_or_else(bad)?.copy_from_slice(alg.as_bytes());
    let size = size_of::<SockaddrAlg>();
    // SAFETY: `addr` is a valid sockaddr_alg of `size` bytes.
    ret(unsafe { syscall(SYS_BIND, tfm.as_raw_fd() as i64, &addr as *const SockaddrAlg, size) })?;
    // SAFETY: the key buffer is valid for its length.
    ret(unsafe {
        syscall(SYS_SETSOCKOPT, tfm.as_raw_fd() as i64, SOL_ALG as i64, ALG_SET_KEY, key.as_ptr(), key.len())
    })?;
    // SAFETY: accept with null address arguments.
    let op = ret(unsafe { syscall(SYS_ACCEPT, tfm.as_raw_fd() as i64, 0usize, 0usize) })?;
    // SAFETY: the kernel just gave us this descriptor.
    let op = unsafe { OwnedFd::from_raw_fd(op as i32) };

    let mut control = Vec::new();
    cmsg(&mut control, ALG_SET_OP, &ALG_OP_ENCRYPT.to_ne_bytes());
    if !iv.is_empty() {
        let mut v = (iv.len() as u32).to_ne_bytes().to_vec();
        v.extend_from_slice(iv);
        cmsg(&mut control, ALG_SET_IV, &v);
    }
    let iov = Iovec { base: data.as_ptr(), len: data.len() };
    let msg = Msghdr {
        name: std::ptr::null(),
        namelen: 0,
        iov: &iov,
        iovlen: 1,
        control: control.as_ptr(),
        controllen: control.len(),
        flags: 0,
    };
    // SAFETY: every pointer in `msg` points into live buffers of the stated lengths.
    let sent = ret(unsafe { syscall(SYS_SENDMSG, op.as_raw_fd() as i64, &msg as *const Msghdr, 0i64) })?;
    if sent as usize != data.len() {
        return Err(io::Error::other("af_alg: short send"));
    }
    let mut out = vec![0u8; data.len()];
    // SAFETY: `out` is writable for its length.
    let n = ret(unsafe { syscall(SYS_READ, op.as_raw_fd() as i64, out.as_mut_ptr(), out.len()) })?;
    if n as usize != out.len() {
        return Err(io::Error::other("af_alg: short read"));
    }
    Ok(out)
}

pub const KEY_SPEC_SESSION_KEYRING: i32 = -3;
const KEYCTL_GET_KEYRING_ID: i64 = 0;
const KEYCTL_SEARCH: i64 = 10;

/// Gives this process a session keyring (created if it has none) that every later child inherits; returns its id.
pub fn session_keyring() -> io::Result<i32> {
    // SAFETY: integer arguments only.
    ret(unsafe { syscall(SYS_KEYCTL, KEYCTL_GET_KEYRING_ID, KEY_SPEC_SESSION_KEYRING as i64, 1i64) }).map(|k| k as i32)
}

fn cstring(s: &str) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(s).map_err(|_| io::Error::other("NUL in a key name"))
}

/// add_key(2): adds (or updates) a key of `kind` named `desc` to `keyring`; returns its id.
pub fn add_key(kind: &str, desc: &str, payload: &[u8], keyring: i32) -> io::Result<i32> {
    let (k, d) = (cstring(kind)?, cstring(desc)?);
    let p = if payload.is_empty() { std::ptr::null() } else { payload.as_ptr() };
    // SAFETY: C strings and a payload buffer valid for their lengths.
    ret(unsafe { syscall(SYS_ADD_KEY, k.as_ptr(), d.as_ptr(), p, payload.len(), keyring as i64) }).map(|k| k as i32)
}

/// keyctl(KEYCTL_SEARCH): the key of `kind` named `desc` reachable from `keyring`.
pub fn search(keyring: i32, kind: &str, desc: &str) -> io::Result<i32> {
    let (k, d) = (cstring(kind)?, cstring(desc)?);
    // SAFETY: C strings valid for the call.
    ret(unsafe { syscall(SYS_KEYCTL, KEYCTL_SEARCH, keyring as i64, k.as_ptr(), d.as_ptr(), 0i64) }).map(|k| k as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_encrypts_the_ieee_xts_vector() {
        // IEEE 1619 XTS-AES-128 vector 1: zero keys, zero tweak, 32 zero bytes.
        let Ok(c) = encrypt("xts(aes)", &[0u8; 32], &[0u8; 16], &[0u8; 32]) else {
            eprintln!("no AF_ALG on this host: skipped");
            return;
        };
        let want = "917cf69ebd68b2ec9b9fe9a3eadda692cd43d2f59598ed858c02c2652fbf922e";
        assert_eq!(c.iter().map(|b| format!("{b:02x}")).collect::<String>(), want);
    }

    #[test]
    fn bad_algorithms_are_errors() {
        assert!(encrypt("no-such-alg(x)", &[0; 16], &[], &[0; 16]).is_err());
        assert!(encrypt(&"x".repeat(80), &[0; 16], &[], &[0; 16]).is_err());
    }
}
