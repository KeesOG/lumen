//! The app protocol (D40, D49): an app and the system talk over one `SOCK_SEQPACKET` Unix socket the system hands
//! the app at start. The messages ([`msgs`]) are generated from `schema/app.schema` by `cargo xtask gen`; the
//! wire format and its checked readers are in [`wire`], the socket in [`conn`]. appd's protocol ([`appd`]) uses the
//! same wire and socket.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

/// appd's protocol (D50 (2)), generated from `schema/appd.schema`: `appd::Msg` over the same [`Conn`].
#[rustfmt::skip]
pub mod appd;
pub mod conn;
#[rustfmt::skip]
pub mod msgs;
pub mod wire;

pub use conn::{Conn, Got, Listener, Peer};
pub use msgs::*;

/// A protocol's message set (each generated `Msg` is one): what [`Conn`] sends and reads.
pub trait Message: Sized {
    fn encode(&self) -> Result<wire::Writer, wire::Error>;
    fn decode(id: u16, body: &[u8], fds: wire::Fds) -> Result<Self, wire::Error>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};
    use std::os::fd::FromRawFd;

    #[test]
    fn messages_cross_a_socket_pair() {
        let (sys, app) = Conn::pair().unwrap();
        let label = Label {
            id: 7,
            text: "Count: 3 ✓".into(),
            size: 34.0,
            color: 0xffffffff,
            align: 1,
            weight: 1,
            role: 5,
            style: 6,
        };
        app.send(&Msg::Label(label.clone())).unwrap();
        let lay = Layout { id: 2, axis: 1, padding: vec![16.0, 8.0, 16.0, 8.0], scroll: true, ..Default::default() };
        app.send(&Msg::Layout(lay.clone())).unwrap();
        match sys.recv(true).unwrap() {
            Got::Msg(Msg::Label(l)) => assert_eq!(l, label),
            g => panic!("{g:?}"),
        }
        match sys.recv(true).unwrap() {
            Got::Msg(Msg::Layout(l)) => assert_eq!(l, lay),
            g => panic!("{g:?}"),
        }
        assert!(matches!(sys.recv(false).unwrap(), Got::Nothing));
        // The kernel's credentials of the other end: this test process.
        let p = sys.peer().unwrap();
        assert_eq!(p.pid, std::process::id() as i32);
        drop(app);
        assert!(matches!(sys.recv(true).unwrap(), Got::Closed));
    }

    #[test]
    fn appd_messages_cross_a_named_socket() {
        let path = std::env::temp_dir().join(format!("appproto-{}.sock", std::process::id()));
        let path = path.to_str().unwrap();
        let l = Listener::bind(path, 0o600).unwrap();
        let client = Conn::connect(path).unwrap();
        let server = l.accept().unwrap();
        client.send(&appd::Msg::Start(appd::Start { id: "org.lumen.hello".into() })).unwrap();
        match server.recv_as::<appd::Msg>(true).unwrap() {
            Got::Msg(appd::Msg::Start(s)) => assert_eq!(s.id, "org.lumen.hello"),
            g => panic!("{g:?}"),
        }
        assert_eq!(server.peer().unwrap().pid, std::process::id() as i32);
        let _ = std::fs::remove_file(path);
        assert!(Listener::bind(&"x".repeat(200), 0o600).is_err());
    }

    #[test]
    fn a_descriptor_crosses_with_its_frame() {
        // The schema has no fd message yet; the wire carries one all the same (Writer::fd / Reader::fd).
        let (a, b) = Conn::pair().unwrap();
        let mut f = std::fs::File::from(shared("t"));
        f.write_all(b"handed over").unwrap();
        let fd = Some(std::os::fd::OwnedFd::from(f));
        let mut w = wire::Writer::begin(99);
        w.fd(1, &fd);
        let w = w.finish().unwrap();
        conn::send_raw(&a, &w.buf, &w.fds, true).unwrap();
        drop(fd); // ours closes; the copy in flight stays open
        let (packet, mut fds) = conn::recv_raw(&b, true).unwrap().unwrap();
        let (id, body) = wire::frame(&packet).unwrap();
        assert_eq!(id, 99);
        let mut r = wire::Reader::new(body);
        assert_eq!((r.u16().unwrap(), r.u8().unwrap()), (1, wire::ty::FD));
        let mut got = std::fs::File::from(r.fd(&mut fds).unwrap().unwrap());
        got.rewind().unwrap();
        let mut s = String::new();
        got.read_to_string(&mut s).unwrap();
        assert_eq!(s, "handed over");
        // Taken once only.
        assert_eq!(wire::Reader::new(&0u32.to_le_bytes()).fd(&mut fds).unwrap_err(), wire::Error::NoFd(0));
    }

    #[test]
    fn newer_fields_are_skipped_and_wrong_types_refused() {
        let mut w = wire::Writer::begin(65);
        w.string(9, "from a newer version");
        w.u32(1, 42);
        w.list_f32(10, &[1.0, 2.0]);
        let body = w.finish().unwrap().buf;
        let (id, b) = wire::frame(&body).unwrap();
        match Msg::decode(id, b, wire::Fds::default()).unwrap() {
            Msg::Tapped(t) => assert_eq!(t.tag, 42),
            m => panic!("{m:?}"),
        }
        let mut w = wire::Writer::begin(65);
        w.string(1, "not a u32");
        let body = w.finish().unwrap().buf;
        let (id, b) = wire::frame(&body).unwrap();
        assert_eq!(Msg::decode(id, b, wire::Fds::default()).unwrap_err(), wire::Error::Type { field: 1, got: 8 });
    }

    #[test]
    fn broken_frames_are_errors() {
        let m = Msg::Label(Label { id: 1, text: "hello".into(), size: 12.0, ..Default::default() });
        let good = m.encode().unwrap().buf;
        broken::Rng(11).run(&good, 2000, |b| {
            if let Ok((id, body)) = wire::frame(b) {
                let _ = Msg::decode(id, body, wire::Fds::default());
            }
        });
        // A count far past the bytes: refused before anything is allocated.
        let mut w = wire::Writer::begin(6);
        w.u32(1, 1);
        let mut body = w.finish().unwrap().buf;
        body.extend_from_slice(&2u16.to_le_bytes());
        body.push(wire::ty::STRING);
        body.extend_from_slice(&u32::MAX.to_le_bytes());
        let len = (body.len() - 4) as u32;
        body[..4].copy_from_slice(&len.to_le_bytes());
        let (id, b) = wire::frame(&body).unwrap();
        assert_eq!(Msg::decode(id, b, wire::Fds::default()).unwrap_err(), wire::Error::Short);
        assert!(wire::frame(&[0xff, 0xff, 0xff, 0x7f, 1, 0]).is_err());
    }

    fn shared(name: &str) -> std::os::fd::OwnedFd {
        unsafe extern "C" {
            fn memfd_create(name: *const std::ffi::c_char, flags: u32) -> i32;
        }
        let c = std::ffi::CString::new(name).unwrap();
        // SAFETY: a NUL-terminated name; the kernel installs a new descriptor that we then own.
        let fd = unsafe { memfd_create(c.as_ptr(), 1) };
        assert!(fd >= 0);
        // SAFETY: just installed for us.
        unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }
    }

    #[test]
    fn a_peer_that_does_not_read_never_holds_the_sender() {
        let (system, _app) = Conn::pair().unwrap();
        let m = Msg::Tapped(Tapped { tag: 7 });
        let mut sent = 0u32;
        let full = loop {
            match system.send_now(&m) {
                Ok(()) => sent += 1,
                Err(e) => break e,
            }
            assert!(sent < 10_000_000, "the queue never filled");
        };
        assert_eq!(full.kind(), std::io::ErrorKind::WouldBlock);
        assert!(sent > 16, "a reading app's queue has room for a burst ({sent})");
        // The app gone: an error at once, never a signal or a wait.
        drop(_app);
        assert_ne!(system.send_now(&m).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    }
}
