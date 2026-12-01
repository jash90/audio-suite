//! Session keys and the sealed record layer (`docs/m8-spec.md`, sections
//! 4.2 and 5.2): HKDF-SHA256 from the pairing key and both `Hello`s (each
//! carries a fresh nonce), one ChaCha20-Poly1305 key and IV per direction,
//! nonce = IV XOR sequence number (RFC 8446, section 5.3), strictly
//! increasing sequence numbers.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::store::PairingKey;
use crate::Error;

pub const RECORD_PLAIN: u8 = 0x01;
pub const RECORD_SEALED: u8 = 0x02;
const TAG_BYTES: usize = 16;

/// Which end of the TCP connection this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Initiator,
    Responder,
}

struct DirectionKey {
    cipher: ChaCha20Poly1305,
    iv: [u8; 12],
}

fn direction_key(hk: &Hkdf<Sha256>, info: &[u8]) -> DirectionKey {
    let mut okm = [0u8; 44];
    hk.expand(info, &mut okm).expect("44 bytes is a valid HKDF length");
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&okm[..32]));
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&okm[32..]);
    okm.zeroize();
    DirectionKey { cipher, iv }
}

fn nonce(iv: &[u8; 12], seq: u64) -> [u8; 12] {
    let mut n = *iv;
    for (slot, b) in n[4..].iter_mut().zip(seq.to_be_bytes()) {
        *slot ^= b;
    }
    n
}

fn aad(version: u8, seq: u64) -> [u8; 19] {
    let mut a = [0u8; 19];
    a[..9].copy_from_slice(b"peer-link");
    a[9] = version;
    a[10] = RECORD_SEALED;
    a[11..].copy_from_slice(&seq.to_be_bytes());
    a
}

/// Both directions of an established session.
pub struct SessionCipher {
    version: u8,
    send: DirectionKey,
    recv: DirectionKey,
    send_seq: u64,
    recv_seq: u64,
}

impl SessionCipher {
    /// `hello_i`/`hello_r`: the encoded `Hello` messages as sent.
    pub fn derive(key: &PairingKey, side: Side, version: u8, hello_i: &[u8], hello_r: &[u8]) -> Self {
        let mut h = Sha256::new();
        h.update(b"peer-link session 1");
        for part in [hello_i, hello_r] {
            h.update((part.len() as u32).to_be_bytes());
            h.update(part);
        }
        let salt: [u8; 32] = h.finalize().into();
        let hk = Hkdf::<Sha256>::new(Some(&salt), &key.0);
        let i2r = direction_key(&hk, b"peer-link 1 i->r");
        let r2i = direction_key(&hk, b"peer-link 1 r->i");
        let (send, recv) = match side {
            Side::Initiator => (i2r, r2i),
            Side::Responder => (r2i, i2r),
        };
        Self { version, send, recv, send_seq: 0, recv_seq: 0 }
    }

    /// Seals one message into a record.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        let seq = self.send_seq;
        if seq == u64::MAX {
            return Err(Error::Crypto("send sequence exhausted"));
        }
        let ct = self
            .send
            .cipher
            .encrypt(Nonce::from_slice(&nonce(&self.send.iv, seq)), Payload { msg: plaintext, aad: &aad(self.version, seq) })
            .map_err(|_| Error::Crypto("seal failed"))?;
        self.send_seq += 1;
        let mut record = Vec::with_capacity(9 + ct.len());
        record.push(RECORD_SEALED);
        record.extend_from_slice(&seq.to_be_bytes());
        record.extend_from_slice(&ct);
        Ok(record)
    }

    /// Opens one sealed record. The sequence number must be exactly the
    /// next expected one; a failure poisons nothing but the caller must
    /// close the connection.
    pub fn open(&mut self, record: &[u8]) -> Result<Vec<u8>, Error> {
        if record.len() < 9 + TAG_BYTES || record[0] != RECORD_SEALED {
            return Err(Error::Malformed("short sealed record"));
        }
        let mut s = [0u8; 8];
        s.copy_from_slice(&record[1..9]);
        let seq = u64::from_be_bytes(s);
        if seq != self.recv_seq || seq == u64::MAX {
            return Err(Error::Crypto("unexpected sequence number"));
        }
        let pt = self
            .recv
            .cipher
            .decrypt(Nonce::from_slice(&nonce(&self.recv.iv, seq)), Payload { msg: &record[9..], aad: &aad(self.version, seq) })
            .map_err(|_| Error::Crypto("authentication failed"))?;
        self.recv_seq += 1;
        Ok(pt)
    }

    #[cfg(test)]
    pub(crate) fn force_send_seq(&mut self, seq: u64) {
        self.send_seq = seq;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(hello_i: &[u8], hello_r: &[u8]) -> (SessionCipher, SessionCipher) {
        let key = PairingKey([3; 32]);
        (SessionCipher::derive(&key, Side::Initiator, 1, hello_i, hello_r), SessionCipher::derive(&key, Side::Responder, 1, hello_i, hello_r))
    }

    #[test]
    fn records_flow_both_ways() {
        let (mut i, mut r) = pair(b"hi", b"hr");
        for n in 0..5u8 {
            let rec = i.seal(&[n; 10]).unwrap();
            assert_eq!(r.open(&rec).unwrap(), vec![n; 10]);
            let back = r.seal(b"ok").unwrap();
            assert_eq!(i.open(&back).unwrap(), b"ok");
        }
    }

    #[test]
    fn in_session_replay_and_reorder_are_rejected() {
        let (mut i, mut r) = pair(b"hi", b"hr");
        let first = i.seal(b"one").unwrap();
        let second = i.seal(b"two").unwrap();
        assert!(r.open(&second).is_err(), "skipping ahead");
        r.open(&first).unwrap();
        assert!(r.open(&first).is_err(), "replay");
        r.open(&second).unwrap();
    }

    #[test]
    fn old_session_records_do_not_open_in_a_new_session() {
        let (mut old_i, _) = pair(b"hello i nonce 1", b"hello r nonce 1");
        let (_, mut new_r) = pair(b"hello i nonce 2", b"hello r nonce 2");
        let recorded = old_i.seal(b"take keyboard").unwrap();
        assert_eq!(new_r.open(&recorded), Err(Error::Crypto("authentication failed")));
    }

    #[test]
    fn reflected_records_do_not_open() {
        let (mut i, _) = pair(b"hi", b"hr");
        let rec = i.seal(b"mine").unwrap();
        assert!(i.open(&rec).is_err());
    }

    #[test]
    fn tampering_anywhere_is_detected() {
        let (mut i, mut r) = pair(b"hi", b"hr");
        let rec = i.seal(b"payload").unwrap();
        for pos in 1..rec.len() {
            let mut bad = rec.clone();
            bad[pos] ^= 0x01;
            let mut fresh_r = pair(b"hi", b"hr").1;
            assert!(fresh_r.open(&bad).is_err(), "byte {pos}");
        }
        r.open(&rec).unwrap();
        assert!(r.open(&[RECORD_SEALED; 5]).is_err());
    }

    #[test]
    fn different_keys_do_not_interoperate() {
        let mut i = SessionCipher::derive(&PairingKey([1; 32]), Side::Initiator, 1, b"a", b"b");
        let mut r = SessionCipher::derive(&PairingKey([2; 32]), Side::Responder, 1, b"a", b"b");
        assert!(r.open(&i.seal(b"x").unwrap()).is_err());
    }

    #[test]
    fn sequence_exhaustion_closes() {
        let (mut i, _) = pair(b"hi", b"hr");
        i.force_send_seq(u64::MAX);
        assert!(i.seal(b"x").is_err());
    }
}
