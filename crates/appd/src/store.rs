//! The installed apps (D50 (2), D54 (2)): one line each in `/data/apps/list`, kept across boots. Each line pins
//! the app id to its uid and to its developer's key (sha256 of the key's text). The file is appd's own, but it lives
//! on a partition and is read as foreign bytes all the same; it is replaced whole (written aside, synced, renamed).

use crate::launch::INSTALLED_IDS;
use std::io::{self, Write};
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub uid: u32,
    /// sha256 of the developer key's text (`imgsig::Public::text`).
    pub key: [u8; 32],
}

const HEADER: &str = "lumen-apps 1";
/// Longest list file (800 apps of up to ~230 bytes a line fit well inside).
pub const MAX_LIST: u64 = 512 * 1024;

/// Reads the list; any line that does not read makes the whole file refused (appd then serves nothing rather than
/// guess which app owns which uid).
pub fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err("app list: no `lumen-apps 1` header".into());
    }
    let mut out: Vec<Entry> = Vec::new();
    for (n, l) in lines.enumerate() {
        let bad = || format!("app list line {}: {l:?}", n + 2);
        let w: Vec<&str> = l.split(' ').collect();
        let [kind, id, uid, key] = w.as_slice() else { return Err(bad()) };
        let uid: u32 = uid.parse().map_err(|_| bad())?;
        let key = unhex32(key).ok_or_else(bad)?;
        if *kind != "app" || !lumfile::valid_id(id) || !INSTALLED_IDS.contains(&uid) {
            return Err(bad());
        }
        if out.iter().any(|e| e.id == *id || e.uid == uid) {
            return Err(format!("{}: id or uid listed twice", bad()));
        }
        out.push(Entry { id: id.to_string(), uid, key });
    }
    Ok(out)
}

pub fn text(list: &[Entry]) -> String {
    let mut s = format!("{HEADER}\n");
    for e in list {
        s += &format!("app {} {} {}\n", e.id, e.uid, lumfile::hex(&e.key));
    }
    s
}

/// The lowest installed-app uid nobody has.
pub fn free_uid(list: &[Entry]) -> Option<u32> {
    INSTALLED_IDS.clone().find(|u| list.iter().all(|e| e.uid != *u))
}

/// Reads `path`; a missing file is an empty list.
pub fn load(path: &Path) -> Result<Vec<Entry>, String> {
    use std::io::Read;
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut buf = String::new();
    f.take(MAX_LIST + 1).read_to_string(&mut buf).map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() as u64 > MAX_LIST {
        return Err(format!("{}: longer than {MAX_LIST} bytes", path.display()));
    }
    parse(&buf)
}

/// Replaces `path` whole: written aside, synced, renamed over, the directory synced.
pub fn save(path: &Path, list: &[Entry]) -> io::Result<()> {
    write_whole(path, text(list).as_bytes())
}

pub fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no directory"))?;
    let tmp = path.with_extension("new");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> Vec<Entry> {
        vec![
            Entry { id: "org.lumen.hello".into(), uid: 8101, key: [1; 32] },
            Entry { id: "org.lumen.counter".into(), uid: 8103, key: [2; 32] },
        ]
    }

    #[test]
    fn a_list_reads_back_and_gives_free_uids() {
        let l = two();
        assert_eq!(parse(&text(&l)).unwrap(), l);
        assert_eq!(free_uid(&l), Some(8102));
        assert_eq!(parse(HEADER).unwrap(), vec![]);
        let full: Vec<Entry> = INSTALLED_IDS.map(|u| Entry { id: format!("app.n{u}"), uid: u, key: [0; 32] }).collect();
        assert_eq!(free_uid(&full), None);
    }

    #[test]
    fn broken_lists_are_refused() {
        let good = text(&two());
        for bad in [
            "",
            "lumen-apps 2\n",
            &good.replace("8103", "8100"), // the dev runs' uid
            &good.replace("8103", "8101"), // twice
            &good.replace("org.lumen.counter", "org.lumen.hello"),
            &good.replace("app org", "pkg org"),
            &good.replace("org.lumen.hello", "Org/Hello"),
            &(good.clone() + "app x.y\n"),
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let mut rng = broken::Rng(0xa99d);
        for _ in 0..500 {
            let m = rng.mutate(good.as_bytes());
            let _ = parse(&String::from_utf8_lossy(&m));
        }
    }

    #[test]
    fn a_saved_list_loads() {
        let dir = std::env::temp_dir().join(format!("appd-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("list");
        assert_eq!(load(&p).unwrap(), vec![]);
        save(&p, &two()).unwrap();
        assert_eq!(load(&p).unwrap(), two());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
