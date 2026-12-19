//! The PC's side of a connection to a Lumen phone's bridge (`lumd`, docs/LUMBRIDGE.md): find the phone on USB
//! (or a TCP address), greet it, open streams. Shared by `lum` and `lumen-install`. Signing in with a computer's
//! key (D62) is `lum`'s; set-up mode (D105) needs none.

use lumproto::{Frame, Kind, parse_exit, read_frame, read_frame_packets, request, write_frame};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::thread;

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

/// A greeted connection. `hello` is what the phone said about itself.
pub struct Conn {
    r: Box<dyn Read + Send>,
    packets: bool,
    next_id: u32,
    w: Out,
    pub hello: String,
}

/// Connects to the first Lumen phone on USB, or to `tcp` (HOST:PORT), and greets it.
pub fn open(tcp: Option<&str>) -> Result<Conn, String> {
    let packets = tcp.is_none();
    let (r, w): (Box<dyn Read + Send>, Box<dyn Write + Send>) = match tcp {
        Some(addr) => {
            let s = TcpStream::connect(addr).map_err(|e| format!("{addr}: {e}"))?;
            let _ = s.set_nodelay(true);
            (Box::new(s.try_clone().map_err(|e| e.to_string())?), Box::new(s))
        }
        None => {
            let dev =
                usbhost::find(lumproto::USB_CLASS).into_iter().next().ok_or("no Lumen phone on USB (lum devices)")?;
            let (mut r, mut w) = usbhost::open(&dev).map_err(|e| e.to_string())?;
            // The greeting alone has a time limit: a transfer lost to a program killed before us is asked again.
            (r.timeout_ms, w.timeout_ms) = (GREET_WAIT_MS, GREET_WAIT_MS);
            let hello = greet(&mut r, &mut w, true, GREET_TRIES)?;
            (r.timeout_ms, w.timeout_ms) = (0, 0);
            return Ok(Conn::new(Box::new(r), Box::new(w), packets, hello));
        }
    };
    let (mut r, mut w) = (r, w);
    let hello = greet(&mut r, &mut w, packets, 1)?;
    Ok(Conn::new(r, w, packets, hello))
}

/// How long one try of the greeting waits for the phone, and how often it is tried, on USB.
const GREET_WAIT_MS: u32 = 1500;
const GREET_TRIES: u32 = 4;

/// Says HELLO and returns the phone's answer to it. Frames left over from an earlier program come first and are
/// skipped; the phone's HELLO carries our nonce back, so an answer to someone else's greeting (or to our own
/// earlier try) is not taken for ours. A try that gets no answer in time is made again with a new nonce: after a
/// killed program one transfer in either direction can be lost (AUDIT U11).
fn greet(mut r: &mut dyn Read, mut w: &mut dyn Write, packets: bool, tries: u32) -> Result<String, String> {
    let timed_out = |e: &io::Error| matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock);
    let mut last = String::from("no answer");
    for _ in 0..tries {
        let mut nonce = [0u8; lumproto::NONCE];
        lsys::random(&mut nonce).map_err(|e| format!("random: {e}"))?;
        let want = lumproto::auth::hex(&nonce);
        match write_frame(&mut w, Kind::Hello, 0, &lumproto::host_hello(&nonce)) {
            Ok(()) => {}
            // The phone is not reading yet (it is still writing to the program before us): read, then ask again.
            Err(e) if timed_out(&e) => last = format!("the phone did not take the greeting: {e}"),
            Err(e) => return Err(format!("hello: {e}")),
        }
        let started = std::time::Instant::now();
        // Left-over frames are read away for as long as they keep coming, within a few waits.
        while started.elapsed() < std::time::Duration::from_millis(u64::from(GREET_WAIT_MS) * 4) {
            let f = match if packets { read_frame_packets(&mut r) } else { read_frame(&mut r) } {
                Ok(f) => f,
                Err(e) if timed_out(&e) => {
                    last = format!("no answer to the greeting within {GREET_WAIT_MS} ms");
                    break;
                }
                Err(e) => return Err(format!("hello: {e}")),
            };
            if f.kind != Kind::Hello {
                continue;
            }
            let hello = String::from_utf8_lossy(&f.payload).into_owned();
            // An lumd from before the nonce sends none back: its first HELLO is taken, as it always was.
            match lumproto::auth::field(&hello, "nonce") {
                Some(n) if n != want => continue,
                _ => return Ok(hello),
            }
        }
    }
    Err(format!("hello: {last} ({tries} tries)"))
}

impl Conn {
    fn new(r: Box<dyn Read + Send>, w: Box<dyn Write + Send>, packets: bool, hello: String) -> Conn {
        Conn { r, packets, next_id: 1, w: Arc::new(Mutex::new(w)), hello }
    }

    pub fn send(&self, kind: Kind, stream: u32, payload: &[u8]) -> io::Result<()> {
        send(&self.w, kind, stream, payload)
    }

    pub fn read(&mut self) -> io::Result<Frame> {
        if self.packets { read_frame_packets(&mut self.r) } else { read_frame(&mut self.r) }
    }
}

fn send(w: &Out, kind: Kind, stream: u32, payload: &[u8]) -> io::Result<()> {
    write_frame(&mut *w.lock().unwrap_or_else(|p| p.into_inner()), kind, stream, payload)
}

/// Opens a stream, feeds `input` (then EOF) from a thread, routes DATA to `sink`, ERR and the exit message to
/// `err`; returns the exit status.
pub fn try_call(
    c: &mut Conn,
    words: &[&str],
    input: Option<Box<dyn Read + Send>>,
    sink: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    // A fresh stream id per call: a late EOF of an earlier call can't reach this one.
    let id = c.next_id;
    c.next_id += 1;
    send(&c.w, Kind::Open, id, &request(words)).map_err(|e| e.to_string())?;
    let w = c.w.clone();
    thread::spawn(move || {
        if let Some(mut input) = input {
            let mut buf = vec![0u8; lumproto::CHUNK];
            loop {
                match input.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if send(&w, Kind::Data, id, &buf[..n]).is_err() {
                            return;
                        }
                    }
                }
            }
        }
        let _ = send(&w, Kind::Eof, id, &[]);
    });
    loop {
        let f = c.read().map_err(|e| format!("connection lost: {e}"))?;
        if f.stream != id {
            continue;
        }
        match f.kind {
            Kind::Data => sink.write_all(&f.payload).map_err(|e| e.to_string())?,
            Kind::Err => {
                let _ = err.write_all(&f.payload);
            }
            Kind::Exit => {
                let _ = sink.flush();
                let (status, msg) = parse_exit(&f.payload);
                if !msg.is_empty() {
                    let _ = writeln!(err, "lum: {msg}");
                }
                return Ok(status);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod greet_tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// A phone played from a script: what it does when a HELLO arrives, and the bytes it has ready to be read.
    #[derive(Default)]
    struct Phone {
        ready: VecDeque<u8>,
        hellos: Vec<String>,
        /// For each HELLO in turn: answer it (with or without the nonce, or with a wrong one) or stay silent.
        script: VecDeque<Answer>,
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Answer {
        Echo,
        NoNonce,
        Silent,
        WrongThenEcho,
    }
    #[derive(Clone)]
    struct End(Rc<RefCell<Phone>>);
    impl End {
        fn put(&self, kind: Kind, payload: &[u8]) {
            let mut b = vec![];
            write_frame(&mut b, kind, 0, payload).unwrap();
            self.0.borrow_mut().ready.extend(b);
        }
    }
    impl Write for End {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            // Header and payload come as two writes; the payload of a HELLO is the text.
            if let Ok(text) = std::str::from_utf8(b)
                && text.starts_with("proto=")
            {
                let nonce = lumproto::auth::field(text, "nonce").unwrap_or_default().to_string();
                let answer = {
                    let mut p = self.0.borrow_mut();
                    p.hellos.push(nonce.clone());
                    p.script.pop_front().unwrap_or(Answer::Silent)
                };
                match answer {
                    Answer::Echo => self.put(Kind::Hello, format!("proto=1\nnonce={nonce}\n").as_bytes()),
                    Answer::NoNonce => self.put(Kind::Hello, b"proto=1\nlumd=old\n"),
                    Answer::WrongThenEcho => {
                        self.put(Kind::Hello, b"proto=1\nnonce=00000000000000ff\nfor=another\n");
                        self.put(Kind::Hello, format!("proto=1\nnonce={nonce}\n").as_bytes());
                    }
                    Answer::Silent => {}
                }
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Read for End {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let mut p = self.0.borrow_mut();
            if p.ready.is_empty() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let n = b.len().min(p.ready.len());
            for (slot, byte) in b.iter_mut().zip(p.ready.drain(..n)) {
                *slot = byte;
            }
            Ok(n)
        }
    }

    fn phone(script: &[Answer]) -> End {
        End(Rc::new(RefCell::new(Phone { script: script.iter().copied().collect(), ..Default::default() })))
    }

    #[test]
    fn the_answer_to_our_own_greeting_is_the_one_taken() {
        // Left-overs of a killed program come first: stream data, and a HELLO that answered someone else.
        let p = phone(&[Answer::WrongThenEcho]);
        p.put(Kind::Data, b"output of a program that is gone");
        let hello = greet(&mut p.clone(), &mut p.clone(), false, 4).unwrap();
        let sent = p.0.borrow().hellos.clone();
        assert_eq!(lumproto::auth::field(&hello, "nonce"), Some(sent[0].as_str()));
        assert_eq!((sent.len(), sent[0].len()), (1, 16));
    }

    #[test]
    fn a_greeting_that_gets_no_answer_is_made_again_with_a_new_nonce() {
        let p = phone(&[Answer::Silent, Answer::Silent, Answer::Echo]);
        let hello = greet(&mut p.clone(), &mut p.clone(), false, 4).unwrap();
        let sent = p.0.borrow().hellos.clone();
        assert_eq!(sent.len(), 3);
        assert!(sent[0] != sent[1] && sent[1] != sent[2]);
        assert_eq!(lumproto::auth::field(&hello, "nonce"), Some(sent[2].as_str()));
        // A phone that never answers: an error after the tries, not a wait for ever.
        let dead = phone(&[]);
        let err = greet(&mut dead.clone(), &mut dead.clone(), false, 3).unwrap_err();
        assert!(err.contains("3 tries"), "{err}");
        assert_eq!(dead.0.borrow().hellos.len(), 3);
    }

    #[test]
    fn an_lumd_from_before_the_nonce_is_still_understood() {
        let p = phone(&[Answer::NoNonce]);
        assert!(greet(&mut p.clone(), &mut p.clone(), false, 4).unwrap().contains("lumd=old"));
    }
}
