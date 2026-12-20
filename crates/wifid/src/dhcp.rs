//! Lumen's DHCP client (RFC 2131, D14, D76): DISCOVER, OFFER, REQUEST, ACK on the interface, the server's answers
//! broadcast (the BROADCAST flag: we have no address yet), so a UDP socket bound to the interface hears them.
//!
//! Replies come from the network (foreign): parsed with checked reads only; a malformed packet is skipped.
use std::net::{Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

const CLIENT_PORT: u16 = 68;
const SERVER_PORT: u16 = 67;
const MAGIC: [u8; 4] = [99, 130, 83, 99];
/// The fixed part of a message before the options (op … file, then the magic cookie).
const FIXED: usize = 236;
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
/// Asked of the server: subnet mask, router, DNS servers, domain name, lease time, server id.
const WANTED: [u8; 6] = [1, 3, 6, 15, 51, 54];
/// How long one exchange waits; resent once in between (RFC 2131 retransmits with backoff).
const WAIT: Duration = Duration::from_secs(4);
const TRIES: u32 = 3;

/// What the server gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub address: Ipv4Addr,
    pub prefix: u8,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<Ipv4Addr>,
    pub server: Ipv4Addr,
    pub seconds: u32,
}

/// One lease for the interface `iface` with hardware address `mac`.
pub fn lease(iface: &str, mac: [u8; 6]) -> Result<Lease, String> {
    let sock = UdpSocket::bind(("0.0.0.0", CLIENT_PORT)).map_err(|e| format!("DHCP port: {e}"))?;
    lsys::bind_to_device(&sock, iface).map_err(|e| format!("DHCP on {iface}: {e}"))?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    let xid = xid();
    let offer = exchange(&sock, &message(DISCOVER, xid, mac, &[]), xid, mac, &[OFFER])?;
    let opts = [(50u8, offer.address.octets().to_vec()), (54, offer.server.octets().to_vec())];
    let ack = exchange(&sock, &message(REQUEST, xid, mac, &opts), xid, mac, &[ACK, NAK])?;
    if ack.kind == NAK {
        return Err("the DHCP server refused the address it offered".into());
    }
    Ok(ack.lease)
}

/// The lease again, for the address we have (RFC 2131 INIT-REBOOT: the requested address, no server id, broadcast,
/// so any server of the network answers; one that knows the address is not ours any more says NAK). Err: no
/// answer; Ok(None): refused, the address must go.
pub fn renew(iface: &str, mac: [u8; 6], address: Ipv4Addr) -> Result<Option<Lease>, String> {
    let sock = UdpSocket::bind(("0.0.0.0", CLIENT_PORT)).map_err(|e| format!("DHCP port: {e}"))?;
    lsys::bind_to_device(&sock, iface).map_err(|e| format!("DHCP on {iface}: {e}"))?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    let xid = xid();
    let opts = [(50u8, address.octets().to_vec())];
    let ack = exchange(&sock, &message(REQUEST, xid, mac, &opts), xid, mac, &[ACK, NAK])?;
    Ok((ack.kind == ACK).then_some(ack.lease))
}

struct Reply {
    kind: u8,
    lease: Lease,
}

impl std::ops::Deref for Reply {
    type Target = Lease;
    fn deref(&self) -> &Lease {
        &self.lease
    }
}

fn exchange(sock: &UdpSocket, msg: &[u8], xid: u32, mac: [u8; 6], want: &[u8]) -> Result<Reply, String> {
    let mut buf = [0u8; 1500];
    for _ in 0..TRIES {
        sock.send_to(msg, (Ipv4Addr::BROADCAST, SERVER_PORT)).map_err(|e| format!("DHCP send: {e}"))?;
        let end = Instant::now() + WAIT;
        while let Some(left) = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            sock.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
            let Ok(n) = sock.recv(&mut buf) else { break };
            if let Some(r) = parse(buf.get(..n).unwrap_or_default(), xid, mac).filter(|r| want.contains(&r.kind)) {
                return Ok(r);
            }
        }
    }
    Err("no answer from a DHCP server".into())
}

/// A transaction id: from the clock (it only tells our exchange from others', it guards nothing).
fn xid() -> u32 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    t.subsec_nanos() ^ (t.as_secs() as u32) ^ std::process::id()
}

fn message(kind: u8, xid: u32, mac: [u8; 6], extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut m = [0u8; FIXED];
    m[0] = 1; // BOOTREQUEST
    m[1] = 1; // Ethernet
    m[2] = 6;
    m[4..8].copy_from_slice(&xid.to_be_bytes());
    m[10..12].copy_from_slice(&0x8000u16.to_be_bytes()); // BROADCAST: answer to all, we have no address yet
    m[28..34].copy_from_slice(&mac);
    let mut m = m.to_vec();
    m.extend_from_slice(&MAGIC);
    m.extend_from_slice(&[53, 1, kind]);
    m.extend_from_slice(&[61, 7, 1]); // client id: Ethernet + address
    m.extend_from_slice(&mac);
    m.extend_from_slice(&[55, WANTED.len() as u8]);
    m.extend_from_slice(&WANTED);
    for (code, v) in extra {
        m.push(*code);
        m.push(v.len() as u8);
        m.extend_from_slice(v);
    }
    m.push(255);
    m
}

/// A server's reply to us; None for anything else or anything malformed.
fn parse(p: &[u8], xid: u32, mac: [u8; 6]) -> Option<Reply> {
    if *p.first()? != 2 || p.get(4..8)? != xid.to_be_bytes() || p.get(28..34)? != mac {
        return None;
    }
    let yiaddr = ip(p.get(16..20)?)?;
    if p.get(FIXED..FIXED + 4)? != MAGIC {
        return None;
    }
    let (mut kind, mut mask, mut router, mut dns, mut server, mut seconds) = (None, None, None, vec![], None, 0);
    let mut opts = p.get(FIXED + 4..)?;
    loop {
        let (&code, rest) = opts.split_first()?;
        match code {
            0 => {
                opts = rest;
                continue;
            }
            255 => break,
            _ => {}
        }
        let (&len, rest) = rest.split_first()?;
        let v = rest.get(..len as usize)?;
        opts = rest.get(len as usize..)?;
        match code {
            53 => kind = v.first().copied(),
            1 => mask = ip(v),
            3 => router = v.get(..4).and_then(ip),
            6 => dns = v.as_chunks::<4>().0.iter().map(|a| Ipv4Addr::from(*a)).collect(),
            51 => seconds = u32::from_be_bytes(v.try_into().ok()?),
            54 => server = ip(v),
            _ => {}
        }
    }
    let mask = u32::from(mask.unwrap_or(Ipv4Addr::new(255, 255, 255, 0)));
    // A mask is ones then zeros.
    if mask.leading_ones() + mask.trailing_zeros() != 32 {
        return None;
    }
    let lease = Lease { address: yiaddr, prefix: mask.leading_ones() as u8, router, dns, server: server?, seconds };
    let kind = kind?;
    // What a server hands out is used as this phone's address and way out: only what can be one is taken.
    // Any machine on the network can answer; this does not tell a false server from the real one, it keeps a
    // broken or hostile answer from setting an address that cannot work (or the whole Internet as "local").
    if kind != NAK {
        let host = |a: Ipv4Addr| !(a.is_unspecified() || a.is_loopback() || a.is_multicast() || a.is_broadcast());
        if !host(lease.address) || !(1..=30).contains(&lease.prefix) || !lease.router.is_none_or(host) {
            return None;
        }
    }
    Some(Reply { kind, lease })
}

fn ip(b: &[u8]) -> Option<Ipv4Addr> {
    let a: [u8; 4] = b.try_into().ok()?;
    Some(Ipv4Addr::from(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: [u8; 6] = [0, 8, 0x22, 1, 2, 3];

    fn reply(kind: u8, opts: &[u8]) -> Vec<u8> {
        let mut m = message(kind, 7, MAC, &[]);
        m[0] = 2;
        m[16..20].copy_from_slice(&[192, 168, 1, 50]);
        m.truncate(FIXED + 4);
        m.extend_from_slice(&[53, 1, kind]);
        m.extend_from_slice(opts);
        m.push(255);
        m
    }

    #[test]
    fn an_ack() {
        let o = [
            1, 4, 255, 255, 255, 0, 3, 4, 192, 168, 1, 1, 6, 8, 1, 1, 1, 1, 8, 8, 8, 8, 51, 4, 0, 0, 14, 16, 54, 4,
            192, 168, 1, 1, 0,
        ];
        let r = parse(&reply(ACK, &o), 7, MAC).unwrap();
        assert_eq!(r.kind, ACK);
        assert_eq!(r.address, Ipv4Addr::new(192, 168, 1, 50));
        assert_eq!((r.prefix, r.router, r.seconds), (24, Some(Ipv4Addr::new(192, 168, 1, 1)), 3600));
        assert_eq!(r.dns, [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)]);
    }

    #[test]
    fn broken_replies() {
        let server = [54, 4, 10, 0, 0, 1];
        assert!(parse(&reply(OFFER, &server), 7, MAC).is_some());
        assert!(parse(&reply(OFFER, &server), 8, MAC).is_none(), "another transaction");
        assert!(parse(&reply(OFFER, &[]), 7, MAC).is_none(), "no server id");
        assert!(parse(&reply(OFFER, &[54, 9, 10]), 7, MAC).is_none(), "option past the end");
        assert!(parse(&reply(OFFER, &[1, 4, 255, 0, 255, 0, 54, 4, 1, 1, 1, 1]), 7, MAC).is_none(), "bad mask");
        assert!(parse(&reply(OFFER, &[51, 2, 0, 1, 54, 4, 1, 1, 1, 1]), 7, MAC).is_none(), "short lease time");
        // Leases that cannot be this phone's address or way out: no mask bits, a whole-Internet "local" net,
        // a host-only net, a router that is no host, an address that is none.
        for bad in [
            &[1, 4, 0, 0, 0, 0][..],
            &[1, 4, 255, 255, 255, 255],
            &[1, 4, 255, 255, 255, 254],
            &[3, 4, 0, 0, 0, 0],
            &[3, 4, 224, 0, 0, 1],
            &[3, 4, 255, 255, 255, 255],
        ] {
            assert!(parse(&reply(OFFER, &[&server[..], bad].concat()), 7, MAC).is_none(), "{bad:?}");
        }
        for address in [[0, 0, 0, 0], [127, 0, 0, 1], [224, 0, 0, 9], [255, 255, 255, 255]] {
            let mut r = reply(ACK, &server);
            r[16..20].copy_from_slice(&address);
            assert!(parse(&r, 7, MAC).is_none(), "{address:?}");
            // A refusal carries no address: it is still heard.
            let mut r = reply(NAK, &server);
            r[16..20].copy_from_slice(&address);
            assert!(parse(&r, 7, MAC).is_some());
        }
        let mut r = reply(OFFER, &server);
        r.pop(); // no end option
        assert!(parse(&r, 7, MAC).is_none());
        for n in [0, 1, 20, FIXED, FIXED + 3] {
            assert!(parse(&reply(OFFER, &server)[..n], 7, MAC).is_none(), "cut at {n}");
        }
    }
}
