//! Saved networks (W1 piece 5): the ones joined before, joined again on their own. One file on /data (encrypted
//! userdata, A2), the service's alone (0600, its directory 0700). Lines `<name hex> <password hex | ->`.
//!
//! Read back as foreign bytes all the same (a broken line is skipped, the count is bounded).
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use wifiproto::{hex, unhex};

/// More saved networks than anyone keeps; lines past this are not read.
const MAX: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: Vec<u8>,
    /// None: an open network.
    pub password: Option<String>,
    /// The supplicant's id for it, once given to the supplicant (not stored).
    pub id: Option<u32>,
}

pub struct Saved {
    path: PathBuf,
    pub list: Vec<Entry>,
}

impl Saved {
    /// The saved networks at `path`; none when it is missing or unreadable.
    pub fn load(path: &str) -> Saved {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        Saved { path: PathBuf::from(path), list: parse(&text) }
    }

    pub fn get(&self, name: &[u8]) -> Option<&Entry> {
        self.list.iter().find(|e| e.name == name)
    }

    pub fn by_id(&self, id: u32) -> Option<&Entry> {
        self.list.iter().find(|e| e.id == Some(id))
    }

    /// Adds or replaces `name`; returns the replaced entry (its supplicant id is to be removed).
    pub fn put(&mut self, name: &[u8], password: Option<&str>) -> Option<Entry> {
        let old = self.remove(name);
        self.list.push(Entry { name: name.to_vec(), password: password.map(String::from), id: None });
        old
    }

    pub fn remove(&mut self, name: &[u8]) -> Option<Entry> {
        let i = self.list.iter().position(|e| e.name == name)?;
        Some(self.list.remove(i))
    }

    /// Written whole to a new file, flushed, then renamed over the old one: a crash leaves one or the other.
    pub fn store(&self) -> Result<(), String> {
        let tmp = self.path.with_extension("new");
        let err = |e: std::io::Error| format!("{}: {e}", tmp.display());
        let mut f =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(err)?;
        f.write_all(text(&self.list).as_bytes()).map_err(err)?;
        f.sync_all().map_err(err)?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

fn text(list: &[Entry]) -> String {
    list.iter()
        .map(|e| format!("{} {}\n", hex(&e.name), e.password.as_deref().map_or("-".into(), |p| hex(p.as_bytes()))))
        .collect()
}

fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| {
            let (n, p) = l.split_once(' ')?;
            let name = unhex(n).filter(|n| (1..=32).contains(&n.len()))?;
            let password = match p {
                "-" => None,
                p => Some(String::from_utf8(unhex(p)?).ok()?),
            };
            Some(Entry { name, password, id: None })
        })
        .take(MAX)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let list = vec![
            Entry { name: b"home".to_vec(), password: Some("pass word\"1".into()), id: None },
            Entry { name: b"cafe".to_vec(), password: None, id: None },
        ];
        assert_eq!(parse(&text(&list)), list);
    }

    #[test]
    fn broken_lines() {
        let t = "\n686f6d65\nzz -\n -\n686f6d65 zz\n686f6d65 ff\n0000000000000000000000000000000000000000000000000000000000000000ff -\n61 -\n";
        assert_eq!(parse(t), [Entry { name: b"a".to_vec(), password: None, id: None }]);
        let many: String = (0..1000).map(|_| "61 -\n").collect();
        assert_eq!(parse(&many).len(), MAX);
    }

    #[test]
    fn put_replaces() {
        let mut s = Saved { path: PathBuf::new(), list: vec![] };
        assert!(s.put(b"a", None).is_none());
        s.list[0].id = Some(3);
        assert_eq!(s.put(b"a", Some("12345678")).and_then(|e| e.id), Some(3));
        assert_eq!(s.list.len(), 1);
        assert_eq!(s.get(b"a").and_then(|e| e.password.as_deref()), Some("12345678"));
    }
}
