//! A DNS lookup (RFC 1035, D14, D76): one A question over UDP, the addresses in the answer. Answers come from the
//! network (foreign): parsed with checked reads only, compressed names followed a bounded number of times.
use std::net::{Ipv4Addr, UdpSocket};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(3);
const TYPE_A: u16 = 1;
const CLASS_IN: u16 = 1;
/// More pointers than a name of 255 bytes can need: a loop.
const MAX_JUMPS: usize = 128;

/// The IPv4 addresses `name` has, asked of `server`.
pub fn resolve(server: Ipv4Addr, name: &str) -> Result<Vec<Ipv4Addr>, String> {
    let sock = UdpSocket::bind(("0.0.0.0", 0)).map_err(|e| e.to_string())?;
    sock.connect((server, 53)).map_err(|e| format!("DNS {server}: {e}"))?;
    sock.set_read_timeout(Some(WAIT)).map_err(|e| e.to_string())?;
    // The id is what tells the server's answer from one sent by someone who cannot see the question: from the
    // kernel's random source (it was the process id, which anyone can guess).
    let mut id = [0u8; 2];
    lsys::random(&mut id).map_err(|e| format!("random: {e}"))?;
    let id = u16::from_be_bytes(id);
    let asked = query(id, name)?;
    sock.send(&asked).map_err(|e| format!("DNS {server}: {e}"))?;
    let mut buf = [0u8; 1232];
    let n = sock.recv(&mut buf).map_err(|e| format!("DNS {server}: {e}"))?;
    answers(buf.get(..n).unwrap_or_default(), &asked).ok_or_else(|| format!("DNS {server}: a malformed answer"))
}

fn query(id: u16, name: &str) -> Result<Vec<u8>, String> {
    let mut q = Vec::with_capacity(17 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]); // recursion desired, one question
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("{name}: not a host name"));
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&TYPE_A.to_be_bytes());
    q.extend_from_slice(&CLASS_IN.to_be_bytes());
    Ok(q)
}

/// The A records of an answer to our question; None if it is not one or is malformed.
/// `asked` is the query as sent: the answer must carry its id and repeat its one question byte for byte (a
/// server does), so an answer to another question is not taken for ours.
fn answers(p: &[u8], asked: &[u8]) -> Option<Vec<Ipv4Addr>> {
    let word = |at: usize| -> Option<u16> { Some(u16::from_be_bytes(p.get(at..at.checked_add(2)?)?.try_into().ok()?)) };
    let question = asked.get(12..)?;
    if p.get(..2)? != asked.get(..2)? || p.get(2)? & 0x80 == 0 {
        return None;
    }
    if word(4)? != 1 || p.get(12..12usize.checked_add(question.len())?)? != question {
        return None;
    }
    let rcode = p.get(3)? & 0xf;
    if rcode != 0 {
        return Some(vec![]);
    }
    let (qd, an) = (word(4)?, word(6)?);
    let mut at = 12usize;
    for _ in 0..qd {
        at = skip_name(p, at)?.checked_add(4)?;
    }
    let mut out = vec![];
    for _ in 0..an {
        at = skip_name(p, at)?;
        let (kind, class, len) = (word(at)?, word(at.checked_add(2)?)?, word(at.checked_add(8)?)? as usize);
        let data = at.checked_add(10)?;
        let v = p.get(data..data.checked_add(len)?)?;
        if kind == TYPE_A && class == CLASS_IN {
            out.push(Ipv4Addr::from(<[u8; 4]>::try_from(v).ok()?));
        }
        at = data.checked_add(len)?;
    }
    Some(out)
}

/// The offset after the name at `at` (labels, ending in a zero byte or a pointer).
fn skip_name(p: &[u8], mut at: usize) -> Option<usize> {
    for _ in 0..MAX_JUMPS {
        let len = *p.get(at)?;
        match len {
            0 => return at.checked_add(1),
            l if l & 0xc0 == 0xc0 => {
                p.get(at.checked_add(1)?)?;
                return at.checked_add(2);
            }
            l if l & 0xc0 == 0 => at = at.checked_add(1 + l as usize)?,
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(id: u16) -> Vec<u8> {
        query(id, "example.com").unwrap()
    }

    fn answer(id: u16) -> Vec<u8> {
        let mut a = query(id, "example.com").unwrap();
        a[2] = 0x81;
        a[3] = 0x80;
        a[7] = 2; // two answers
        for ip in [[93, 184, 215, 14], [93, 184, 215, 15]] {
            a.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 1, 0, 0, 4]);
            a.extend_from_slice(&ip);
        }
        a
    }

    #[test]
    fn two_addresses() {
        assert_eq!(
            answers(&answer(9), &asked(9)),
            Some(vec![Ipv4Addr::new(93, 184, 215, 14), Ipv4Addr::new(93, 184, 215, 15)])
        );
        assert_eq!(answers(&answer(9), &asked(8)), None, "another question's");
        assert_eq!(answers(&answer(9), &query(9, "example.org").unwrap()), None, "an answer about another name");
    }

    #[test]
    fn broken_answers() {
        let a = answer(9);
        for n in 0..a.len() {
            assert!(answers(&a[..n], &asked(9)).is_none_or(|v| v.len() < 2), "cut at {n}");
        }
        let mut lp = answer(9);
        lp[12] = 0x40; // a reserved label type
        assert_eq!(answers(&lp, &asked(9)), None);
        let mut big = answer(9);
        big[7] = 255; // more answers than there are
        assert_eq!(answers(&big, &asked(9)), None);
        assert!(query(1, "a..b").is_err());
        assert!(query(1, &"x".repeat(64)).is_err());
    }
}
