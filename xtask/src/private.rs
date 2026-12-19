//! `check` step: nothing personal goes into the repository (CONTRIBUTING.md). Looks through every tracked text
//! file for the kinds of data that identify a person, a home or a device, which have slipped in before from
//! copied logs: hardware (MAC) addresses, home network addresses, home folders and session links.

use std::path::Path;
use std::process::Command;

/// Made-up hardware addresses tests may use: the locally administered `02:00:00:…` and plain patterns.
const MADE_UP: [&str; 4] = ["02:00:00:", "aa:bb:cc:", "11:22:33:", "00:00:00:"];

/// A hardware address (`xx:xx:xx:xx:xx:xx`) starting at `at`, if there is one.
fn mac_at(line: &str, at: usize) -> Option<&str> {
    let s = line.get(at..at.checked_add(17)?)?;
    let shape = s.bytes().enumerate().all(|(i, b)| if i % 3 == 2 { b == b':' } else { b.is_ascii_hexdigit() });
    let before = at.checked_sub(1).and_then(|i| line.as_bytes().get(i)).copied();
    let after = line.as_bytes().get(at.saturating_add(17)).copied();
    let edge = |b: Option<u8>| !b.is_some_and(|b| b.is_ascii_hexdigit() || b == b':');
    (shape && edge(before) && edge(after)).then_some(s)
}

/// What is wrong with one line, if anything.
pub fn finding(line: &str) -> Option<String> {
    for at in 0..line.len() {
        if let Some(mac) = mac_at(line, at)
            && !MADE_UP.iter().any(|m| mac.to_ascii_lowercase().starts_with(m))
        {
            return Some(format!("a hardware address ({mac}): use a made-up one such as 02:00:00:00:00:01"));
        }
    }
    // A home network: 192.168.<n> with n other than the textbook 0 and 1.
    let home_net = concat!("192", ".168.");
    if let Some(rest) = line.split(home_net).nth(1) {
        let third: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if !matches!(third.as_str(), "" | "0" | "1") {
            return Some(format!("a home network address ({home_net}{third}.…): use {home_net}1.x"));
        }
    }
    let home = concat!("/ho", "me/");
    if let Some(rest) = line.split(home).nth(1)
        && rest.starts_with(|c: char| c.is_ascii_lowercase())
        && !rest.starts_with("user")
    {
        return Some("a home folder path".into());
    }
    if line.contains(concat!("claude.ai/", "code/session")) {
        return Some("a session link".into());
    }
    None
}

/// Every finding in the tracked text files under `root`, as `file:line: what`.
pub fn scan(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git").arg("-C").arg(root).args(["ls-files", "-z"]).output().map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    for file in String::from_utf8_lossy(&out.stdout).split('\0').filter(|f| !f.is_empty()) {
        // Files that are not text (pictures, fonts) and files that are gone from the work tree are passed over.
        let Ok(text) = std::fs::read_to_string(root.join(file)) else { continue };
        for (n, line) in text.lines().enumerate() {
            if let Some(what) = finding(line) {
                found.push(format!("{file}:{}: {what}", n.saturating_add(1)));
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_identifies_and_leaves_made_up_values() {
        let real_mac = ["54", "67", "51", "ff", "20", "f6"].join(":");
        assert!(finding(&format!("Connection to {real_mac} completed")).is_some());
        assert!(finding(&format!("MAC {}", real_mac.to_uppercase())).is_some());
        assert!(finding("let ap = \"02:00:00:00:20:f6\";").is_none());
        assert!(finding("aa:bb:cc:dd:ee:ff\t2437").is_none());
        // Longer runs of pairs are hashes or keys, not addresses.
        assert!(finding(&format!("{real_mac}:00")).is_none());
        assert!(finding("at 12:34:56 the clock said 01:02:03").is_none());

        assert!(finding(&format!("joined, {}178.227/24", concat!("192", ".168."))).is_some());
        assert!(finding(&format!("address {}1.20/24", concat!("192", ".168."))).is_none());
        assert!(finding(&format!("{}alice/project", concat!("/ho", "me/"))).is_some());
        assert!(finding(&format!("{}user/.config", concat!("/ho", "me/"))).is_none());
        assert!(finding(&format!("https://{}_01", concat!("claude.ai/", "code/session"))).is_some());
        assert!(finding("an ordinary line").is_none());
    }
}
