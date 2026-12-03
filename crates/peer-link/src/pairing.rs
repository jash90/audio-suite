//! Pairing with a one-time code (`docs/m8-spec.md`, section 5.1): SPAKE2
//! (RustCrypto `spake2`, Ed25519 group), HKDF-SHA256 (RFC 5869) for the
//! confirmation keys and the pairing key, HMAC-SHA256 key confirmation
//! checked in constant time.

use std::sync::{Arc, Mutex};

use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use zeroize::Zeroize;

use crate::entropy::{Entropy, RngAdapter};
use crate::message::{Reason, SPAKE_MESSAGE_BYTES};
use crate::store::PairingKey;
use crate::{Error, PeerId};

/// How long a shown code stays valid.
pub const CODE_LIFETIME_MS: u64 = 120_000;
/// Digits in a code.
pub const CODE_DIGITS: usize = 6;

/// A six-digit one-time code.
#[derive(Clone, PartialEq, Eq)]
pub struct OneTimeCode(String);

impl OneTimeCode {
    /// Uniform over 000000..=999999 (rejection sampling of a `u32`).
    pub fn generate(entropy: &mut dyn Entropy) -> Self {
        const LIMIT: u32 = 4_294_000_000; // largest multiple of 10^6 below 2^32
        loop {
            let mut b = [0u8; 4];
            entropy.fill(&mut b);
            let v = u32::from_be_bytes(b);
            if v < LIMIT {
                return OneTimeCode(format!("{:06}", v % 1_000_000));
            }
        }
    }

    /// Accepts what a user types: digits with optional spaces or dashes.
    pub fn parse(input: &str) -> Result<Self, Error> {
        let digits: String = input.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
        if digits.len() != CODE_DIGITS || !digits.chars().all(|c| c.is_ascii_digit()) {
            return Err(Error::Malformed("the code is six digits"));
        }
        Ok(OneTimeCode(digits))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `123 456`, for display.
    pub fn display(&self) -> String {
        format!("{} {}", &self.0[..3], &self.0[3..])
    }
}

impl std::fmt::Debug for OneTimeCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OneTimeCode(..)")
    }
}

impl Drop for OneTimeCode {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// The responder's open pairing window: one code, one attempt, an expiry.
///
/// Clones share one window, so a listener that hands a clone to every
/// accepted connection still gives the code out once: a session `Hello`
/// from an already paired peer does not touch it, the first pairing
/// `Hello` burns it.
#[derive(Debug, Clone)]
pub struct PairingWindow {
    inner: Arc<Mutex<WindowState>>,
}

#[derive(Debug)]
struct WindowState {
    code: Option<OneTimeCode>,
    expires_at_ms: u64,
}

impl PairingWindow {
    pub fn open(code: OneTimeCode, now_ms: u64) -> Self {
        let state = WindowState { code: Some(code), expires_at_ms: now_ms.saturating_add(CODE_LIFETIME_MS) };
        Self { inner: Arc::new(Mutex::new(state)) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, WindowState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Open and not expired; does not use the code up.
    pub fn is_open(&self, now_ms: u64) -> bool {
        let state = self.state();
        state.code.is_some() && now_ms < state.expires_at_ms
    }

    /// When the code stops working (the clock of `open`).
    pub fn expires_at_ms(&self) -> u64 {
        self.state().expires_at_ms
    }

    /// Hands out the code for one attempt and burns it, whatever the
    /// attempt's outcome.
    pub fn take_attempt(&self, now_ms: u64) -> Result<OneTimeCode, Reason> {
        let mut state = self.state();
        if !(state.code.is_some() && now_ms < state.expires_at_ms) {
            state.code = None;
            return Err(Reason::NotPairing);
        }
        state.code.take().ok_or(Reason::NotPairing)
    }

    /// Both are clones of one window.
    pub fn same_window(&self, other: &PairingWindow) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Burns the code without an attempt (the user closed the window).
    pub fn close(&self) {
        self.state().code = None;
    }
}

/// Which SPAKE2 side this computer plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairRole {
    /// Typed the code, connected (SPAKE2 side A).
    Initiator,
    /// Showed the code, listens (SPAKE2 side B).
    Responder,
}

fn identity(id: PeerId) -> Identity {
    let mut v = b"peer-link/1/".to_vec();
    v.extend_from_slice(&id.0);
    Identity::new(&v)
}

/// A started SPAKE2 exchange.
pub struct PairStart {
    role: PairRole,
    spake: Spake2<Ed25519Group>,
    message: [u8; SPAKE_MESSAGE_BYTES],
}

impl PairStart {
    pub fn new(role: PairRole, code: &OneTimeCode, initiator: PeerId, responder: PeerId, entropy: &mut dyn Entropy) -> Self {
        let password = Password::new(code.as_str().as_bytes());
        let (id_a, id_b) = (identity(initiator), identity(responder));
        let rng = RngAdapter(entropy);
        let (spake, msg) = match role {
            PairRole::Initiator => Spake2::<Ed25519Group>::start_a_with_rng(&password, &id_a, &id_b, rng),
            PairRole::Responder => Spake2::<Ed25519Group>::start_b_with_rng(&password, &id_a, &id_b, rng),
        };
        let mut message = [0u8; SPAKE_MESSAGE_BYTES];
        message.copy_from_slice(&msg);
        Self { role, spake, message }
    }

    pub fn message(&self) -> [u8; SPAKE_MESSAGE_BYTES] {
        self.message
    }

    /// Finishes SPAKE2 with the peer's message and derives the secrets.
    /// `hello_i`/`hello_r` are the encoded `Hello` messages as sent.
    pub fn finish(self, peer_message: &[u8; SPAKE_MESSAGE_BYTES], hello_i: &[u8], hello_r: &[u8]) -> Result<PairSecrets, Error> {
        let (msg_a, msg_b) = match self.role {
            PairRole::Initiator => (self.message, *peer_message),
            PairRole::Responder => (*peer_message, self.message),
        };
        let mut k = self.spake.finish(peer_message).map_err(|_| Error::Crypto("bad SPAKE2 message"))?;
        let mut h = Sha256::new();
        h.update(b"peer-link pair 1");
        for part in [hello_i, hello_r] {
            h.update((part.len() as u32).to_be_bytes());
            h.update(part);
        }
        h.update(msg_a);
        h.update(msg_b);
        let transcript: [u8; 32] = h.finalize().into();
        let hk = Hkdf::<Sha256>::new(Some(&transcript), &k);
        k.zeroize();
        let mut confirm_i = [0u8; 32];
        let mut confirm_r = [0u8; 32];
        let mut key = [0u8; 32];
        hk.expand(b"peer-link 1 confirm i", &mut confirm_i).expect("32 bytes is a valid HKDF length");
        hk.expand(b"peer-link 1 confirm r", &mut confirm_r).expect("32 bytes is a valid HKDF length");
        hk.expand(b"peer-link 1 pairing key", &mut key).expect("32 bytes is a valid HKDF length");
        Ok(PairSecrets { role: self.role, transcript, confirm_i, confirm_r, pairing_key: PairingKey(key) })
    }
}

/// Output of a finished SPAKE2 exchange, before confirmation.
pub struct PairSecrets {
    role: PairRole,
    transcript: [u8; 32],
    confirm_i: [u8; 32],
    confirm_r: [u8; 32],
    pairing_key: PairingKey,
}

impl Drop for PairSecrets {
    fn drop(&mut self) {
        self.confirm_i.zeroize();
        self.confirm_r.zeroize();
    }
}

fn mac(key: &[u8; 32], transcript: &[u8; 32]) -> Hmac<Sha256> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(transcript);
    m
}

impl PairSecrets {
    /// The confirmation MAC this side sends.
    pub fn own_confirmation(&self) -> [u8; 32] {
        let key = match self.role {
            PairRole::Initiator => &self.confirm_i,
            PairRole::Responder => &self.confirm_r,
        };
        mac(key, &self.transcript).finalize().into_bytes().into()
    }

    /// Checks the peer's confirmation MAC in constant time.
    pub fn check_peer_confirmation(&self, received: &[u8; 32]) -> Result<(), Error> {
        let key = match self.role {
            PairRole::Initiator => &self.confirm_r,
            PairRole::Responder => &self.confirm_i,
        };
        mac(key, &self.transcript).verify_slice(received).map_err(|_| Error::BadCode)
    }

    /// The long-term key; only meaningful once the peer's confirmation
    /// checked out.
    pub fn pairing_key(&self) -> PairingKey {
        self.pairing_key.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::TestEntropy;

    const I: PeerId = PeerId([1; 16]);
    const R: PeerId = PeerId([2; 16]);

    fn run(code_i: &str, code_r: &str) -> (PairSecrets, PairSecrets) {
        let mut e = TestEntropy::new(7);
        let a = PairStart::new(PairRole::Initiator, &OneTimeCode::parse(code_i).unwrap(), I, R, &mut e);
        let b = PairStart::new(PairRole::Responder, &OneTimeCode::parse(code_r).unwrap(), I, R, &mut e);
        let (ma, mb) = (a.message(), b.message());
        (a.finish(&mb, b"hi", b"hr").unwrap(), b.finish(&ma, b"hi", b"hr").unwrap())
    }

    #[test]
    fn same_code_confirms_both_ways_and_agrees_on_the_key() {
        let (i, r) = run("123456", "123 456");
        r.check_peer_confirmation(&i.own_confirmation()).unwrap();
        i.check_peer_confirmation(&r.own_confirmation()).unwrap();
        assert_eq!(i.pairing_key(), r.pairing_key());
        // The two directions use different MACs (no reflection).
        assert_ne!(i.own_confirmation(), r.own_confirmation());
        assert!(i.check_peer_confirmation(&i.own_confirmation()).is_err());
    }

    #[test]
    fn wrong_code_fails_confirmation_and_keys_differ() {
        let (i, r) = run("123456", "123457");
        assert_eq!(r.check_peer_confirmation(&i.own_confirmation()), Err(Error::BadCode));
        assert_eq!(i.check_peer_confirmation(&r.own_confirmation()), Err(Error::BadCode));
        assert_ne!(i.pairing_key(), r.pairing_key());
    }

    #[test]
    fn transcript_binds_the_hellos() {
        let mut e = TestEntropy::new(9);
        let code = OneTimeCode::parse("000001").unwrap();
        let a = PairStart::new(PairRole::Initiator, &code, I, R, &mut e);
        let b = PairStart::new(PairRole::Responder, &code, I, R, &mut e);
        let (ma, mb) = (a.message(), b.message());
        let i = a.finish(&mb, b"hello i", b"hello r").unwrap();
        let r = b.finish(&ma, b"hello i", b"hello R").unwrap(); // tampered Hello
        assert!(r.check_peer_confirmation(&i.own_confirmation()).is_err());
    }

    #[test]
    fn identities_bind_the_peer_ids() {
        let mut e = TestEntropy::new(3);
        let code = OneTimeCode::parse("424242").unwrap();
        let a = PairStart::new(PairRole::Initiator, &code, I, R, &mut e);
        let b = PairStart::new(PairRole::Responder, &code, I, PeerId([9; 16]), &mut e);
        let (ma, mb) = (a.message(), b.message());
        let i = a.finish(&mb, b"", b"").unwrap();
        let r = b.finish(&ma, b"", b"").unwrap();
        assert!(r.check_peer_confirmation(&i.own_confirmation()).is_err());
    }

    #[test]
    fn wrong_side_message_is_rejected() {
        let mut e = TestEntropy::new(4);
        let code = OneTimeCode::parse("111111").unwrap();
        let a1 = PairStart::new(PairRole::Initiator, &code, I, R, &mut e);
        let a2 = PairStart::new(PairRole::Initiator, &code, I, R, &mut e);
        let m = a2.message();
        assert!(a1.finish(&m, b"", b"").is_err());
    }

    #[test]
    fn codes_are_six_digits_and_parse_strictly() {
        let mut e = TestEntropy::new(11);
        for _ in 0..200 {
            let c = OneTimeCode::generate(&mut e);
            assert_eq!(c.as_str().len(), 6);
            assert!(c.as_str().chars().all(|ch| ch.is_ascii_digit()));
        }
        assert_eq!(OneTimeCode::parse("12-34 56").unwrap().as_str(), "123456");
        assert_eq!(OneTimeCode::parse("123456").unwrap().display(), "123 456");
        for bad in ["12345", "1234567", "12345a", "١٢٣٤٥٦", ""] {
            assert!(OneTimeCode::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(format!("{:?}", OneTimeCode::parse("123456").unwrap()), "OneTimeCode(..)");
    }

    #[test]
    fn rejection_sampling_skips_the_biased_tail() {
        struct Fixed(Vec<[u8; 4]>);
        impl Entropy for Fixed {
            fn fill(&mut self, out: &mut [u8]) {
                out.copy_from_slice(&self.0.remove(0));
            }
        }
        let mut e = Fixed(vec![u32::MAX.to_be_bytes(), 4_294_000_000u32.to_be_bytes(), 1_000_007u32.to_be_bytes()]);
        assert_eq!(OneTimeCode::generate(&mut e).as_str(), "000007");
    }

    #[test]
    fn clones_share_one_attempt_and_close_burns_the_code() {
        let w = PairingWindow::open(OneTimeCode::parse("123456").unwrap(), 0);
        let other = w.clone();
        assert!(other.take_attempt(1).is_ok());
        assert_eq!(w.take_attempt(2), Err(Reason::NotPairing));
        assert!(!w.is_open(3) && !other.is_open(3));
        let closed = PairingWindow::open(OneTimeCode::parse("654321").unwrap(), 0);
        assert_eq!(closed.expires_at_ms(), CODE_LIFETIME_MS);
        closed.clone().close();
        assert_eq!(closed.take_attempt(1), Err(Reason::NotPairing));
    }

    #[test]
    fn window_gives_one_attempt_and_expires() {
        let code = OneTimeCode::parse("123456").unwrap();
        let w = PairingWindow::open(code.clone(), 1_000);
        assert!(w.is_open(1_000));
        assert_eq!(w.take_attempt(2_000).unwrap(), code);
        assert_eq!(w.take_attempt(2_001), Err(Reason::NotPairing));
        let late = PairingWindow::open(code, 0);
        assert!(!late.is_open(CODE_LIFETIME_MS));
        assert_eq!(late.take_attempt(CODE_LIFETIME_MS), Err(Reason::NotPairing));
    }
}
