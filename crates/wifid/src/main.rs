//! Lumen's Wi-Fi service (W1, D76): the chip through the vendor's Wi-Fi HAL and supplicant (asked in Lumen's terms
//! through the `wifihal` edge, D78); DHCP, routes and DNS our own.
//!
//! `wifid serve` is the service init runs ([`service`]). The other commands ask it (root, through the bridge's
//! `lum wifi`): `status`, `scan`, `join <name> [-]` (`-`: the password is the first line of stdin, so it is on no
//! command line), `forget <name>`.
// This daemon reads packets from the network and text from the maker's supplicant: no index, no unwrap.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

use std::io::BufRead;
use std::process::ExitCode;
use std::time::Instant;

use wifiproto::{Net, Status, hex};

mod dhcp;
mod dns;
mod net;
mod saved;
mod service;
mod wpa;

/// A name looked up after a join to prove the connection (any public name).
const PROBE: &str = "example.com";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match a.as_slice() {
        ["serve"] => service::run(),
        ["status"] => status(),
        // What the shell says before the phone sleeps and after it woke (W2); here for trying it by hand.
        // The owner's switch (D131), as the quick panel sends it.
        [what @ ("off" | "on")] => wifiproto::ask(what).map(|_| println!("Wi-Fi {what}")),
        [what @ ("asleep" | "awake")] => wifiproto::ask(what).map(|r| println!("{what}: {}", r.trim())),
        // What happened to the link and the sleep filter (W2), oldest first: seconds since start, sleep counted.
        ["events"] => wifiproto::ask("events").map(|r| print!("{r}")),
        ["scan"] => scan(),
        ["join", name] => join(name, false),
        ["join", name, "-"] => join(name, true),
        ["forget", name] => wifiproto::ask(&format!("forget {}", hex(name.as_bytes()))).map(|_| println!("forgotten")),
        _ => {
            eprintln!(
                "usage: wifid serve | status | scan | join <name> [-] | forget <name> | off | on | asleep | awake | events"
            );
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wifid: {e}");
            ExitCode::FAILURE
        }
    }
}

fn status() -> Result<(), String> {
    let s = Status::parse(&wifiproto::ask("status")?).ok_or("a broken status")?;
    println!("state    {}", s.state.word());
    if !s.network.is_empty() {
        println!("network  {}", String::from_utf8_lossy(&s.network));
    }
    if let Some(d) = s.dbm {
        println!("signal   {d} dBm ({} bars)", s.bars());
    }
    if let Some(a) = &s.address {
        println!("address  {a}");
    }
    Ok(())
}

fn scan() -> Result<(), String> {
    let t = Instant::now();
    let nets: Vec<Net> = wifiproto::ask("scan")?.lines().filter_map(Net::parse).collect();
    println!("scan     {} networks in {} ms", nets.len(), t.elapsed().as_millis());
    for n in &nets {
        let tags = [(n.secure, "password"), (n.saved, "saved")];
        let tags: Vec<&str> = tags.iter().filter(|(on, _)| *on).map(|(_, t)| *t).collect();
        println!("  {:>4} dBm {:>4} MHz  {:<32} {}", n.dbm, n.mhz, String::from_utf8_lossy(&n.name), tags.join(" "));
    }
    Ok(())
}

fn join(name: &str, password_on_stdin: bool) -> Result<(), String> {
    let mut req = format!("join {}", hex(name.as_bytes()));
    if password_on_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).map_err(|e| format!("password: {e}"))?;
        let p = line.trim_end_matches(['\r', '\n']);
        req = format!("{req} {}", hex(p.as_bytes()));
    }
    let t = Instant::now();
    let address = wifiproto::ask(&req)?;
    println!("joined   {name} in {} ms: {}", t.elapsed().as_millis(), address.trim());
    let servers = std::fs::read_to_string(wifiproto::DNS).unwrap_or_default();
    let server = servers.lines().find_map(|l| l.parse().ok()).ok_or("the network gave no DNS server")?;
    let t = Instant::now();
    let found: Vec<String> = dns::resolve(server, PROBE)?.iter().map(ToString::to_string).collect();
    println!("dns      {PROBE} = {} via {server} in {} ms", found.join(" "), t.elapsed().as_millis());
    Ok(())
}

/// The kernel's wireless network interfaces (the ones with a `wireless` or `phy80211` entry).
fn wireless() -> Vec<String> {
    let Ok(dir) = std::fs::read_dir("/sys/class/net") else { return vec![] };
    let mut v: Vec<String> = dir
        .flatten()
        .filter(|e| e.path().join("phy80211").exists() || e.path().join("wireless").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}
