//! Pairing keys in the Apple keychain (the login keychain on macOS, the
//! keychain on iOS): generic password items, service `audio-suite.peer-link`,
//! account `peer:<hex id>` (record) and `self` (own peer id).
//! `docs/m8-spec.md`, section 5.3. Security.framework only, so that it
//! compiles for iOS too (feature `keychain`); the macOS module re-exports
//! it.

use crate::store::{KeyStore, PeerRecord, StoreError};
use crate::PeerId;

pub const KEYCHAIN_SERVICE: &str = "audio-suite.peer-link";
const SELF_ACCOUNT: &str = "self";
const PEER_PREFIX: &str = "peer:";

/// Generic-password operations for one service.
pub trait KeychainBackend: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, StoreError>;
    fn set(&self, account: &str, data: &[u8]) -> Result<(), StoreError>;
    fn delete(&self, account: &str) -> Result<(), StoreError>;
    fn accounts(&self) -> Result<Vec<String>, StoreError>;
}

/// [`KeyStore`] over a [`KeychainBackend`].
pub struct KeychainStore<B> {
    backend: B,
}

impl<B: KeychainBackend> KeychainStore<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }
}

impl KeychainStore<SystemKeychain> {
    /// The system keychain (the login keychain on macOS), service
    /// [`KEYCHAIN_SERVICE`].
    pub fn system() -> Self {
        Self::new(SystemKeychain { service: KEYCHAIN_SERVICE.to_owned() })
    }
}

fn peer_account(id: PeerId) -> String {
    format!("{PEER_PREFIX}{}", id.to_hex())
}

fn decode(data: &[u8]) -> Result<PeerRecord, StoreError> {
    PeerRecord::from_bytes(data).map_err(|e| StoreError(format!("damaged peer record: {e}")))
}

impl<B: KeychainBackend> KeyStore for KeychainStore<B> {
    fn local_id(&self) -> Result<Option<PeerId>, StoreError> {
        match self.backend.get(SELF_ACCOUNT)? {
            None => Ok(None),
            Some(data) => {
                let id: [u8; 16] = data.as_slice().try_into().map_err(|_| StoreError("damaged own id".into()))?;
                Ok(Some(PeerId(id)))
            }
        }
    }

    fn set_local_id(&self, id: PeerId) -> Result<(), StoreError> {
        self.backend.set(SELF_ACCOUNT, &id.0)
    }

    fn peers(&self) -> Result<Vec<PeerRecord>, StoreError> {
        let mut out = Vec::new();
        for account in self.backend.accounts()? {
            if account.starts_with(PEER_PREFIX) {
                if let Some(data) = self.backend.get(&account)? {
                    out.push(decode(&data)?);
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    fn peer(&self, id: PeerId) -> Result<Option<PeerRecord>, StoreError> {
        self.backend.get(&peer_account(id))?.map(|d| decode(&d)).transpose()
    }

    fn put_peer(&self, record: &PeerRecord) -> Result<(), StoreError> {
        self.backend.set(&peer_account(record.id), &record.to_bytes())
    }

    fn remove_peer(&self, id: PeerId) -> Result<(), StoreError> {
        self.backend.delete(&peer_account(id))
    }
}

/// The real keychain through `security-framework`.
pub struct SystemKeychain {
    service: String,
}

/// `errSecItemNotFound`.
const ITEM_NOT_FOUND: i32 = -25300;

fn store_error(e: security_framework::base::Error) -> StoreError {
    StoreError(format!("keychain error {}: {e}", e.code()))
}

impl KeychainBackend for SystemKeychain {
    fn get(&self, account: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match security_framework::passwords::get_generic_password(&self.service, account) {
            Ok(data) => Ok(Some(data)),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(store_error(e)),
        }
    }

    fn set(&self, account: &str, data: &[u8]) -> Result<(), StoreError> {
        security_framework::passwords::set_generic_password(&self.service, account, data).map_err(store_error)
    }

    fn delete(&self, account: &str) -> Result<(), StoreError> {
        match security_framework::passwords::delete_generic_password(&self.service, account) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(()),
            Err(e) => Err(store_error(e)),
        }
    }

    fn accounts(&self) -> Result<Vec<String>, StoreError> {
        use security_framework::item::{ItemClass, ItemSearchOptions, Limit};
        let results = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(&self.service)
            .load_attributes(true)
            .limit(Limit::All)
            .search();
        match results {
            Ok(results) => Ok(results.iter().filter_map(|r| r.simplify_dict()).filter_map(|d| d.get("acct").cloned()).collect()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(Vec::new()),
            Err(e) => Err(store_error(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::*;
    use crate::store::PairingKey;

    #[derive(Default)]
    struct MemoryBackend(Mutex<BTreeMap<String, Vec<u8>>>);

    impl KeychainBackend for MemoryBackend {
        fn get(&self, account: &str) -> Result<Option<Vec<u8>>, StoreError> {
            Ok(self.0.lock().unwrap().get(account).cloned())
        }
        fn set(&self, account: &str, data: &[u8]) -> Result<(), StoreError> {
            self.0.lock().unwrap().insert(account.to_owned(), data.to_vec());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), StoreError> {
            self.0.lock().unwrap().remove(account);
            Ok(())
        }
        fn accounts(&self) -> Result<Vec<String>, StoreError> {
            Ok(self.0.lock().unwrap().keys().cloned().collect())
        }
    }

    #[test]
    fn records_and_own_id_live_under_their_accounts() {
        let store = KeychainStore::new(MemoryBackend::default());
        assert_eq!(store.local_id().unwrap(), None);
        store.set_local_id(PeerId([1; 16])).unwrap();
        assert_eq!(store.local_id().unwrap(), Some(PeerId([1; 16])));
        let b = PeerRecord { id: PeerId([0xbb; 16]), name: "Studio".into(), key: PairingKey([2; 32]) };
        let a = PeerRecord { id: PeerId([0xaa; 16]), name: "Desk".into(), key: PairingKey([3; 32]) };
        store.put_peer(&b).unwrap();
        store.put_peer(&a).unwrap();
        let accounts = store.backend.accounts().unwrap();
        assert!(accounts.contains(&format!("peer:{}", "bb".repeat(16))));
        assert!(accounts.contains(&"self".to_owned()));
        // The own id is not a peer; peers come back sorted by name.
        assert_eq!(store.peers().unwrap(), vec![a.clone(), b.clone()]);
        assert_eq!(store.peer(b.id).unwrap(), Some(b.clone()));
        store.remove_peer(b.id).unwrap();
        assert_eq!(store.peers().unwrap(), vec![a]);
        assert_eq!(store.peer(b.id).unwrap(), None);
    }

    #[test]
    fn damaged_items_are_errors_not_panics() {
        let backend = MemoryBackend::default();
        backend.set("self", &[1, 2, 3]).unwrap();
        backend.set(&peer_account(PeerId([4; 16])), &[9, 9]).unwrap();
        let store = KeychainStore::new(backend);
        assert!(store.local_id().is_err());
        assert!(store.peers().is_err());
        assert!(store.peer(PeerId([4; 16])).is_err());
    }
}
