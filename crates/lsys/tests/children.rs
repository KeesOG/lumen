//! `event::Children` installs the process's SIGCHLD handler (one per process), so this test is its own program
//! (`harness = false`), away from the harness's threads and other tests' children.
use lsys::event::{Children, Poller, Ready};
use std::process::Command;
use std::time::Duration;

fn main() {
    // As a child: exit with a code, or print the signal masks this program started with.
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--exit") => std::process::exit(args.get(2).and_then(|c| c.parse().ok()).unwrap_or(0)),
        Some("--status") => {
            let st = std::fs::read_to_string("/proc/self/status").unwrap();
            st.lines().filter(|l| l.starts_with("SigBlk") || l.starts_with("SigCgt")).for_each(|l| println!("{l}"));
            return;
        }
        _ => {}
    }
    let me = std::env::current_exe().unwrap();
    let kids = Children::new().unwrap();
    let mut p = Poller::new().unwrap();
    p.add(&kids, 7).unwrap();
    assert!(kids.reap().is_empty(), "no child yet");
    // Two children: their SIGCHLDs may merge into one, `reap` still gets both.
    let a = Command::new(&me).args(["--exit", "3"]).spawn().unwrap().id() as i32;
    let b = Command::new(&me).args(["--exit", "0"]).spawn().unwrap().id() as i32;
    let mut got = vec![];
    let mut out = vec![];
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while got.len() < 2 {
        assert!(std::time::Instant::now() < deadline, "both children reaped within 5 s: {got:?}");
        // The handler interrupting the wait gives an empty list: go round, as a loop does.
        p.wait(&mut out, Some(Duration::from_secs(5))).unwrap();
        assert!(out.iter().all(|r| *r == Ready { token: 7, hangup: false }), "{out:?}");
        if !out.is_empty() {
            got.extend(kids.reap());
        }
    }
    got.sort();
    let mut want = vec![(a, 3 << 8), (b, 0)];
    want.sort();
    assert_eq!(got, want);
    // Children start with nothing blocked and SIGCHLD at its default (exec resets handlers).
    let st = Command::new(&me).arg("--status").output().unwrap();
    let st = String::from_utf8_lossy(&st.stdout);
    // (Bit 16 = SIGCHLD; std's runtime may catch others itself, such as SIGSEGV for stack overflows.)
    let bits = |l: &str| u64::from_str_radix(l.rsplit('\t').next().unwrap_or("").trim(), 16).unwrap();
    assert!(st.lines().all(|l| bits(l) & (1 << 16) == 0), "{st}");
    assert!(st.lines().any(|l| l.starts_with("SigBlk") && bits(l) == 0), "{st}");
    assert!(Children::new().is_err(), "one per process");
    kids.reap();
    println!("children: ok");
}
