//! Lumen's only door to cryptography (D16, D19): every algorithm comes from formally verified libcrux (HACL*),
//! pinned to exact versions; nothing is written here but the call. Each function names its algorithm, so formats
//! that store a digest also store which one (crypto agility, D19).

// init links this crate: a panic here is a kernel panic (tests exempt).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

/// Algorithm IDs for formats that carry a digest (D19 agility).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Sha256,
}

/// SHA-256 (FIPS 180-4) by libcrux.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    libcrux_sha2::sha256(data)
}

/// Ed25519 (RFC 8032) by libcrux (HACL*): the public key of a 32-byte secret.
pub fn ed25519_public(secret: &[u8; 32]) -> [u8; 32] {
    let mut pk = [0u8; 32];
    libcrux_ed25519::secret_to_public(&mut pk, secret);
    pk
}

/// Ed25519 signature of `msg`; `None` only for a message over 4 GiB.
pub fn ed25519_sign(msg: &[u8], secret: &[u8; 32]) -> Option<[u8; 64]> {
    libcrux_ed25519::sign(msg, secret).ok()
}

/// Whether `sig` is `public`'s Ed25519 signature of `msg`.
pub fn ed25519_verify(msg: &[u8], public: &[u8; 32], sig: &[u8; 64]) -> bool {
    libcrux_ed25519::verify(msg, public, sig).is_ok()
}

/// ML-DSA-87 (FIPS 204) by libcrux: (signing key, verification key) from 32 bytes of fresh randomness.
pub fn mldsa87_keypair(randomness: [u8; 32]) -> (Vec<u8>, Vec<u8>) {
    let k = libcrux_ml_dsa::ml_dsa_87::generate_key_pair(randomness);
    (k.signing_key.as_slice().to_vec(), k.verification_key.as_slice().to_vec())
}

/// ML-DSA-87 signature of `msg` under `context`; `None` for a signing key of the wrong size or a failed signing.
pub fn mldsa87_sign(signing_key: &[u8], msg: &[u8], context: &[u8], randomness: [u8; 32]) -> Option<Vec<u8>> {
    let sk = libcrux_ml_dsa::ml_dsa_87::MLDSA87SigningKey::new(signing_key.try_into().ok()?);
    let sig = libcrux_ml_dsa::ml_dsa_87::sign(&sk, msg, context, randomness).ok()?;
    Some(sig.as_slice().to_vec())
}

/// Whether `sig` is the ML-DSA-87 signature of `msg` under `context` by `verification_key` (wrong sizes: false).
pub fn mldsa87_verify(verification_key: &[u8], msg: &[u8], context: &[u8], sig: &[u8]) -> bool {
    let (Ok(vk), Ok(sig)) = (verification_key.try_into(), sig.try_into()) else { return false };
    let vk = libcrux_ml_dsa::ml_dsa_87::MLDSA87VerificationKey::new(vk);
    let sig = libcrux_ml_dsa::ml_dsa_87::MLDSA87Signature::new(sig);
    libcrux_ml_dsa::ml_dsa_87::verify(&vk, msg, context, &sig).is_ok()
}

/// HKDF-Extract with SHA-256 (RFC 5869): a pseudorandom key from `ikm` under `salt`.
pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> Option<[u8; 32]> {
    let mut prk = [0u8; 32];
    libcrux_hkdf::sha2_256::extract(&mut prk, salt, ikm).ok()?;
    Some(prk)
}

/// HKDF-Expand with SHA-256 (RFC 5869): `out` filled from `prk` for the use `info` names. None when `out` is
/// longer than the RFC allows (255 x 32 bytes).
pub fn hkdf_expand(prk: &[u8; 32], info: &[u8], out: &mut [u8]) -> Option<()> {
    libcrux_hkdf::sha2_256::expand(out, prk, info).ok()
}

/// The AEAD's tag bytes.
pub const AEAD_TAG: usize = 16;

/// ChaCha20-Poly1305 (RFC 8439): `plain` sealed under `key` and `nonce`, bound to `aad`; the ciphertext, then
/// the tag. A key and nonce pair seals one message only.
pub fn aead_seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0u8; plain.len().checked_add(AEAD_TAG)?];
    libcrux_chacha20poly1305::encrypt(key, plain, &mut out, aad, nonce).ok()?;
    Some(out)
}

/// Opens what [`aead_seal`] made: None when the key, the nonce, `aad` or any byte of `sealed` is not the one
/// sealed (nothing of the plaintext is given out then).
pub fn aead_open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0u8; sealed.len().checked_sub(AEAD_TAG)?];
    libcrux_chacha20poly1305::decrypt(key, &mut out, sealed, aad, nonce).ok()?;
    Some(out)
}

/// X25519 (RFC 7748): the public key of `secret`.
pub fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    let mut public = [0u8; 32];
    libcrux_curve25519::secret_to_public(&mut public, secret);
    public
}

/// X25519: the secret shared with the holder of `their_public`. None when the result is all zero (a public key
/// of small order: such a "shared" secret is known to everyone).
pub fn x25519(secret: &[u8; 32], their_public: &[u8; 32]) -> Option<[u8; 32]> {
    let mut shared = [0u8; 32];
    libcrux_curve25519::ecdh(&mut shared, their_public, secret).ok()?;
    Some(shared)
}

/// ML-KEM-768 (FIPS 203) sizes: the key the other side encapsulates to, and what it sends back.
pub const KEM_PUBLIC: usize = 1184;
pub const KEM_CIPHERTEXT: usize = 1088;

/// ML-KEM-768: a key pair from 64 random bytes: (decapsulation key, encapsulation key).
pub fn mlkem768_keypair(randomness: [u8; 64]) -> (Vec<u8>, Vec<u8>) {
    let pair = libcrux_ml_kem::mlkem768::generate_key_pair(randomness);
    (pair.sk().to_vec(), pair.pk().to_vec())
}

/// ML-KEM-768: a secret for the holder of `public`, and the ciphertext that carries it there. None when
/// `public` is not a valid encapsulation key (FIPS 203's check).
pub fn mlkem768_encapsulate(public: &[u8], randomness: [u8; 32]) -> Option<(Vec<u8>, [u8; 32])> {
    let public = libcrux_ml_kem::mlkem768::MlKem768PublicKey::try_from(public).ok()?;
    if !libcrux_ml_kem::mlkem768::validate_public_key(&public) {
        return None;
    }
    let (ciphertext, shared) = libcrux_ml_kem::mlkem768::encapsulate(&public, randomness);
    Some((ciphertext.as_slice().to_vec(), shared))
}

/// ML-KEM-768: the secret in `ciphertext`. A changed ciphertext gives another secret, not an error (FIPS
/// 203's implicit rejection): what is sealed under it then does not open.
pub fn mlkem768_decapsulate(private: &[u8], ciphertext: &[u8]) -> Option<[u8; 32]> {
    let private = libcrux_ml_kem::mlkem768::MlKem768PrivateKey::try_from(private).ok()?;
    let ciphertext = libcrux_ml_kem::mlkem768::MlKem768Ciphertext::try_from(ciphertext).ok()?;
    Some(libcrux_ml_kem::mlkem768::decapsulate(&private, &ciphertext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_exchange_parts() {
        // RFC 7748, section 6.1.
        let hex = |s: &str| -> [u8; 32] {
            let v: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect();
            v.try_into().unwrap()
        };
        let a = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let b = hex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        assert_eq!(x25519_public(&a), hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"));
        let shared = hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(x25519(&a, &x25519_public(&b)), Some(shared));
        assert_eq!(x25519(&b, &x25519_public(&a)), Some(shared));
        assert_eq!(x25519(&a, &[0; 32]), None, "a point of small order");

        let (private, public) = mlkem768_keypair([7; 64]);
        assert_eq!((public.len(), private.len()), (KEM_PUBLIC, 2400));
        let (ciphertext, there) = mlkem768_encapsulate(&public, [9; 32]).unwrap();
        assert_eq!(ciphertext.len(), KEM_CIPHERTEXT);
        assert_eq!(mlkem768_decapsulate(&private, &ciphertext), Some(there));
        let mut changed = ciphertext.clone();
        changed[0] ^= 1;
        assert_ne!(mlkem768_decapsulate(&private, &changed), Some(there));
        // Broken input: wrong sizes, a key that is no key.
        assert!(mlkem768_encapsulate(&public[1..], [9; 32]).is_none());
        assert!(mlkem768_encapsulate(&[0xff; KEM_PUBLIC], [9; 32]).is_none());
        assert!(mlkem768_decapsulate(&private, &ciphertext[1..]).is_none());
        assert!(mlkem768_decapsulate(&private[1..], &ciphertext).is_none());
    }
    #[test]
    fn sha256_known_answers() {
        // FIPS 180-4 examples.
        let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(super::sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(super::sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    #[test]
    fn ed25519_rfc8032_test_1() {
        let sk: [u8; 32] =
            unhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60").try_into().unwrap();
        let pk = super::ed25519_public(&sk);
        assert_eq!(pk.to_vec(), unhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"));
        let sig = super::ed25519_sign(b"", &sk).unwrap();
        assert_eq!(
            sig.to_vec(),
            unhex(
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
            )
        );
        assert!(super::ed25519_verify(b"", &pk, &sig));
        assert!(!super::ed25519_verify(b"x", &pk, &sig));
    }

    #[test]
    fn mldsa87_signs_and_rejects_changes() {
        let (sk, vk) = super::mldsa87_keypair([3; 32]);
        let sig = super::mldsa87_sign(&sk, b"image", b"ctx", [5; 32]).unwrap();
        assert!(super::mldsa87_verify(&vk, b"image", b"ctx", &sig));
        assert!(!super::mldsa87_verify(&vk, b"imagf", b"ctx", &sig));
        assert!(!super::mldsa87_verify(&vk, b"image", b"other", &sig));
        assert!(!super::mldsa87_verify(&vk, b"image", b"ctx", &sig[1..]));
        assert!(super::mldsa87_sign(&sk[1..], b"image", b"ctx", [5; 32]).is_none());
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn hkdf_matches_rfc_5869_test_case_1() {
        let prk = hkdf_extract(&hex("000102030405060708090a0b0c"), &[0x0b; 22]).unwrap();
        assert_eq!(prk.to_vec(), hex("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5"));
        let mut okm = [0u8; 42];
        hkdf_expand(&prk, &hex("f0f1f2f3f4f5f6f7f8f9"), &mut okm).unwrap();
        let want = "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865";
        assert_eq!(okm.to_vec(), hex(want));
        assert!(hkdf_expand(&prk, b"", &mut vec![0u8; 255 * 32 + 1]).is_none());
    }

    #[test]
    fn the_aead_matches_rfc_8439_and_opens_only_what_was_sealed() {
        let key: [u8; 32] = std::array::from_fn(|i| 0x80 + i as u8);
        let nonce: [u8; 12] = hex("070000004041424344454647").try_into().unwrap();
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let plain = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, \
                      sunscreen would be it.";
        let sealed = aead_seal(&key, &nonce, &aad, plain).unwrap();
        assert_eq!(sealed[..16], hex("d31a8d34648e60db7b86afbc53ef7ec2")[..]);
        assert_eq!(sealed[plain.len()..], hex("1ae10b594f09e26a7e902ecbd0600691")[..]);
        assert_eq!(aead_open(&key, &nonce, &aad, &sealed).unwrap(), plain);
        for at in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[at] ^= 1;
            assert!(aead_open(&key, &nonce, &aad, &bad).is_none(), "byte {at}");
        }
        assert!(aead_open(&key, &nonce, b"other", &sealed).is_none());
        assert!(aead_open(&[0; 32], &nonce, &aad, &sealed).is_none());
        assert!(aead_open(&key, &nonce, &aad, &sealed[..15]).is_none());
    }
}
