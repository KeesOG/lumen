//! A question to a local service whose answer is read as it comes: one line out over a Unix socket, the reply
//! until the service closes its end. For a program with an event loop (AUDIT FL3): the socket is an fd to watch,
//! so nothing waits for the service, and a service that never answers holds up nobody.

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

pub struct Question {
    s: UnixStream,
    reply: Vec<u8>,
    max: usize,
}

impl Question {
    /// Connects to `path` and sends `line` whole. A local service takes both at once; neither waits for it to
    /// work on the answer. The reply is cut at `max` bytes.
    pub fn ask(path: &str, line: &[u8], max: usize) -> io::Result<Question> {
        let mut s = UnixStream::connect(path)?;
        s.write_all(line)?;
        s.shutdown(std::net::Shutdown::Write)?;
        s.set_nonblocking(true)?;
        Ok(Question { s, reply: Vec::new(), max })
    }

    /// Reads what has come, never waiting. `Some(reply)` once the service has closed its end (or `max` bytes are
    /// there): the question is over. `None`: more is to come, watch the fd.
    pub fn read(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut buf = [0u8; 4096];
        loop {
            let room = self.max.saturating_sub(self.reply.len());
            if room == 0 {
                return Ok(Some(std::mem::take(&mut self.reply)));
            }
            let want = room.min(buf.len());
            match self.s.read(buf.get_mut(..want).unwrap_or_default()) {
                Ok(0) => return Ok(Some(std::mem::take(&mut self.reply))),
                // The service closed without reading all of the question: over, with what it said.
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                    return Ok(Some(std::mem::take(&mut self.reply)));
                }
                Ok(n) => self.reply.extend_from_slice(buf.get(..n).unwrap_or_default()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl AsRawFd for Question {
    fn as_raw_fd(&self) -> i32 {
        self.s.as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn the_answer_is_read_as_it_comes_and_a_silent_service_holds_nobody() {
        let path = std::env::temp_dir().join(format!("lumen-question-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let service = UnixListener::bind(&path).unwrap();
        let mut q = Question::ask(path.to_str().unwrap(), b"state\n", 8).unwrap();
        let (mut peer, _) = service.accept().unwrap();
        let mut line = String::new();
        peer.read_to_string(&mut line).unwrap();
        assert_eq!(line, "state\n");
        // No answer yet: no wait.
        assert_eq!(q.read().unwrap(), None);
        peer.write_all(b"ok\n").unwrap();
        assert_eq!(q.read().unwrap(), None);
        peer.write_all(b"open\n and far too much").unwrap();
        // Cut at the limit, and over.
        assert_eq!(q.read().unwrap().as_deref(), Some(&b"ok\nopen\n"[..]));

        let mut q = Question::ask(path.to_str().unwrap(), b"x\n", 64).unwrap();
        let (mut peer, _) = service.accept().unwrap();
        let mut one = [0u8; 2];
        peer.read_exact(&mut one).unwrap();
        peer.write_all(b"ok").unwrap();
        drop(peer);
        assert_eq!(q.read().unwrap().as_deref(), Some(&b"ok"[..]));
        let _ = std::fs::remove_file(&path);
    }
}
