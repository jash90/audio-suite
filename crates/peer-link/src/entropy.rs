//! Injected randomness. The core never reads the OS RNG itself
//! (`docs/architecture.md`, section 1); callers pass an [`Entropy`].

/// A source of cryptographically secure random bytes.
pub trait Entropy {
    fn fill(&mut self, out: &mut [u8]);
}

/// Lets an [`Entropy`] drive APIs that take a `rand_core` 0.6 RNG (the
/// SPAKE2 scalar).
pub(crate) struct RngAdapter<'a>(pub &'a mut dyn Entropy);

impl rand_core::RngCore for RngAdapter<'_> {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.0.fill(&mut b);
        u32::from_le_bytes(b)
    }
    fn next_u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        self.0.fill(&mut b);
        u64::from_le_bytes(b)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        self.0.fill(dest);
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        self.0.fill(dest);
        Ok(())
    }
}

// The adapter only forwards bytes from an `Entropy`, whose contract is to be
// cryptographically secure.
impl rand_core::CryptoRng for RngAdapter<'_> {}

/// The operating system's RNG (`getrandom`).
#[cfg(feature = "os-rng")]
#[derive(Debug, Default, Clone, Copy)]
pub struct OsEntropy;

#[cfg(feature = "os-rng")]
impl Entropy for OsEntropy {
    fn fill(&mut self, out: &mut [u8]) {
        // A failing OS RNG leaves no safe way to continue.
        getrandom::getrandom(out).expect("OS random number generator failed");
    }
}

/// Deterministic bytes for tests: SHA-256 in counter mode over a seed.
/// Not for production use.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone)]
pub struct TestEntropy {
    seed: u64,
    counter: u64,
}

#[cfg(any(test, feature = "test-support"))]
impl TestEntropy {
    pub fn new(seed: u64) -> Self {
        Self { seed, counter: 0 }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Entropy for TestEntropy {
    fn fill(&mut self, out: &mut [u8]) {
        use sha2::{Digest, Sha256};
        for chunk in out.chunks_mut(32) {
            let mut h = Sha256::new();
            h.update(self.seed.to_be_bytes());
            h.update(self.counter.to_be_bytes());
            self.counter += 1;
            let block = h.finalize();
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
    }
}
