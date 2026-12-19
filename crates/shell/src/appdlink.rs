//! The shell's line to appd, off the frame loop (AUDIT FL2 (c)).
//!
//! appd proves an app's image before it mounts it (D95), which takes as long as the image is big, and it reads
//! the user's files. The shell used to ask and wait inside its frame loop: while appd worked, or if it hung,
//! nothing was drawn and no touch was taken, the lock screen included. Now a question is sent without waiting and
//! the connection is an fd the frame loop watches (FL3): what appd says is read as it comes and handed back as
//! answers. appd answers in the order it was asked (a stop asked after a start stops what was started), so each
//! message belongs to the oldest question still open.

use appproto::appd::{self, Msg as Ad};
use appproto::{Conn, Got};
use std::collections::VecDeque;
use std::os::fd::AsRawFd;

/// What the shell asks appd.
#[derive(Debug)]
pub enum Ask {
    /// The installed apps.
    List,
    /// Start the app `id` for the tile `tile`.
    Start { tile: usize, id: String },
    /// End the app with this pid.
    Stop { pid: i32 },
    /// The user's files, for the picker of running app `app`'s ask `ask` (D64).
    Files { app: u64, ask: u32, why: String },
    /// Hand the file `name` to the app (appd opens and logs it).
    Pick { app: u64, ask: u32, pid: i32, name: String },
}

/// appd's answer to an [`Ask`], with what the shell needs to place it.
#[derive(Debug)]
pub enum Answer {
    Listed(Result<Vec<appd::App>, String>),
    /// The app's pid and the shell's end of its socket.
    Started {
        tile: usize,
        result: Result<(i32, Conn), String>,
    },
    Stopped {
        pid: i32,
        result: Result<(), String>,
    },
    Files {
        app: u64,
        ask: u32,
        why: String,
        result: Result<Vec<(String, u64)>, String>,
    },
    Picked {
        app: u64,
        ask: u32,
        result: Result<appd::Grant, String>,
    },
}

/// A question appd has not answered in full yet, with what came so far.
#[derive(Debug)]
enum Open {
    List(Vec<appd::App>),
    Start { tile: usize },
    Stop { pid: i32 },
    Files { app: u64, ask: u32, why: String, files: Vec<(String, u64)> },
    Pick { app: u64, ask: u32 },
}

impl Open {
    /// The answer when appd is gone or said something that does not fit.
    fn failed(self, e: String) -> Answer {
        match self {
            Open::List(_) => Answer::Listed(Err(e)),
            Open::Start { tile } => Answer::Started { tile, result: Err(e) },
            Open::Stop { pid } => Answer::Stopped { pid, result: Err(e) },
            Open::Files { app, ask, why, .. } => Answer::Files { app, ask, why, result: Err(e) },
            Open::Pick { app, ask } => Answer::Picked { app, ask, result: Err(e) },
        }
    }

    /// Takes appd's next message: the answer when it completes the question, else the question, still open.
    fn take(self, m: Ad) -> Result<Answer, Open> {
        match (self, m) {
            (q, Ad::Refused(r)) => Ok(q.failed(r.why)),
            (Open::List(mut apps), Ad::App(a)) => {
                apps.push(a);
                Err(Open::List(apps))
            }
            (Open::List(apps), Ad::Listed(_)) => Ok(Answer::Listed(Ok(apps))),
            (Open::Start { tile }, Ad::Started(s)) => {
                let result = match s.conn {
                    Some(fd) => Ok((s.pid, Conn::from_fd(fd))),
                    None => Err("appd sent no socket".into()),
                };
                Ok(Answer::Started { tile, result })
            }
            // Any answer but a refusal: the app is ended.
            (Open::Stop { pid }, _) => Ok(Answer::Stopped { pid, result: Ok(()) }),
            (Open::Files { app, ask, why, mut files }, Ad::UserFile(f)) => {
                files.push((f.name, f.size));
                Err(Open::Files { app, ask, why, files })
            }
            (Open::Files { app, ask, why, files }, Ad::Listed(_)) => {
                Ok(Answer::Files { app, ask, why, result: Ok(files) })
            }
            (Open::Pick { app, ask }, Ad::Grant(g)) => Ok(Answer::Picked { app, ask, result: Ok(g) }),
            (q, m) => Ok(q.failed(format!("appd answered {m:?}"))),
        }
    }
}

/// The line to appd: questions out, answers in as they come. Watch its fd, call [`Link::ready`] when it is
/// readable.
pub struct Link {
    conn: Conn,
    open: VecDeque<Open>,
    /// appd closed the line or sent what cannot be read: every question from then on fails at once.
    gone: bool,
}

impl Link {
    pub fn new(conn: Conn) -> Link {
        Link { conn, open: VecDeque::new(), gone: false }
    }

    /// Sends appd a question, never waiting. `Some`: it could not be sent, here is its (failed) answer.
    pub fn ask(&mut self, a: Ask) -> Option<Answer> {
        let (m, open) = match a {
            Ask::List => (Ad::List(appd::List {}), Open::List(vec![])),
            Ask::Start { tile, id } => (Ad::Start(appd::Start { id }), Open::Start { tile }),
            Ask::Stop { pid } => (Ad::Stop(appd::Stop { pid }), Open::Stop { pid }),
            Ask::Files { app, ask, why } => (Ad::Files(appd::Files {}), Open::Files { app, ask, why, files: vec![] }),
            Ask::Pick { app, ask, pid, name } => (Ad::Pick(appd::Pick { pid, name }), Open::Pick { app, ask }),
        };
        if self.gone {
            return Some(open.failed("appd is gone".into()));
        }
        match self.conn.send_now(&m) {
            Ok(()) => {
                self.open.push_back(open);
                None
            }
            Err(e) => Some(open.failed(format!("appd does not take it: {e}"))),
        }
    }

    /// Reads what appd has sent, never waiting: the answers it completes.
    pub fn ready(&mut self) -> Vec<Answer> {
        let mut answers = vec![];
        while !self.gone {
            let m = match self.conn.recv_as::<Ad>(false) {
                Ok(Got::Nothing) => break,
                Ok(Got::Msg(m)) => m,
                other => {
                    self.gone = true;
                    let why = match other {
                        Ok(Got::Closed) => "appd is gone".to_string(),
                        Ok(g) => format!("appd answered {g:?}"),
                        Err(e) => e.to_string(),
                    };
                    answers.extend(self.open.drain(..).map(|q| q.failed(why.clone())));
                    break;
                }
            };
            // A message nobody asked for is dropped.
            let Some(q) = self.open.pop_front() else { continue };
            match q.take(m) {
                Ok(a) => answers.push(a),
                Err(q) => self.open.push_front(q),
            }
        }
        answers
    }

    /// False once appd is gone: the fd is no longer worth watching.
    pub fn alive(&self) -> bool {
        !self.gone
    }

    /// Waits until everything asked so far is answered. Not for the frame loop: the shell's end (a last stop
    /// reaches appd), and a scripted dev run's start.
    pub fn finish(&mut self) -> Vec<Answer> {
        let mut answers = vec![];
        while !self.open.is_empty() && !self.gone {
            let mut p = [lsys::PollFd { fd: self.conn.as_raw_fd(), events: lsys::POLLIN, revents: 0 }];
            match lsys::poll(&mut p, -1) {
                Ok(_) => answers.extend(self.ready()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        answers
    }
}

impl AsRawFd for Link {
    fn as_raw_fd(&self) -> i32 {
        self.conn.as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link to a made-up appd, and its end of the socket.
    fn link() -> (Link, Conn) {
        let (ours, theirs) = Conn::pair().unwrap();
        (Link::new(ours), theirs)
    }

    fn asked(appd: &Conn) -> Ad {
        match appd.recv_as::<Ad>(true).unwrap() {
            Got::Msg(m) => m,
            g => panic!("{g:?}"),
        }
    }

    #[test]
    fn a_slow_appd_holds_no_one_up_and_answers_come_in_order() {
        let (mut link, appd) = link();
        // appd answers nothing yet: every ask returns at once all the same, and so does a read.
        assert!(link.ask(Ask::Start { tile: 3, id: "org.lumen.hello".into() }).is_none());
        assert!(link.ask(Ask::Stop { pid: 41 }).is_none());
        assert!(link.ask(Ask::List).is_none());
        assert!(link.ready().is_empty());

        assert!(matches!(asked(&appd), Ad::Start(s) if s.id == "org.lumen.hello"));
        let (app_end, _shell_end) = Conn::pair().unwrap();
        let fd = app_end.into_fd();
        appd.send(&Ad::Started(appd::Started { id: "org.lumen.hello".into(), pid: 41, conn: Some(fd) })).unwrap();
        assert!(matches!(link.ready().as_slice(), [Answer::Started { tile: 3, result: Ok((41, _)) }]));

        assert!(matches!(asked(&appd), Ad::Stop(s) if s.pid == 41));
        appd.send(&Ad::Refused(appd::Refused { why: "no such app".into() })).unwrap();
        assert!(matches!(asked(&appd), Ad::List(_)));
        // Half a list: the stop's answer is there, the list is not yet.
        appd.send(&Ad::App(appd::App { name: "Hello".into(), ..Default::default() })).unwrap();
        assert!(matches!(link.ready().as_slice(), [Answer::Stopped { pid: 41, result: Err(e) }] if e == "no such app"));
        appd.send(&Ad::App(appd::App { name: "Reader".into(), ..Default::default() })).unwrap();
        appd.send(&Ad::Listed(appd::Listed::default())).unwrap();
        assert!(matches!(link.ready().as_slice(), [Answer::Listed(Ok(a))] if a.len() == 2 && a[1].name == "Reader"));
        assert!(link.finish().is_empty());
    }

    #[test]
    fn files_and_a_pick() {
        let (mut link, appd) = link();
        assert!(link.ask(Ask::Files { app: 7, ask: 2, why: "open a book".into() }).is_none());
        assert!(matches!(asked(&appd), Ad::Files(_)));
        appd.send(&Ad::UserFile(appd::UserFile { name: "a.txt".into(), size: 5 })).unwrap();
        appd.send(&Ad::Listed(appd::Listed::default())).unwrap();
        match link.ready().pop() {
            Some(Answer::Files { app: 7, ask: 2, why, result: Ok(f) }) => {
                assert_eq!((why.as_str(), f), ("open a book", vec![("a.txt".to_string(), 5)]));
            }
            a => panic!("{a:?}"),
        }
        assert!(link.ask(Ask::Pick { app: 7, ask: 2, pid: 9, name: "a.txt".into() }).is_none());
        assert!(matches!(asked(&appd), Ad::Pick(p) if p.pid == 9 && p.name == "a.txt"));
        appd.send(&Ad::Grant(appd::Grant { file: None, name: "a.txt".into() })).unwrap();
        // `finish` is the waiting form of `ready`.
        assert!(
            matches!(link.finish().as_slice(), [Answer::Picked { app: 7, ask: 2, result: Ok(g) }] if g.name == "a.txt")
        );
    }

    #[test]
    fn an_appd_that_goes_away_is_an_error_not_a_wait() {
        let (mut link, appd) = link();
        assert!(link.ask(Ask::Start { tile: 0, id: "x".into() }).is_none());
        drop(appd);
        assert!(matches!(link.ready().as_slice(), [Answer::Started { tile: 0, result: Err(_) }]));
        assert!(!link.alive());
        // And from then on at once.
        assert!(matches!(link.ask(Ask::Stop { pid: 1 }), Some(Answer::Stopped { pid: 1, result: Err(_) })));
        assert!(link.finish().is_empty());
    }

    #[test]
    fn an_answer_that_does_not_fit_fails_its_question_only() {
        let (mut link, appd) = link();
        assert!(link.ask(Ask::Start { tile: 1, id: "x".into() }).is_none());
        assert!(link.ask(Ask::List).is_none());
        appd.send(&Ad::Listed(appd::Listed::default())).unwrap();
        appd.send(&Ad::Listed(appd::Listed::default())).unwrap();
        let got = link.ready();
        assert!(
            matches!(got.as_slice(), [Answer::Started { tile: 1, result: Err(_) }, Answer::Listed(Ok(a))] if a.is_empty())
        );
    }
}
