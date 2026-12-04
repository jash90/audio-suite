//! Paired peers and their keys behind the [`KeyStore`] trait
//! (`docs/m8-spec.md`, section 5.3). macOS keeps them in the keychain
//! ([`crate::keychain`], feature `keychain`, on macOS and iOS; re-exported
//! as `macos::keychain` types); tests use [`MemoryKeyStore`].

use std::collections::BTreeMap;
use std::sync::Mutex;

use zeroize::Zeroize;

use crate::codec::{Reader, Writer};
use crate::message::{truncate_name, MAX_NAME_BYTES};
use crate::{Error, PeerId};

/// The 32-byte long-term key two peers share after pairing. Wiped on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingKey(pub [u8; 32]);

impl Drop for PairingKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for PairingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairingKey(..)")
    }
}

/// One paired peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRecord {
    pub id: PeerId,
    pub name: String,
    pub key: PairingKey,
}

const RECORD_VERSION: u8 = 1;

impl PeerRecord {
    /// Storage form: version byte, id, key, name.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u8(RECORD_VERSION).bytes(&self.id.0).bytes(&self.key.0).str(truncate_name(&self.name));
        w.buf
    }

    pub fn from_bytes(data: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(data);
        if r.u8()? != RECORD_VERSION {
            return Err(Error::Malformed("unknown peer record version"));
        }
        let id = PeerId(r.array()?);
        let key = PairingKey(r.array()?);
        let name = r.str(MAX_NAME_BYTES)?;
        r.finish()?;
        Ok(PeerRecord { id, name, key })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "key store: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

/// This computer's identity and its paired peers.
pub trait KeyStore: Send + Sync {
    /// The own peer id, if one was saved.
    fn local_id(&self) -> Result<Option<PeerId>, StoreError>;
    fn set_local_id(&self, id: PeerId) -> Result<(), StoreError>;
    fn peers(&self) -> Result<Vec<PeerRecord>, StoreError>;
    fn peer(&self, id: PeerId) -> Result<Option<PeerRecord>, StoreError>;
    /// Adds or replaces the record for `record.id`.
    fn put_peer(&self, record: &PeerRecord) -> Result<(), StoreError>;
    fn remove_peer(&self, id: PeerId) -> Result<(), StoreError>;
}

/// Returns the saved local id or creates and saves a new random one.
pub fn local_id_or_create(store: &dyn KeyStore, entropy: &mut dyn crate::Entropy) -> Result<PeerId, StoreError> {
    if let Some(id) = store.local_id()? {
        return Ok(id);
    }
    let mut id = [0u8; 16];
    entropy.fill(&mut id);
    store.set_local_id(PeerId(id))?;
    Ok(PeerId(id))
}

/// Process-local store for tests and dry runs.
#[derive(Default)]
pub struct MemoryKeyStore {
    inner: Mutex<(Option<PeerId>, BTreeMap<PeerId, PeerRecord>)>,
}

impl MemoryKeyStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyStore for MemoryKeyStore {
    fn local_id(&self) -> Result<Option<PeerId>, StoreError> {
        Ok(self.inner.lock().unwrap().0)
    }
    fn set_local_id(&self, id: PeerId) -> Result<(), StoreError> {
        self.inner.lock().unwrap().0 = Some(id);
        Ok(())
    }
    fn peers(&self) -> Result<Vec<PeerRecord>, StoreError> {
        Ok(self.inner.lock().unwrap().1.values().cloned().collect())
    }
    fn peer(&self, id: PeerId) -> Result<Option<PeerRecord>, StoreError> {
        Ok(self.inner.lock().unwrap().1.get(&id).cloned())
    }
    fn put_peer(&self, record: &PeerRecord) -> Result<(), StoreError> {
        self.inner.lock().unwrap().1.insert(record.id, record.clone());
        Ok(())
    }
    fn remove_peer(&self, id: PeerId) -> Result<(), StoreError> {
        self.inner.lock().unwrap().1.remove(&id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::TestEntropy;

    #[test]
    fn records_round_trip_and_reject_damage() {
        let r = PeerRecord { id: PeerId([1; 16]), name: "Desk Mac".into(), key: PairingKey([2; 32]) };
        let bytes = r.to_bytes();
        assert_eq!(PeerRecord::from_bytes(&bytes).unwrap(), r);
        let mut bad = bytes.clone();
        bad[0] = 9;
        assert!(PeerRecord::from_bytes(&bad).is_err());
        assert!(PeerRecord::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        assert_eq!(format!("{:?}", r.key), "PairingKey(..)");
    }

    #[test]
    fn memory_store_and_local_id() {
        let s = MemoryKeyStore::new();
        let mut e = TestEntropy::new(1);
        let id = local_id_or_create(&s, &mut e).unwrap();
        assert_eq!(local_id_or_create(&s, &mut e).unwrap(), id);
        let r = PeerRecord { id: PeerId([3; 16]), name: "A".into(), key: PairingKey([4; 32]) };
        s.put_peer(&r).unwrap();
        assert_eq!(s.peer(r.id).unwrap(), Some(r.clone()));
        assert_eq!(s.peers().unwrap().len(), 1);
        s.remove_peer(r.id).unwrap();
        assert!(s.peers().unwrap().is_empty());
    }
}
