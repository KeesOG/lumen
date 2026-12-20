//! USB transport: our own configfs gadget with one FunctionFS function (vendor interface ff/4c/01, two bulk
//! endpoints). Works on any phone whose kernel has USB_CONFIGFS_F_FS and a UDC in /sys/class/udc.
//! A UDC that another gadget (e.g. Android's) is bound to is never taken over.

use crate::{log, session};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::symlink;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

const GADGETS: &str = "/sys/kernel/config/usb_gadget";
const G: &str = "/sys/kernel/config/usb_gadget/lumen";
const FFS: &str = "/dev/lumen-ffs";
const ESHUTDOWN: i32 = 108;
const ENODEV: i32 = 19;

fn put(path: &str, v: &str) -> io::Result<()> {
    fs::write(path, v).map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))
}

fn mounted(target: &str) -> bool {
    fs::read_to_string("/proc/mounts").is_ok_and(|m| m.lines().any(|l| l.split(' ').nth(1) == Some(target)))
}

/// FunctionFS v2 descriptors: full, high and super speed, one interface, bulk OUT (ep1) then bulk IN (ep2).
pub fn descriptors() -> Vec<u8> {
    let (c, s, p) = lumproto::USB_CLASS;
    let intf = [9u8, 4, 0, 0, 2, c, s, p, 1];
    let ep = |addr: u8, mps: u16| [7u8, 5, addr, 2, mps as u8, (mps >> 8) as u8, 0];
    let ss_companion = [6u8, 0x30, 0, 0, 0, 0];
    let mut body = Vec::new();
    for mps in [64u16, 512] {
        body.extend_from_slice(&intf);
        body.extend_from_slice(&ep(0x01, mps));
        body.extend_from_slice(&ep(0x82, mps));
    }
    body.extend_from_slice(&intf);
    body.extend_from_slice(&ep(0x01, 1024));
    body.extend_from_slice(&ss_companion);
    body.extend_from_slice(&ep(0x82, 1024));
    body.extend_from_slice(&ss_companion);
    let mut d = Vec::new();
    for v in [3u32, 0, 1 | 2 | 4, 3, 3, 5] {
        d.extend_from_slice(&v.to_le_bytes()); // magic v2, length (patched), flags FS|HS|SS, counts
    }
    d.extend_from_slice(&body);
    let len = d.len() as u32;
    if let Some(at) = d.get_mut(4..8) {
        at.copy_from_slice(&len.to_le_bytes());
    }
    d
}

pub fn strings() -> Vec<u8> {
    let text = b"Lumen bridge\0";
    let mut d = Vec::new();
    for v in [2u32, (16 + 2 + text.len()) as u32, 1, 1] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    d.extend_from_slice(&0x0409u16.to_le_bytes());
    d.extend_from_slice(text);
    d
}

fn setup_gadget() -> io::Result<(String, File)> {
    if !std::path::Path::new(GADGETS).exists() {
        lsys::mount_fs("configfs", "/sys/kernel/config", "configfs", 0, "")?;
    }
    let udc = fs::read_dir("/sys/class/udc")?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .next()
        .ok_or_else(|| io::Error::other("no USB device controller in /sys/class/udc"))?;
    // Another gadget means another USB stack owns this phone (Android's). Some vendor kernels also oops on a
    // second configfs gadget (Android's uevent patch handles only the first), so never add one beside it.
    if let Some(g) = fs::read_dir(GADGETS)?.flatten().find(|g| g.file_name() != "lumen") {
        return Err(io::Error::other(format!("USB belongs to gadget {:?}: not adding ours", g.file_name())));
    }
    for d in [
        G,
        &format!("{G}/strings/0x409"),
        &format!("{G}/configs/c.1/strings/0x409"),
        &format!("{G}/functions/ffs.lumen"),
    ] {
        fs::create_dir_all(d)?;
    }
    put(&format!("{G}/idVendor"), "0x1d6b")?;
    put(&format!("{G}/idProduct"), "0x0104")?;
    put(&format!("{G}/bcdDevice"), "0x0100")?;
    put(&format!("{G}/bcdUSB"), "0x0200")?;
    put(&format!("{G}/strings/0x409/manufacturer"), "Lumen")?;
    put(&format!("{G}/strings/0x409/product"), "Lumen phone")?;
    put(&format!("{G}/strings/0x409/serialnumber"), &crate::session::serial())?;
    put(&format!("{G}/configs/c.1/strings/0x409/configuration"), "lumen")?;
    put(&format!("{G}/configs/c.1/MaxPower"), "500")?;
    let link = format!("{G}/configs/c.1/ffs.lumen");
    if fs::symlink_metadata(&link).is_err() {
        symlink(format!("{G}/functions/ffs.lumen"), &link)?;
    }
    fs::create_dir_all(FFS)?;
    if !mounted(FFS) {
        lsys::mount_fs("lumen", FFS, "functionfs", 0, "")?;
    }
    let mut ep0 = OpenOptions::new().read(true).write(true).open(format!("{FFS}/ep0"))?;
    ep0.write_all(&descriptors())?;
    ep0.write_all(&strings())?;
    Ok((udc, ep0))
}

/// Whether a host has configured us, and how often it has: the endpoint files of one ENABLE die at the next
/// DISABLE, so a session belongs to the ENABLE it was opened under.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct State {
    enabled: bool,
    enables: u64,
}

impl State {
    fn event(&mut self, on: bool) {
        self.enabled = on;
        if on {
            self.enables += 1;
        }
    }

    /// The ENABLE a new session may be opened under: the link is up, and it is not the ENABLE whose endpoints
    /// were already seen dead. (AUDIT F54: the session's end used to set "not enabled" itself. A host resets the
    /// link right after enumeration, DISABLE then ENABLE; when that ENABLE was recorded before the first
    /// session's read failed, the flag was cleared after it and the bridge waited for an ENABLE that had already
    /// come: deaf until the cable was pulled or the phone restarted.)
    fn session(&self, dead: Option<u64>) -> Option<u64> {
        (self.enabled && Some(self.enables) != dead).then_some(self.enables)
    }
}

#[derive(Default)]
struct Link {
    state: Mutex<State>,
    changed: Condvar,
}

/// Reads FunctionFS events from ep0: tracks whether a host has configured us, and stalls control requests we
/// don't implement.
fn events(mut ep0: File, link: Arc<Link>) {
    let mut ev = [0u8; 12];
    while ep0.read_exact(&mut ev).is_ok() {
        let state = match ev[8] {
            2 => Some(true),      // ENABLE
            1 | 3 => Some(false), // UNBIND, DISABLE
            4 => {
                // SETUP: stall by answering in the wrong direction.
                if ev[0] & 0x80 != 0 {
                    let _ = ep0.read(&mut []);
                } else {
                    let _ = ep0.write(&[]);
                }
                None
            }
            _ => None,
        };
        if let Some(on) = state {
            link.state.lock().unwrap_or_else(|p| p.into_inner()).event(on);
            link.changed.notify_all();
            log(if on { "usb: host connected" } else { "usb: host gone" });
        }
    }
    log("usb: ep0 closed");
}

pub fn serve() -> io::Result<()> {
    let (udc, ep0) = setup_gadget()?;
    let link = Arc::new(Link::default());
    {
        let (ep0, link) = (ep0.try_clone()?, link.clone());
        thread::spawn(move || events(ep0, link));
    }
    put(&format!("{G}/UDC"), &udc)?;
    log(&format!("usb: gadget bound to {udc}"));
    drop(ep0);
    // Hosts reset the device right after enumeration (enable → disable → enable): endpoint files of an earlier
    // enable then fail with ENODEV/ESHUTDOWN, so every session opens them afresh after ENABLE.
    let mut dead = None;
    loop {
        let under = {
            let mut state = link.state.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                match state.session(dead) {
                    Some(enable) => break enable,
                    None => state = link.changed.wait(state).unwrap_or_else(|p| p.into_inner()),
                }
            }
        };
        let out = OpenOptions::new().write(true).open(format!("{FFS}/ep2"))?;
        let inp = File::open(format!("{FFS}/ep1"))?;
        let end = session::run(Box::new(inp), Box::new(out), true, crate::OPEN, None);
        log(&format!("usb: session ended: {end}"));
        // These endpoint files are gone for good; the next session waits for an ENABLE after the one they were
        // opened under (which may already have come).
        if [ESHUTDOWN, ENODEV].iter().any(|c| end.contains(&format!("os error {c})"))) {
            dead = Some(under);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::State;

    #[test]
    fn a_link_reset_right_after_plugging_in_does_not_leave_the_bridge_waiting() {
        let mut s = State::default();
        assert_eq!(s.session(None), None); // no host yet
        s.event(true);
        let first = s.session(None).unwrap();
        // The host resets the link; both events are recorded before the first session notices its files died.
        s.event(false);
        s.event(true);
        // The session ends (ESHUTDOWN): the next one starts at once, under the ENABLE that already came.
        let second = s.session(Some(first)).unwrap();
        assert_ne!(first, second);
        // Files died and no ENABLE since: wait. Then the host comes back.
        assert_eq!(s.session(Some(second)), None);
        s.event(false);
        assert_eq!(s.session(Some(second)), None);
        s.event(true);
        assert!(s.session(Some(second)).is_some());
        // A session that ended for another reason (a broken frame) starts again under the same ENABLE.
        assert_eq!(s.session(None), s.session(Some(second)));
    }

    #[test]
    fn descriptor_sizes() {
        let d = super::descriptors();
        assert_eq!(d.len(), 24 + 2 * (9 + 7 + 7) + (9 + 7 + 6 + 7 + 6));
        assert_eq!(u32::from_le_bytes(d[4..8].try_into().unwrap()) as usize, d.len());
        let s = super::strings();
        assert_eq!(u32::from_le_bytes(s[4..8].try_into().unwrap()) as usize, s.len());
    }
}
