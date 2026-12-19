//! Developer mode (D55, D62, D87): turned on in Settings with the PIN, until the phone restarts (its marker is a
//! directory in /dev). While it is on, computers that sign in over the bridge are named in [`PENDING`] by key
//! fingerprint (the same `lum key` prints); Settings lists them, Allow remembers one in /data (behind the PIN),
//! Forget drops every one.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use lumproto::auth::{KEYS, PENDING};
/// Asking computers listed at once (lumd keeps at most 8 waiting).
const SHOWN: usize = 8;

/// Turns developer mode on for this boot: the marker and the place lumd puts computers that ask.
pub fn switch_on() -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.mode(0o700).recursive(true);
    b.create(PENDING)?;
    b.create("/data/system")
}

/// Approved and asking computers (fingerprints as hex).
#[derive(Debug, PartialEq)]
pub struct State {
    pub approved: Vec<String>,
    pub asking: Vec<String>,
}

fn is_fingerprint(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The approved list from its file's text: well-formed lines only, each once.
pub fn parse_keys(text: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for l in text.lines().map(str::trim).filter(|l| is_fingerprint(l)) {
        if !v.iter().any(|x| x == l) {
            v.push(l.to_string());
        }
    }
    v
}

impl State {
    pub fn read() -> State {
        let approved = parse_keys(&fs::read_to_string(KEYS).unwrap_or_default());
        let mut asking: Vec<String> = fs::read_dir(PENDING)
            .map(|d| d.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
            .unwrap_or_default();
        asking.retain(|n| is_fingerprint(n) && !approved.contains(n));
        asking.sort();
        asking.truncate(SHOWN);
        State { approved, asking }
    }
}

/// Writes the approved list whole (a new file renamed over the old, synced).
fn write_keys(keys: &[String]) -> io::Result<()> {
    let tmp = format!("{KEYS}.tmp");
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    let text: String = keys.iter().map(|k| format!("{k}\n")).collect();
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, KEYS)?;
    fs::File::open("/data/system")?.sync_all()
}

/// Allows a computer that asked (developer mode on, the fingerprint waiting in [`PENDING`]).
pub fn allow_key(hex: &str) -> io::Result<()> {
    let s = State::read();
    if !s.asking.iter().any(|a| a == hex) {
        return Err(io::Error::other("that computer is not asking"));
    }
    let mut keys = s.approved;
    keys.push(hex.to_string());
    write_keys(&keys)?;
    let _ = fs::remove_file(format!("{PENDING}/{hex}"));
    crate::log(&format!("developer: computer {} allowed", show(hex)));
    Ok(())
}

/// Forgets every allowed computer.
pub fn forget_all() -> io::Result<()> {
    write_keys(&[])?;
    crate::log("developer: every computer forgotten");
    Ok(())
}

/// A fingerprint as `lum key` shows it: its first 16 bytes in groups of 4 hex digits, upper case.
pub fn show(hex: &str) -> String {
    let h = hex.get(..32).unwrap_or(hex).to_uppercase();
    h.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fp(c: char) -> String {
        c.to_string().repeat(64)
    }

    #[test]
    fn only_fingerprints_count() {
        let text = format!("{}\n{}\nnot a key\n{}\n {} \n{}x\n", fp('a'), fp('b'), fp('a'), fp('c'), fp('d'));
        assert_eq!(parse_keys(&text), [fp('a'), fp('b'), fp('c')]);
        assert!(!is_fingerprint(&"A".repeat(64)), "lumd writes lower case");
        assert!(!is_fingerprint(&"é".repeat(32)));
        assert_eq!(show(&format!("{}{}", "0123456789abcdef".repeat(2), fp('f').get(..32).unwrap())).len(), 39);
        assert_eq!(show("ab"), "AB");
    }
}
