//! Who may use the bridge (D55, D62). Developer mode is on for this boot while init's directory [`DEV_DIR`] exists
//! (in /dev, so it never outlives a reboot); hosts approved on the phone are in [`KEYS`] (on /data, behind the PIN).
//! A host that signs this session's challenge with an approved key gets in; an unknown one is put in
//! [`PENDING`] while init's developer screen shows it, for the owner to allow.

use lumproto::auth::{self, DEV_DIR, KEYS, PENDING};
use std::fs;
use std::io::Write;
/// Unknown hosts recorded at once: the screen shows a few, and a host can't fill /dev.
const MAX_PENDING: usize = 8;

/// The answer to a host's AUTH: the fingerprint, or why not.
/// `net`: the session came over a network. The open dev bridge (D42) is open on USB only; on a network it too
/// lets in approved keys alone, without asking for the switch at every start (USB is open there anyway).
pub fn check(payload: &[u8], challenge: &[u8; auth::CHALLENGE], serial: &str, net: bool) -> Result<[u8; 32], String> {
    let fp = auth::verify(payload, challenge, serial).map_err(str::to_string)?;
    let switch_asked = !(crate::OPEN && net);
    if switch_asked && fs::metadata(DEV_DIR).is_err() {
        return Err("developer mode is off: turn it on with the switch on the phone's PIN screen".into());
    }
    let hex = auth::hex(&fp);
    if approved(&fs::read_to_string(KEYS).unwrap_or_default(), &hex) {
        return Ok(fp);
    }
    let shown = auth::show(&fp);
    if fs::metadata(PENDING).is_ok() {
        let n = fs::read_dir(PENDING).map_or(MAX_PENDING, |d| d.count());
        if n < MAX_PENDING {
            let _ = fs::File::create(format!("{PENDING}/{hex}")).and_then(|mut f| f.write_all(b""));
        }
        Err(format!("this computer ({shown}) is not approved yet: tap Allow on the phone, then try again"))
    } else {
        Err(format!(
            "this computer ({shown}) is not approved: approve it on the phone's developer screen (developer \
             mode on the PIN screen at boot)"
        ))
    }
}

/// One fingerprint (64 hex digits) per line.
pub fn approved(list: &str, hex: &str) -> bool {
    list.lines().any(|l| l.trim() == hex)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_whole_lines_approve() {
        let a = "ab".repeat(32);
        assert!(super::approved(&format!("{}\n{a}\n", "cd".repeat(32)), &a));
        assert!(!super::approved(&format!("x{a}\n"), &a));
        assert!(!super::approved("", &a));
    }
}
