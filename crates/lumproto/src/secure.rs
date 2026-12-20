//! The bridge's encrypted session for a network (D62 (3)). USB reaches one computer over one cable; a network
//! reaches everyone on it, so there every byte of a session is sealed and the computer must prove an approved key.
//!
//! The attacker this stops: anyone on the same network, listening or in the middle, now or later with a
//! quantum computer and a recording of today's traffic.
//!
//! 1. Key exchange, a hybrid (D16): X25519 and ML-KEM-768, both from verified libcrux. The computer sends
//!    [`HELLO`] bytes (magic, a fresh X25519 public key, a fresh ML-KEM key); the phone answers with [`REPLY`]
//!    bytes (its fresh X25519 public key, the ML-KEM ciphertext). Both secrets and both messages go through
//!    HKDF-SHA-256 into one key per direction: reading the session needs both exchanges broken.
//! 2. Records: a length, then ChaCha20-Poly1305 over at most [`RECORD`] bytes, the nonce a counter per
//!    direction. A changed, dropped, repeated or reordered record does not open, and the session ends.
//! 3. The exchange proves nothing about who is there. So the session that runs inside asks for the computer's
//!    signature as on USB (D62), and what is signed includes [`Keys::bind`], a value both ends derive from this
//!    exchange: someone in the middle has a different exchange with each side, so a signature passed along does
//!    not verify. The phone has no key of its own yet: the computer does not know which phone answered.
//!
//! Everything read here is foreign: fixed sizes, checked lengths, no index.

use std::io::{self, Read, Write};

const MAGIC: &[u8; 4] = b"LNS1";
/// The computer's first message: magic, X25519 public key, ML-KEM-768 encapsulation key.
pub const HELLO: usize = 4 + 32 + crypto::KEM_PUBLIC;
/// The phone's answer: X25519 public key, ML-KEM-768 ciphertext.
pub const REPLY: usize = 32 + crypto::KEM_CIPHERTEXT;
/// The most plain bytes in one record.
pub const RECORD: usize = 16 << 10;

/// What both ends have after the exchange.
pub struct Keys {
    to_phone: [u8; 32],
    to_host: [u8; 32],
    /// Bound into the signature that follows (see the module text).
    pub bind: [u8; 32],
}

/// The computer's half-done exchange.
pub struct Offer {
    x_secret: [u8; 32],
    kem_private: Vec<u8>,
    hello: Vec<u8>,
}

impl Offer {
    /// A fresh offer from 96 random bytes; [`Offer::hello`] is what to send.
    pub fn new(random: [u8; 96]) -> Offer {
        let (x, kem) = random.split_at(32);
        let x_secret: [u8; 32] = x.try_into().unwrap_or([0; 32]);
        let kem_seed: [u8; 64] = kem.try_into().unwrap_or([0; 64]);
        let (kem_private, kem_public) = crypto::mlkem768_keypair(kem_seed);
        let hello = [MAGIC.as_slice(), &crypto::x25519_public(&x_secret), &kem_public].concat();
        Offer { x_secret, kem_private, hello }
    }

    pub fn hello(&self) -> &[u8] {
        &self.hello
    }

    /// The keys, from the phone's answer.
    pub fn finish(self, reply: &[u8]) -> Option<Keys> {
        if reply.len() != REPLY {
            return None;
        }
        let (x_public, ciphertext) = reply.split_at_checked(32)?;
        let x = crypto::x25519(&self.x_secret, x_public.try_into().ok()?)?;
        let k = crypto::mlkem768_decapsulate(&self.kem_private, ciphertext)?;
        derive(&x, &k, &self.hello, reply)
    }
}

/// The phone's side: its answer to `hello` and the keys, from 64 random bytes. None when `hello` is not one.
pub fn answer(hello: &[u8], random: [u8; 64]) -> Option<(Vec<u8>, Keys)> {
    if hello.len() != HELLO || hello.get(..4) != Some(MAGIC) {
        return None;
    }
    let x_public: &[u8; 32] = hello.get(4..36)?.try_into().ok()?;
    let kem_public = hello.get(36..)?;
    let (x, kem) = random.split_at(32);
    let x_secret: [u8; 32] = x.try_into().ok()?;
    let (ciphertext, k) = crypto::mlkem768_encapsulate(kem_public, kem.try_into().ok()?)?;
    let x = crypto::x25519(&x_secret, x_public)?;
    let reply = [crypto::x25519_public(&x_secret).as_slice(), &ciphertext].concat();
    let keys = derive(&x, &k, hello, &reply)?;
    Some((reply, keys))
}

fn derive(x: &[u8; 32], k: &[u8; 32], hello: &[u8], reply: &[u8]) -> Option<Keys> {
    // Both secrets and everything both sides said: a change to either message changes every key.
    let said = crypto::sha256(&[hello, reply].concat());
    let prk = crypto::hkdf_extract(b"lumen-bridge-net-v1", &[x.as_slice(), k, &said].concat())?;
    let key = |info: &[u8]| {
        let mut out = [0u8; 32];
        crypto::hkdf_expand(&prk, info, &mut out).map(|()| out)
    };
    Some(Keys { to_phone: key(b"to phone")?, to_host: key(b"to host")?, bind: key(b"bind")? })
}

impl Keys {
    /// The two directions as the phone uses them: (what it reads with, what it writes with).
    pub fn for_phone(&self) -> ([u8; 32], [u8; 32]) {
        (self.to_phone, self.to_host)
    }

    /// As the computer uses them.
    pub fn for_host(&self) -> ([u8; 32], [u8; 32]) {
        (self.to_host, self.to_phone)
    }
}

fn nonce(count: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    if let Some(low) = n.last_chunk_mut::<8>() {
        *low = count.to_le_bytes();
    }
    n
}

fn ended(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("encrypted session: {why}"))
}

/// Seals what is written, a record per write of at most [`RECORD`] bytes.
pub struct Sealer<W: Write> {
    w: W,
    key: [u8; 32],
    count: u64,
}

impl<W: Write> Sealer<W> {
    pub fn new(w: W, key: [u8; 32]) -> Self {
        Sealer { w, key, count: 0 }
    }
}

impl<W: Write> Write for Sealer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let plain = buf.get(..buf.len().min(RECORD)).unwrap_or_default();
        if plain.is_empty() {
            return Ok(0);
        }
        let sealed = crypto::aead_seal(&self.key, &nonce(self.count), &[], plain).ok_or_else(|| ended("seal"))?;
        // A counter never used twice: at its end the session ends.
        self.count = self.count.checked_add(1).ok_or_else(|| ended("too many records"))?;
        let len = u32::try_from(sealed.len()).map_err(|_| ended("record size"))?;
        // One write for the whole record, so two writers never interleave halves.
        self.w.write_all(&[len.to_le_bytes().as_slice(), &sealed].concat())?;
        Ok(plain.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// Opens what [`Sealer`] wrote. A record that does not open ends the session: nothing of it is given out.
pub struct Opener<R: Read> {
    r: R,
    key: [u8; 32],
    count: u64,
    plain: Vec<u8>,
    at: usize,
}

impl<R: Read> Opener<R> {
    pub fn new(r: R, key: [u8; 32]) -> Self {
        Opener { r, key, count: 0, plain: Vec::new(), at: 0 }
    }
}

impl<R: Read> Read for Opener<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.at >= self.plain.len() {
            let mut len = [0u8; 4];
            // The end of the stream between records is the session's clean end.
            match self.r.read(&mut len)? {
                0 => return Ok(0),
                n => self.r.read_exact(len.get_mut(n..).unwrap_or_default())?,
            }
            let len = u32::from_le_bytes(len) as usize;
            // Checked before any room is taken for it.
            if len <= crypto::AEAD_TAG || len > RECORD.saturating_add(crypto::AEAD_TAG) {
                return Err(ended("record size"));
            }
            let mut sealed = vec![0u8; len];
            self.r.read_exact(&mut sealed)?;
            self.plain = crypto::aead_open(&self.key, &nonce(self.count), &[], &sealed)
                .ok_or_else(|| ended("a record that was not sealed by the other end"))?;
            self.count = self.count.checked_add(1).ok_or_else(|| ended("too many records"))?;
            self.at = 0;
        }
        let rest = self.plain.get(self.at..).unwrap_or_default();
        let n = rest.len().min(out.len());
        if let (Some(to), Some(from)) = (out.get_mut(..n), rest.get(..n)) {
            to.copy_from_slice(from);
        }
        self.at = self.at.saturating_add(n);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Keys, Keys) {
        let offer = Offer::new([3; 96]);
        let (reply, phone) = answer(offer.hello(), [5; 64]).unwrap();
        (offer.finish(&reply).unwrap(), phone)
    }

    #[test]
    fn both_ends_get_the_same_keys_and_talk() {
        let (host, phone) = pair();
        assert_eq!(host.bind, phone.bind);
        assert_eq!(host.for_host().1, phone.for_phone().0);
        assert_eq!(host.for_host().0, phone.for_phone().1);
        assert_ne!(host.to_phone, host.to_host);
        let mut wire = Vec::new();
        let mut w = Sealer::new(&mut wire, host.for_host().1);
        let big = vec![7u8; RECORD * 2 + 5];
        w.write_all(b"hello").unwrap();
        w.write_all(&big).unwrap();
        assert!(!wire.windows(5).any(|x| x == b"hello"));
        let mut r = Opener::new(wire.as_slice(), phone.for_phone().0);
        let mut got = Vec::new();
        r.read_to_end(&mut got).unwrap();
        assert_eq!(got, [b"hello".as_slice(), &big].concat());
    }

    #[test]
    fn someone_in_the_middle_gets_other_keys() {
        // The middle answers the computer itself and makes its own offer to the phone.
        let offer = Offer::new([3; 96]);
        let (reply_from_middle, middle_a) = answer(offer.hello(), [8; 64]).unwrap();
        let host = offer.finish(&reply_from_middle).unwrap();
        let middle_offer = Offer::new([4; 96]);
        let (reply, phone) = answer(middle_offer.hello(), [5; 64]).unwrap();
        let middle_b = middle_offer.finish(&reply).unwrap();
        assert_eq!(host.bind, middle_a.bind);
        assert_eq!(phone.bind, middle_b.bind);
        assert_ne!(host.bind, phone.bind, "what the computer signs is not what the phone checks");
    }

    #[test]
    fn broken_exchanges_and_records() {
        let offer = Offer::new([3; 96]);
        let hello = offer.hello().to_vec();
        assert_eq!(hello.len(), HELLO);
        for bad in [&hello[1..], &[hello.as_slice(), &[0]].concat(), &[0u8; HELLO], b"".as_slice()] {
            assert!(answer(bad, [5; 64]).is_none());
        }
        // A key of small order in the hello, a changed reply.
        let mut low = hello.clone();
        low[4..36].fill(0);
        assert!(answer(&low, [5; 64]).is_none());
        let (reply, phone) = answer(&hello, [5; 64]).unwrap();
        assert!(Offer::new([3; 96]).finish(&reply[1..]).is_none());
        let mut changed = reply.clone();
        *changed.last_mut().unwrap() ^= 1;
        let other = Offer::new([3; 96]).finish(&changed).unwrap();
        assert_ne!(other.bind, phone.bind, "a changed reply gives other keys");

        let (host, phone) = pair();
        let mut wire = Vec::new();
        let mut w = Sealer::new(&mut wire, host.for_host().1);
        w.write_all(b"one").unwrap();
        w.write_all(b"two").unwrap();
        let read_all = |wire: &[u8]| {
            let mut got = Vec::new();
            Opener::new(wire, phone.for_phone().0).read_to_end(&mut got).map(|_| got)
        };
        assert_eq!(read_all(&wire).unwrap(), b"onetwo");
        let first = 4 + 3 + crypto::AEAD_TAG;
        // Changed, reordered, repeated, cut short, a wild length, the other direction's key.
        let mut changed = wire.clone();
        changed[5] ^= 1;
        assert!(read_all(&changed).is_err());
        assert!(read_all(&[&wire[first..], &wire[..first]].concat()).is_err());
        assert!(read_all(&[&wire[..first], &wire[..first]].concat()).is_err());
        assert!(read_all(&wire[..wire.len() - 1]).is_err());
        for len in [0u32, 16, u32::MAX, (RECORD + crypto::AEAD_TAG + 1) as u32] {
            assert!(read_all(&[len.to_le_bytes().as_slice(), &[0u8; 64]].concat()).is_err());
        }
        let mut got = Vec::new();
        assert!(Opener::new(wire.as_slice(), phone.for_phone().1).read_to_end(&mut got).is_err());
        broken::Rng(0x6e65_7431).run(&wire, 2000, |b| {
            let _ = read_all(b);
        });
        broken::Rng(0x6e65_7432).run(&hello, 300, |b| {
            let _ = answer(b, [5; 64]);
        });
    }
}
