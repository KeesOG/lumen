//! PC side: finds USB devices by interface class in sysfs and talks bulk to them through usbfs (Linux).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::Arc;

pub struct Device {
    pub bus: u32,
    pub dev: u32,
    pub serial: String,
    pub product: String,
    /// The USB vendor id, as sysfs prints it (four hex digits).
    pub vendor_id: String,
    interface: u32,
    ep_in: u8,
    ep_out: u8,
}

fn attr(dir: &std::path::Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Every connected device with an interface of class `(class, subclass, protocol)`.
pub fn find((c, s, p): (u8, u8, u8)) -> Vec<Device> {
    let want = [format!("{c:02x}"), format!("{s:02x}"), format!("{p:02x}")];
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") else { return out };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((parent, _)) = name.split_once(':') else { continue };
        let i = e.path();
        if [attr(&i, "bInterfaceClass"), attr(&i, "bInterfaceSubClass"), attr(&i, "bInterfaceProtocol")] != want {
            continue;
        }
        let (mut ep_in, mut ep_out) = (0, 0);
        for ep in fs::read_dir(&i).into_iter().flatten().flatten() {
            let n = ep.file_name().to_string_lossy().into_owned();
            if let Some(addr) = n.strip_prefix("ep_").and_then(|a| u8::from_str_radix(a, 16).ok())
                && attr(&ep.path(), "type") == "Bulk"
            {
                if addr & 0x80 != 0 { ep_in = addr } else { ep_out = addr }
            }
        }
        let d = std::path::Path::new("/sys/bus/usb/devices").join(parent);
        out.push(Device {
            bus: attr(&d, "busnum").parse().unwrap_or(0),
            dev: attr(&d, "devnum").parse().unwrap_or(0),
            serial: attr(&d, "serial"),
            product: attr(&d, "product"),
            vendor_id: attr(&d, "idVendor"),
            interface: attr(&i, "bInterfaceNumber").parse().unwrap_or(0),
            ep_in,
            ep_out,
        });
    }
    out
}

const USBDEVFS_BULK: u64 = 0xC018_5502;
const USBDEVFS_CLAIMINTERFACE: u64 = 0x8004_550F;

#[repr(C)]
struct Bulk {
    ep: u32,
    len: u32,
    timeout_ms: u32,
    data: *mut u8,
}

pub struct Pipe {
    f: Arc<File>,
    ep: u8,
    /// How long one transfer may take, in ms; 0 waits for ever.
    pub timeout_ms: u32,
}

impl Pipe {
    fn bulk(&self, buf: *mut u8, len: usize) -> io::Result<usize> {
        let mut b = Bulk { ep: self.ep as u32, len: len as u32, timeout_ms: self.timeout_ms, data: buf };
        // SAFETY: `b` describes a buffer valid for `len` bytes for the duration of the call.
        unsafe { lsys::ioctl_ptr(self.f.as_raw_fd(), USBDEVFS_BULK, &mut b) }.map(|n| n as usize)
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.bulk(buf.as_mut_ptr(), buf.len())
    }
}

impl Write for Pipe {
    /// One write = one bulk transfer (the protocol sends header and payload as separate transfers).
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bulk(buf.as_ptr().cast_mut(), buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn open(d: &Device) -> io::Result<(Pipe, Pipe)> {
    let path = format!("/dev/bus/usb/{:03}/{:03}", d.bus, d.dev);
    let f = OpenOptions::new().read(true).write(true).open(&path).map_err(|e| {
        io::Error::new(e.kind(), format!("{path}: {e} (no access to this USB device: a udev rule for it is missing)"))
    })?;
    let mut iface = d.interface;
    // SAFETY: CLAIMINTERFACE takes a pointer to the interface number.
    unsafe { lsys::ioctl_ptr(f.as_raw_fd(), USBDEVFS_CLAIMINTERFACE, &mut iface) }
        .map_err(|e| io::Error::new(e.kind(), format!("claim interface: {e}")))?;
    // No CLEAR_FEATURE(ENDPOINT_HALT) here (AUDIT U11). It was sent at every open to bring the two sides' data
    // toggles together, and it broke the link instead: a phone that still has a reply queued for a program that
    // was killed loses that transfer in its USB controller when the endpoint is reset under it, and its writer
    // waits on it for ever. Being out of step costs one packet at most; the protocols above (`lum`'s greeting
    // with a nonce, asked again when no answer comes; fastboot's own retry-free commands start from a fresh
    // bootloader) deal with that themselves.
    let f = Arc::new(f);
    Ok((Pipe { f: f.clone(), ep: d.ep_in, timeout_ms: 0 }, Pipe { f, ep: d.ep_out, timeout_ms: 0 }))
}
