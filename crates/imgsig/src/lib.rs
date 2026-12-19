//! Signed Lumen images (D48). Three small text files, each line `<algorithm> <hex>` after a header line, so an
//! algorithm is added or retired without a new format (D19); a reader skips lines it does not know, but a
//! signature holds only when both D16 algorithms, ML-DSA-87 and Ed25519, are present and verify.
//!
//! What is signed: `sha256(image)`, bound to its purpose. Ed25519 signs `CONTEXT || 0 || digest`; ML-DSA-87
//! signs `digest` with `CONTEXT` as its FIPS 204 context. The signature file also names the digest, so a reader
//! can say "made for another image" apart from "forged".
//!
//! Signature files come from wherever an image comes from (foreign bytes): parsed with `get`, checked sizes, no
//! panics.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

/// The purpose every image signature is bound to.
pub const CONTEXT: &[u8] = b"lumen-image-v1";
/// The context for Lumen's ramdisk as a release file (D102): a signature over a whole image never passes for it.
pub const RAMDISK_CONTEXT: &[u8] = b"lumen-ramdisk-v1";
const ED: &str = "ed25519";
const ML: &str = "ml-dsa-87";

/// A signing key: secret, stays on the developer's machine (D16).
pub struct Secret {
    ed: [u8; 32],
    ml: Vec<u8>,
}

/// A public key: goes into images and installers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Public {
    ed: [u8; 32],
    ml: Vec<u8>,
}

impl Secret {
    /// Reads a key written by [`Secret::text`] (with its public half, which [`Secret::public`] recomputes).
    pub fn parse(text: &str) -> Result<(Secret, Public), String> {
        let lines = body(text, "lumen-secret 1")?;
        let ed: [u8; 32] = field(&lines, ED)?.try_into().map_err(|_| "ed25519 secret is not 32 bytes")?;
        let ml = field(&lines, ML)?;
        let ped: [u8; 32] =
            field(&lines, "public-ed25519")?.try_into().map_err(|_| "ed25519 public key is not 32 bytes")?;
        let public = Public { ed: ped, ml: field(&lines, "public-ml-dsa-87")? };
        let s = Secret { ed, ml };
        if crypto::ed25519_public(&s.ed) != public.ed {
            return Err("ed25519 public key does not belong to the secret".into());
        }
        Ok((s, public))
    }

    /// The key file: secret halves and the public halves (ML-DSA's verification key is not derivable here).
    pub fn text(&self, public: &Public) -> String {
        format!(
            "lumen-secret 1\n{ED} {}\n{ML} {}\npublic-{ED} {}\npublic-{ML} {}\n",
            hex(&self.ed),
            hex(&self.ml),
            hex(&public.ed),
            hex(&public.ml)
        )
    }

    /// Signs `image` with both algorithms; `randomness` is fresh for ML-DSA-87's hedged signing.
    pub fn sign(&self, image: &[u8], randomness: [u8; 32]) -> Result<String, String> {
        self.sign_for(CONTEXT, image, randomness)
    }

    /// A signature bound to another purpose than images (an app's footer: `lumfile::CONTEXT`), so one never
    /// passes for the other.
    pub fn sign_for(&self, context: &[u8], image: &[u8], randomness: [u8; 32]) -> Result<String, String> {
        let digest = crypto::sha256(image);
        let ed = crypto::ed25519_sign(&ed_message(context, &digest), &self.ed).ok_or("ed25519 signing failed")?;
        let ml = crypto::mldsa87_sign(&self.ml, &digest, context, randomness).ok_or("ml-dsa-87 signing failed")?;
        Ok(format!("lumen-signature 1\nsha256 {}\n{ED} {}\n{ML} {}\n", hex(&digest), hex(&ed), hex(&ml)))
    }
}

/// The key pair from fresh randomness, with the public half (ML-DSA-87's verification key comes from generation).
pub fn new_key(randomness: [u8; 64]) -> (Secret, Public) {
    let (a, b) = randomness.split_at(32);
    let ed: [u8; 32] = a.try_into().unwrap_or([0; 32]);
    let (ml, vk) = crypto::mldsa87_keypair(b.try_into().unwrap_or([0; 32]));
    let public = Public { ed: crypto::ed25519_public(&ed), ml: vk };
    (Secret { ed, ml }, public)
}

impl Public {
    /// Reads a public key file (`lumen-key 1`).
    pub fn parse(text: &str) -> Result<Public, String> {
        let lines = body(text, "lumen-key 1")?;
        let ed: [u8; 32] = field(&lines, ED)?.try_into().map_err(|_| "ed25519 public key is not 32 bytes")?;
        Ok(Public { ed, ml: field(&lines, ML)? })
    }

    pub fn text(&self) -> String {
        format!("lumen-key 1\n{ED} {}\n{ML} {}\n", hex(&self.ed), hex(&self.ml))
    }

    /// Whether `sig` (a signature file) signs `image` with this key: both algorithms required.
    pub fn verify(&self, image: &[u8], sig: &str) -> Result<(), String> {
        self.verify_for(CONTEXT, image, sig)
    }

    /// [`Public::verify`] for a signature made by [`Secret::sign_for`] with `context`.
    pub fn verify_for(&self, context: &[u8], image: &[u8], sig: &str) -> Result<(), String> {
        let lines = body(sig, "lumen-signature 1")?;
        let digest = crypto::sha256(image);
        if field(&lines, "sha256")? != digest {
            return Err("the signature is for another image (sha256 differs)".into());
        }
        let ed: [u8; 64] = field(&lines, ED)?.try_into().map_err(|_| "ed25519 signature is not 64 bytes")?;
        if !crypto::ed25519_verify(&ed_message(context, &digest), &self.ed, &ed) {
            return Err("ed25519 signature does not verify".into());
        }
        if !crypto::mldsa87_verify(&self.ml, &digest, context, &field(&lines, ML)?) {
            return Err("ml-dsa-87 signature does not verify".into());
        }
        Ok(())
    }

    /// A short name for logs: the first 8 bytes of sha256 over the public key file.
    pub fn id(&self) -> String {
        hex(crypto::sha256(self.text().as_bytes()).get(..8).unwrap_or_default())
    }
}

fn ed_message(context: &[u8], digest: &[u8; 32]) -> Vec<u8> {
    let mut m = context.to_vec();
    m.push(0);
    m.extend_from_slice(digest);
    m
}

/// The lines after `header` (which must be the first line), as (algorithm, value) pairs.
fn body<'a>(text: &'a str, header: &str) -> Result<Vec<(&'a str, &'a str)>, String> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some(header) {
        return Err(format!("not a `{header}` file"));
    }
    Ok(lines.filter_map(|l| l.trim().split_once(' ')).collect())
}

/// The one value of `alg`: missing or repeated is an error.
fn field(lines: &[(&str, &str)], alg: &str) -> Result<Vec<u8>, String> {
    let mut found = lines.iter().filter(|(a, _)| *a == alg);
    let (Some((_, v)), None) = (found.next(), found.next()) else {
        return Err(format!("needs exactly one `{alg}` line"));
    };
    unhex(v.trim()).ok_or_else(|| format!("`{alg}` is not hex"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    let nib = |c: u8| (c as char).to_digit(16).and_then(|d| u8::try_from(d).ok());
    b.chunks(2).map(|p| Some(nib(*p.first()?)? << 4 | nib(*p.get(1)?)?)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_verifies_and_rejects() {
        let (s, p) = new_key([9; 64]);
        let image = b"a boot image".to_vec();
        let sig = s.sign(&image, [1; 32]).unwrap();
        assert_eq!(p.verify(&image, &sig), Ok(()));
        assert!(p.verify(b"another image", &sig).unwrap_err().contains("another image"));
        // Round trips through the files.
        let (s2, p2) = Secret::parse(&s.text(&p)).unwrap();
        assert_eq!(p2, p);
        assert_eq!(Public::parse(&p.text()).unwrap(), p);
        assert_eq!(p.verify(&image, &s2.sign(&image, [2; 32]).unwrap()), Ok(()));
        // Each algorithm is required: a changed or missing line fails.
        for alg in [ED, ML] {
            let changed: String = sig
                .lines()
                .map(|l| match l.strip_prefix(&format!("{alg} ")) {
                    Some(v) => format!("{alg} {}{}\n", if v.starts_with('0') { '1' } else { '0' }, &v[1..]),
                    None => format!("{l}\n"),
                })
                .collect();
            assert!(p.verify(&image, &changed).is_err(), "{alg} changed");
            let dropped: String = sig.lines().filter(|l| !l.starts_with(alg)).map(|l| format!("{l}\n")).collect();
            assert!(p.verify(&image, &dropped).is_err(), "{alg} dropped");
        }
        // Another key does not verify; an unknown algorithm line is skipped.
        let (_, other) = new_key([8; 64]);
        assert!(other.verify(&image, &sig).is_err());
        assert_eq!(p.verify(&image, &format!("{sig}slh-dsa 00\n")), Ok(()));
    }

    #[test]
    fn broken_files_are_errors() {
        let (s, p) = new_key([7; 64]);
        let image = b"img".to_vec();
        let sig = s.sign(&image, [1; 32]).unwrap();
        let key = p.text();
        broken::Rng(5).run(sig.as_bytes(), 300, |b| {
            let _ = p.verify(&image, &String::from_utf8_lossy(b));
        });
        broken::Rng(6).run(key.as_bytes(), 300, |b| {
            let _ = Public::parse(&String::from_utf8_lossy(b));
        });
        broken::Rng(7).run(s.text(&p).as_bytes(), 100, |b| {
            let _ = Secret::parse(&String::from_utf8_lossy(b));
        });
        assert!(p.verify(&image, &sig.replacen("lumen-signature 1", "lumen-signature 2", 1)).is_err());
    }
}
