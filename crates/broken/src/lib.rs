//! Dev-only (tests): broken input for the readers of foreign bytes (docs/AUDIT.md N2). Release builds abort on a
//! panic, so a reader that panics on some bytes is a way to end the process that reads them. Seeded, so a failure
//! repeats; tests run in debug, which also catches sums that would wrap in release.

/// xorshift64: the same bytes every run.
pub struct Rng(pub u64);

impl Rng {
    pub fn word(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.word() % n.max(1) as u64) as usize
    }

    /// `valid` with a few bytes changed, some to the values lengths and counts break on, sometimes a 32-bit word
    /// set to an edge value, sometimes cut short.
    pub fn mutate(&mut self, valid: &[u8]) -> Vec<u8> {
        let mut b = valid.to_vec();
        for _ in 0..1 + self.below(4) {
            let at = self.below(b.len());
            match self.below(4) {
                0 => {
                    let edge = [0u32, 1, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff, 0xffff_fffe];
                    let w = edge[self.below(edge.len())].to_le_bytes();
                    for (i, x) in w.iter().enumerate() {
                        if let Some(y) = b.get_mut(at + i) {
                            *y = *x;
                        }
                    }
                }
                1 => {
                    let edge = [0u8, 1, 0x7f, 0x80, 0xff, 4];
                    if let Some(x) = b.get_mut(at) {
                        *x = edge[self.below(edge.len())];
                    }
                }
                _ => {
                    if let Some(x) = b.get_mut(at) {
                        *x = self.word() as u8;
                    }
                }
            }
        }
        if self.below(4) == 0 {
            b.truncate(self.below(b.len() + 1));
        }
        b
    }

    /// Runs `read` on `n` broken copies of `valid` (and on `valid` cut at every length up to 256 bytes). It
    /// passes when `read` returns every time: a panic fails the test.
    pub fn run(&mut self, valid: &[u8], n: usize, mut read: impl FnMut(&[u8])) {
        for cut in 0..valid.len().min(256) {
            read(&valid[..cut]);
        }
        for _ in 0..n {
            read(&self.mutate(valid));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_seed_same_bytes() {
        let v = [1u8; 64];
        assert_eq!(Rng(7).mutate(&v), Rng(7).mutate(&v));
        assert_ne!(Rng(7).mutate(&v), v.to_vec());
    }
}
