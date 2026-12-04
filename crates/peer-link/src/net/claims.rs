//! One handoff per device across all sessions of a node: a handoff
//! manager guards its own session only, so two sessions (two peers, or an
//! old session still rolling back next to its replacement) share this.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::DeviceAddress;

/// Which session (by owner number) works on which device.
#[derive(Debug, Clone, Default)]
pub struct DeviceClaims(Arc<Mutex<BTreeMap<DeviceAddress, u64>>>);

impl DeviceClaims {
    pub fn new() -> Self {
        Self::default()
    }

    fn map(&self) -> MutexGuard<'_, BTreeMap<DeviceAddress, u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Claims `address` for `owner`; true when it is free or already
    /// `owner`'s.
    pub fn try_claim(&self, address: DeviceAddress, owner: u64) -> bool {
        let mut map = self.map();
        match map.get(&address) {
            Some(&holder) => holder == owner,
            None => {
                map.insert(address, owner);
                true
            }
        }
    }

    /// Frees `address` if `owner` holds it.
    pub fn release(&self, address: DeviceAddress, owner: u64) {
        let mut map = self.map();
        if map.get(&address) == Some(&owner) {
            map.remove(&address);
        }
    }

    pub fn is_claimed(&self, address: DeviceAddress) -> bool {
        self.map().contains_key(&address)
    }
}

/// Which session (by owner number) keeps a device from connecting here
/// after a phone handoff released it (`docs/phone-handoff.md`, section
/// 6.2). A hold-off outlives its session's link, since that session's
/// thread finishes it; so a new session that gets a request for the
/// device must be able to end it.
#[derive(Debug, Clone, Default)]
pub struct HoldOffs(Arc<Mutex<BTreeMap<DeviceAddress, u64>>>);

impl HoldOffs {
    pub fn new() -> Self {
        Self::default()
    }

    fn map(&self) -> MutexGuard<'_, BTreeMap<DeviceAddress, u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `owner` holds `address` off; false when another session does.
    pub fn set(&self, address: DeviceAddress, owner: u64) -> bool {
        let mut map = self.map();
        match map.get(&address) {
            Some(&holder) => holder == owner,
            None => {
                map.insert(address, owner);
                true
            }
        }
    }

    /// True while `owner` is the one holding `address` off.
    pub fn is_ours(&self, address: DeviceAddress, owner: u64) -> bool {
        self.map().get(&address) == Some(&owner)
    }

    /// True while any session holds `address` off.
    pub fn is_held_off(&self, address: DeviceAddress) -> bool {
        self.map().contains_key(&address)
    }

    /// Ends the hold-off of `address`, whoever holds it; true when there
    /// was one.
    pub fn take_any(&self, address: DeviceAddress) -> bool {
        self.map().remove(&address).is_some()
    }

    /// Ends the hold-off of `address` if `owner` holds it.
    pub fn release(&self, address: DeviceAddress, owner: u64) {
        let mut map = self.map();
        if map.get(&address) == Some(&owner) {
            map.remove(&address);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_owner_per_device() {
        let a = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x01]);
        let claims = DeviceClaims::new();
        let shared = claims.clone();
        assert!(claims.try_claim(a, 1));
        assert!(claims.try_claim(a, 1), "the owner may claim again");
        assert!(!shared.try_claim(a, 2));
        shared.release(a, 2);
        assert!(claims.is_claimed(a), "only the owner releases");
        claims.release(a, 1);
        assert!(shared.try_claim(a, 2));
    }

    #[test]
    fn a_hold_off_belongs_to_one_session_until_any_session_ends_it() {
        let a = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x01]);
        let holds = HoldOffs::new();
        let shared = holds.clone();
        assert!(holds.set(a, 1));
        assert!(shared.is_held_off(a));
        assert!(!shared.set(a, 2), "one session at a time");
        assert!(holds.is_ours(a, 1) && !shared.is_ours(a, 2));
        shared.release(a, 2);
        assert!(holds.is_ours(a, 1), "only the holder releases");
        // A new request on another session ends the old hold-off.
        assert!(shared.take_any(a));
        assert!(!holds.is_ours(a, 1));
        assert!(!shared.take_any(a));
        assert!(!holds.is_held_off(a));
        assert!(shared.set(a, 2));
        shared.release(a, 2);
        assert!(!holds.is_ours(a, 2));
        assert!(!holds.is_held_off(a));
    }
}
