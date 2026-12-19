//! Set-up mode (D105): this image keeps Lumen's programs on a partition of their own (D103), and the phone does
//! not hold the image the signed ramdisk names (a first start, or the partition was changed). Init makes the
//! partition if it is missing, hands the bridge a writable device of exactly its sectors, and waits until the
//! bridge says an image was written and proven. Init believes nothing of that: it then opens the partition the
//! only way it ever does, through dm-verity with the signed root, and goes back to waiting if that fails.
//!
//! The image comes from `lumen-install` (or `lum setup`) over USB. Attacker stopped: one at the USB port can send
//! what they like; only the named image is ever mounted.

use std::fs;
use std::io::Read;
use std::process::Command;

use crate::{log, storage};

/// Where the bridge says "an image was written and proven" (a pipe only init reads; made here).
pub const DONE: &str = "/dev/lumen-setup-done";
const BRIDGE: &str = "/lumen/lumd";

/// Returns when Lumen's programs are mounted, or at once when this image carries them in the ramdisk, or when
/// set-up cannot be done here (said in the log; the system then starts without its programs and says so too).
pub fn until_programs() {
    let Some(values) = storage::programs_pin() else { return };
    if storage::programs_mounted() {
        return;
    }
    if crate::try_mode() {
        // Nothing on the phone's storage may change in a try (D102).
        return log("set-up: try mode writes nothing: Lumen's programs are not on this phone, the system cannot start");
    }
    let Some(total) = values.built_tree_len().and_then(|t| t.checked_add(values.image_size)) else {
        return log("set-up: the pinned values are not of an image Lumen builds");
    };
    loop {
        let node = match storage::setup_node(total) {
            Ok((node, lines)) => {
                for l in lines {
                    log(&format!("set-up: {l}"));
                }
                node
            }
            Err(e) => return log(&format!("set-up: {e}")),
        };
        let _ = fs::remove_file(DONE);
        if let Err(e) = lsys::make_node(DONE, lsys::S_IFIFO, 0o600, 0, 0) {
            return log(&format!("set-up: {DONE}: {e}"));
        }
        log(&format!("set-up mode (D105): waiting for Lumen's programs image ({} KiB) over USB", total >> 10));
        // A dev image's open bridge is running already and takes the image while this node exists. Any other
        // image has no bridge now: one is started that takes nothing but the image.
        if !cfg!(feature = "dev")
            && let Err(e) = Command::new(BRIDGE).args(["--usb", "--setup", &node]).spawn()
        {
            return log(&format!("set-up: {BRIDGE}: {e}"));
        }
        // Blocks until the bridge opens the pipe and writes; its word is only the moment to look.
        let mut word = [0u8; 1];
        let said = fs::File::open(DONE).and_then(|mut f| f.read(&mut word));
        let _ = fs::remove_file(DONE);
        storage::setup_done();
        if let Err(e) = said {
            return log(&format!("set-up: {DONE}: {e}"));
        }
        match storage::mount_programs() {
            Ok(lines) => lines.iter().for_each(|l| log(&format!("storage: {l}"))),
            Err(e) => log(&format!("storage: {e}")),
        }
        if storage::programs_mounted() {
            return log("set-up: done: Lumen's programs are on this phone and open through dm-verity");
        }
        log("set-up: what was written is not the named image: waiting again");
    }
}
