//! A Lumen service's line protocol with init (D39, D46), over the stdin/stdout pipes init gives it. To init, one
//! line each: `ready`, `start <name>`, `owner <id> <pid> <uid> <name>` (may that caller register that name?).
//! From init: `owner <id> yes|no`. A question waits for its answer; if init's pipe closes (or the program was not
//! started by init) every question is answered no: a name nobody vouched for is refused (D37).
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

pub struct InitLink {
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, mpsc::Sender<bool>>>,
    closed: AtomicBool,
}

/// One line to init on stdout.
pub fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Whether `name` can be sent as one word: printable ASCII without spaces, at most 512 bytes.
pub fn plain(name: &str) -> bool {
    !name.is_empty() && name.len() <= 512 && name.bytes().all(|b| b.is_ascii_graphic())
}

impl InitLink {
    /// Starts the thread that reads init's answers from stdin.
    pub fn start() -> Arc<InitLink> {
        let link =
            Arc::new(InitLink { next: AtomicU64::new(1), waiting: Mutex::default(), closed: AtomicBool::new(false) });
        let l = link.clone();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                l.answer(&line);
            }
            l.close();
        });
        link
    }

    /// One line from init.
    fn answer(&self, line: &str) {
        let w: Vec<&str> = line.split_whitespace().collect();
        if let ["owner", id, verdict] = w.as_slice()
            && let Ok(id) = id.parse::<u64>()
            && let Some(tx) = self.waiting().remove(&id)
        {
            let _ = tx.send(*verdict == "yes");
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.waiting().clear(); // dropping the senders answers every waiting question no
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, HashMap<u64, mpsc::Sender<bool>>> {
        self.waiting.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Asks init whether the caller `pid` running as `uid` may register `name` (D37, D46), and waits for the
    /// answer. No for a name that cannot be sent as one word.
    pub fn may_register(&self, pid: i32, uid: u32, name: &str) -> bool {
        if !plain(name) {
            return false;
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.waiting().insert(id, tx);
        if self.closed.load(Ordering::SeqCst) {
            self.waiting().remove(&id);
            return false;
        }
        say(&format!("owner {id} {pid} {uid} {name}"));
        rx.recv().unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_reach_their_question_and_a_closed_link_says_no() {
        let l = InitLink { next: AtomicU64::new(1), waiting: Mutex::default(), closed: AtomicBool::new(false) };
        let (tx, rx) = mpsc::channel();
        l.waiting().insert(7, tx);
        for junk in ["owner", "owner x yes", "owner 8 yes", "start a", ""] {
            l.answer(junk);
        }
        assert!(rx.try_recv().is_err(), "nothing for question 7 yet");
        l.answer("owner 7 yes");
        assert_eq!(rx.try_recv(), Ok(true));
        let (tx, rx) = mpsc::channel();
        l.waiting().insert(9, tx);
        l.close();
        assert!(rx.recv().is_err(), "closed: the question is dropped (no)");
        assert!(!l.may_register(1, 2, "a/b"), "after close every question is no");
        assert!(!plain("two words") && !plain("") && plain("android.hardware.foo@1.0::IFoo/default"));
    }
}
