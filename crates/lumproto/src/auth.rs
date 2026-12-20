//! Bridge authentication (D55, D62): the host proves it holds its key by signing lumd's fresh challenge with the
//! D16 hybrid pair, ML-DSA-87 and Ed25519 (both must verify). The phone knows a host by the fingerprint of its two
//! public keys, allowed in the phone's Settings (D87).

/// Developer mode is on for this boot while this directory exists (init makes it when the owner turns it on in
/// Settings with the PIN, D87; in /dev, so a restart ends it).
pub const DEV_DIR: &str = "/dev/lumen-dev";
/// While developer mode is on: lumd names each unknown computer that signed in here (an empty file named by its
/// fingerprint in hex) for the owner to allow in Settings.
pub const PENDING: &str = "/dev/lumen-dev/pending";
/// Computers the owner allowed: one fingerprint (64 lower-case hex digits) per line, on /data (behind the PIN).
pub const KEYS: &str = "/data/system/dev-keys";

/// The AUTH payload: Ed25519 public key, ML-DSA-87 verification key, then the two signatures.
pub const ED_PUB: usize = 32;
pub const ED_SIG: usize = 64;
pub const ML_PUB: usize = 2592;
pub const ML_SIG: usize = 4627;
pub const LEN: usize = ED_PUB + ML_PUB + ED_SIG + ML_SIG;
/// What is signed starts with this; ML-DSA-87 takes it as its context too.
pub const CONTEXT: &[u8] = b"lumen-bridge-auth-v1";
pub const CHALLENGE: usize = 32;

/// The signed message: context, the challenge of this session, the phone's serial (a signature for one phone and
/// one session is worth nothing anywhere else).
pub fn message(challenge: &[u8; CHALLENGE], serial: &str) -> Vec<u8> {
    [CONTEXT, b"\0", challenge.as_slice(), serial.as_bytes()].concat()
}

/// The challenge as signed in an encrypted session on a network: tied to that session's key exchange
/// ([`crate::secure::Keys::bind`]), which both ends work out themselves. Someone in the middle has a different
/// exchange with each side, so a signature it passes along is over another value than the phone checks.
pub fn bound(challenge: &[u8; CHALLENGE], bind: Option<&[u8; 32]>) -> [u8; CHALLENGE] {
    match bind {
        None => *challenge,
        Some(bind) => crypto::sha256(&[b"lumen-bridge-net-bind\0".as_slice(), challenge, bind].concat()),
    }
}

/// A host's key pair.
pub struct HostKey {
    pub ed_secret: [u8; 32],
    pub ml_signing: Vec<u8>,
    pub ed_pub: [u8; ED_PUB],
    pub ml_pub: Vec<u8>,
}

impl HostKey {
    /// A new pair from 64 random bytes.
    pub fn new(random: [u8; 64]) -> HostKey {
        let mut ed_secret = [0u8; 32];
        ed_secret.copy_from_slice(&random[..32]);
        let mut ml_seed = [0u8; 32];
        ml_seed.copy_from_slice(&random[32..]);
        let (ml_signing, ml_pub) = crypto::mldsa87_keypair(ml_seed);
        HostKey { ed_pub: crypto::ed25519_public(&ed_secret), ed_secret, ml_signing, ml_pub }
    }

    /// The stored form: the 32-byte Ed25519 secret and the 32-byte ML-DSA seed are all a key needs.
    pub fn from_seed(seed: &[u8]) -> Option<HostKey> {
        Some(HostKey::new(seed.try_into().ok()?))
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint(&self.ed_pub, &self.ml_pub)
    }

    /// The AUTH payload for this session; `random` feeds ML-DSA's hedged signing.
    pub fn sign(&self, challenge: &[u8; CHALLENGE], serial: &str, random: [u8; 32]) -> Option<Vec<u8>> {
        let m = message(challenge, serial);
        let ed = crypto::ed25519_sign(&m, &self.ed_secret)?;
        let ml = crypto::mldsa87_sign(&self.ml_signing, &m, CONTEXT, random)?;
        (ml.len() == ML_SIG && self.ml_pub.len() == ML_PUB)
            .then(|| [self.ed_pub.as_slice(), &self.ml_pub, &ed, &ml].concat())
    }
}

/// Who a host is: SHA-256 over both public keys.
pub fn fingerprint(ed_pub: &[u8], ml_pub: &[u8]) -> [u8; 32] {
    crypto::sha256(&[ed_pub, ml_pub].concat())
}

/// The fingerprint as people compare it: the first 16 bytes, in 8 groups of 4 hex digits.
pub fn show(fp: &[u8; 32]) -> String {
    let hex = hex(&fp[..16]);
    hex.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).to_uppercase()).collect::<Vec<_>>().join(" ")
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Checks an AUTH payload (foreign bytes) against this session's challenge: the host's fingerprint when both
/// signatures hold.
pub fn verify(payload: &[u8], challenge: &[u8; CHALLENGE], serial: &str) -> Result<[u8; 32], &'static str> {
    if payload.len() != LEN {
        return Err("wrong length");
    }
    let (ed_pub, rest) = payload.split_at(ED_PUB);
    let (ml_pub, rest) = rest.split_at(ML_PUB);
    let (ed_sig, ml_sig) = rest.split_at(ED_SIG);
    let (Ok(ed_pub), Ok(ed_sig)) = (<&[u8; ED_PUB]>::try_from(ed_pub), <&[u8; ED_SIG]>::try_from(ed_sig)) else {
        return Err("wrong length");
    };
    let m = message(challenge, serial);
    // Both are checked whatever the first says: the time does not tell which one failed.
    let ed_ok = crypto::ed25519_verify(&m, ed_pub, ed_sig);
    let ml_ok = crypto::mldsa87_verify(ml_pub, &m, CONTEXT, ml_sig);
    if ed_ok && ml_ok { Ok(fingerprint(ed_pub, ml_pub)) } else { Err("bad signature") }
}

/// Reads `key=value` lines (a HELLO).
pub fn field<'a>(hello: &'a str, key: &str) -> Option<&'a str> {
    hello.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
}

/// A challenge from its hex form.
pub fn parse_challenge(s: &str) -> Option<[u8; CHALLENGE]> {
    if s.len() != CHALLENGE * 2 {
        return None;
    }
    let mut c = [0u8; CHALLENGE];
    for (i, b) in c.iter_mut().enumerate() {
        let at = i.checked_mul(2)?;
        *b = u8::from_str_radix(s.get(at..at.checked_add(2)?)?, 16).ok()?;
    }
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signed_challenge_verifies_once() {
        let k = HostKey::new([7; 64]);
        let ch = [1u8; CHALLENGE];
        let p = k.sign(&ch, "SER1", [2; 32]).unwrap();
        assert_eq!(p.len(), LEN);
        assert_eq!(verify(&p, &ch, "SER1"), Ok(k.fingerprint()));
        assert_eq!(verify(&p, &[3; CHALLENGE], "SER1"), Err("bad signature"), "another session");
        assert_eq!(verify(&p, &ch, "SER2"), Err("bad signature"), "another phone");
        // Either signature alone is not enough.
        for at in [ED_PUB + ML_PUB + 1, ED_PUB + ML_PUB + ED_SIG + 1, 0, ED_PUB + 5] {
            let mut bad = p.clone();
            bad[at] ^= 1;
            assert!(verify(&bad, &ch, "SER1").is_err(), "flip at {at}");
        }
        for n in [0, 1, LEN - 1, LEN + 1] {
            let mut b = p.clone();
            b.resize(n, 0);
            assert_eq!(verify(&b, &ch, "SER1"), Err("wrong length"));
        }
        let mut rng = broken::Rng(0x5eed);
        for _ in 0..200 {
            let b = rng.mutate(&p);
            if b != p {
                assert!(verify(&b, &ch, "SER1").is_err());
            }
        }
    }

    #[test]
    fn keys_round_trip_and_show() {
        let k = HostKey::new([9; 64]);
        let again = HostKey::from_seed(&[9; 64]).unwrap();
        assert_eq!(k.fingerprint(), again.fingerprint());
        assert!(HostKey::from_seed(&[9; 63]).is_none());
        let s = show(&k.fingerprint());
        assert_eq!(s.len(), 8 * 4 + 7);
        let ch = [0xabu8; CHALLENGE];
        assert_eq!(parse_challenge(&hex(&ch)), Some(ch));
        assert_eq!(parse_challenge("zz"), None);
        assert_eq!(parse_challenge(&"é".repeat(32)), None);
        assert_eq!(field("a=1\nauth=required\n", "auth"), Some("required"));
    }
}
