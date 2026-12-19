//! The app's own data folder (D64): handed to the app at start as descriptor [`DATA_FD`], inside its own root (so
//! `..` from it leads nowhere). Files are named plainly (no `/`, not `.` or `..`) and written whole: a write goes to
//! a hidden file, is synced, then renamed over the old one, so a crash leaves the old file or the new, never half.

use std::ffi::{CString, c_char};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd};

/// The descriptor of the app's own data folder (as `appd::launch::DATA_FD`).
pub const DATA_FD: i32 = 4;
/// The longest file name.
pub const MAX_NAME: usize = 128;

unsafe extern "C" {
    fn openat(dir: i32, path: *const c_char, flags: i32, ...) -> i32;
    fn renameat(old_dir: i32, old: *const c_char, new_dir: i32, new: *const c_char) -> i32;
    fn fsync(fd: i32) -> i32;
}

const O_WRONLY: i32 = 1;
const O_CREAT: i32 = 0o100;
const O_TRUNC: i32 = 0o1000;
const O_NOFOLLOW: i32 = if cfg!(target_arch = "aarch64") { 0o100000 } else { 0o400000 };
const O_CLOEXEC: i32 = 0o2000000;

/// The data folder, when the system handed this app one (a directory at [`DATA_FD`]).
pub fn dir() -> Option<BorrowedFd<'static>> {
    // SAFETY: only looked at: fstat through a File that is never dropped (ManuallyDrop), so 4 stays open and ours.
    let f = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(DATA_FD) });
    let is_dir = f.metadata().is_ok_and(|m| m.is_dir());
    // SAFETY: 4 is open (fstat just succeeded) and stays open for the process: the system handed it, nobody closes it.
    is_dir.then(|| unsafe { BorrowedFd::borrow_raw(DATA_FD) })
}

fn name(n: &str) -> io::Result<CString> {
    let bad = n.is_empty() || n.len() > MAX_NAME || n == "." || n == ".." || n.starts_with(".lumen-");
    if bad || n.bytes().any(|b| b == b'/' || b == 0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a plain file name"));
    }
    CString::new(n).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in the name"))
}

fn open(dir: BorrowedFd, n: &CString, flags: i32) -> io::Result<File> {
    // SAFETY: openat on a live directory descriptor with a NUL-terminated name; the result is installed for us.
    let fd = unsafe { openat(dir.as_raw_fd(), n.as_ptr(), flags | O_NOFOLLOW | O_CLOEXEC, 0o600) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just installed for us.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Reads file `n` of `dir`, at most `max` bytes: `None` when there is no such file.
pub fn read_in(dir: BorrowedFd, n: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
    let f = match open(dir, &name(n)?, 0) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut out = vec![];
    f.take(max as u64 + 1).read_to_end(&mut out)?;
    if out.len() > max {
        return Err(io::Error::other(format!("{n} is over {max} bytes")));
    }
    Ok(Some(out))
}

/// Replaces file `n` of `dir` with `bytes`, whole (see the module).
pub fn write_in(dir: BorrowedFd, n: &str, bytes: &[u8]) -> io::Result<()> {
    let final_name = name(n)?;
    let tmp = CString::new(format!(".lumen-{n}")).map_err(|_| io::Error::other("NUL"))?;
    let mut f = open(dir, &tmp, O_WRONLY | O_CREAT | O_TRUNC)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    // SAFETY: both names NUL-terminated, the descriptor live.
    if unsafe { renameat(dir.as_raw_fd(), tmp.as_ptr(), dir.as_raw_fd(), final_name.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fsync on the live directory descriptor (makes the rename itself last).
    if unsafe { fsync(dir.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn no_folder() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "this app has no data folder (only installed apps have one)")
}

/// [`read_in`] the app's own folder.
pub fn read(n: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
    read_in(dir().ok_or_else(no_folder)?, n, max)
}

/// [`write_in`] the app's own folder.
pub fn write(n: &str, bytes: &[u8]) -> io::Result<()> {
    write_in(dir().ok_or_else(no_folder)?, n, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn whole_writes_plain_names_and_limits() {
        let base = std::env::temp_dir().join(format!("lumenc-data-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let d = File::open(&base).unwrap();
        let dir = d.as_fd();
        assert_eq!(read_in(dir, "count", 16).unwrap(), None);
        write_in(dir, "count", b"7").unwrap();
        write_in(dir, "count", b"12").unwrap();
        assert_eq!(read_in(dir, "count", 16).unwrap().as_deref(), Some(&b"12"[..]));
        assert!(!base.join(".lumen-count").exists(), "no half file left");
        assert!(read_in(dir, "count", 1).is_err(), "over the limit");
        for bad in ["", ".", "..", "../x", "a/b", ".lumen-x", "a\0b", &"n".repeat(MAX_NAME + 1)] {
            assert!(write_in(dir, bad, b"x").is_err(), "{bad:?}");
            assert!(read_in(dir, bad, 9).is_err(), "{bad:?}");
        }
        // A link planted in the folder is not followed.
        std::os::unix::fs::symlink("/etc/hostname", base.join("link")).unwrap();
        assert!(read_in(dir, "link", 4096).is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
