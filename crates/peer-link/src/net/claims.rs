//! One handoff per device across all sessions of a node: a handoff
//! manager guards its own session only, so two sessions (two peers, or an
//! old session still rolling back next to its replacement) share this.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::{DeviceAddress, HandoffId, PeerId};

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

/// Who keeps a device from connecting here after a phone handoff
/// released it: the session (by its serial), the peer that asked and its
/// request id. A report of the peer names the request, so it can be
/// served by whatever session receives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldOff {
    pub owner: u64,
    pub peer: PeerId,
    pub request: HandoffId,
}

/// Which session keeps which device from connecting here after a phone
/// handoff released it (`docs/phone-handoff.md`, section 6.2). A hold-off
/// outlives its session's link, since that session's thread finishes it;
/// so a newer session must be able to end it, and to serve the peer's
/// report for it.
#[derive(Debug, Clone, Default)]
pub struct HoldOffs(Arc<Mutex<BTreeMap<DeviceAddress, HeldOff>>>);

impl HoldOffs {
    pub fn new() -> Self {
        Self::default()
    }

    fn map(&self) -> MutexGuard<'_, BTreeMap<DeviceAddress, HeldOff>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Session `held.owner` holds `address` off (replacing what it held
    /// there before); false when another session does.
    pub fn set(&self, address: DeviceAddress, held: HeldOff) -> bool {
        let mut map = self.map();
        match map.get(&address) {
            Some(current) => current.owner == held.owner,
            None => {
                map.insert(address, held);
                true
            }
        }
    }

    /// Replaces what `owner` holds `address` off with; false when another
    /// session holds it.
    pub fn replace(&self, address: DeviceAddress, held: HeldOff) -> bool {
        let mut map = self.map();
        if map.get(&address).is_some_and(|current| current.owner == held.owner) {
            map.insert(address, held);
            true
        } else {
            false
        }
    }

    /// Who holds `address` off.
    pub fn get(&self, address: DeviceAddress) -> Option<HeldOff> {
        self.map().get(&address).copied()
    }

    /// True while `owner` is the one holding `address` off.
    pub fn is_ours(&self, address: DeviceAddress, owner: u64) -> bool {
        self.map().get(&address).is_some_and(|held| held.owner == owner)
    }

    /// True while any session holds `address` off.
    pub fn is_held_off(&self, address: DeviceAddress) -> bool {
        self.map().contains_key(&address)
    }

    /// Ends the hold-off of `address`, whoever holds it; what was held.
    pub fn take_any(&self, address: DeviceAddress) -> Option<HeldOff> {
        self.map().remove(&address)
    }

    /// Ends every hold-off that `peer` asked for: the peer was
    /// forgotten, and must not keep devices away from this computer. How
    /// many ended.
    pub fn forget_peer(&self, peer: PeerId) -> usize {
        let mut map = self.map();
        let before = map.len();
        map.retain(|_, held| held.peer != peer);
        before - map.len()
    }

    /// Ends the hold-off of `address` if `owner` holds it.
    pub fn release(&self, address: DeviceAddress, owner: u64) {
        let mut map = self.map();
        if map.get(&address).is_some_and(|held| held.owner == owner) {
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
        let phone = PeerId([0x30; 16]);
        let by = |owner: u64, request: u8| HeldOff { owner, peer: phone, request: HandoffId([request; 16]) };
        let holds = HoldOffs::new();
        let shared = holds.clone();
        assert!(holds.set(a, by(1, 0xa1)));
        assert!(shared.is_held_off(a));
        assert_eq!(shared.get(a), Some(by(1, 0xa1)), "the request and the peer are on record for a later report");
        assert!(!shared.set(a, by(2, 0xa2)), "one session at a time");
        assert!(!shared.replace(a, by(2, 0xa2)), "only the holder replaces");
        assert!(shared.replace(a, by(1, 0xa3)));
        assert_eq!(shared.get(a), Some(by(1, 0xa3)));
        assert!(holds.is_ours(a, 1) && !shared.is_ours(a, 2));
        shared.release(a, 2);
        assert!(holds.is_ours(a, 1), "only the holder releases");
        // A new request on another session ends the old hold-off.
        assert_eq!(shared.take_any(a), Some(by(1, 0xa3)));
        assert!(!holds.is_ours(a, 1));
        assert_eq!(shared.take_any(a), None);
        assert!(!holds.is_held_off(a));
        assert!(shared.set(a, by(2, 0xa2)));
        shared.release(a, 2);
        assert!(!holds.is_ours(a, 2));
        assert!(!holds.is_held_off(a));
        // Forgetting the peer ends its hold-offs, and only theirs.
        let b = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x02]);
        let mac = PeerId([0x10; 16]);
        assert!(holds.set(a, by(1, 0xb1)));
        assert!(holds.set(b, HeldOff { owner: 3, peer: mac, request: HandoffId([0xb2; 16]) }));
        assert_eq!(holds.forget_peer(phone), 1);
        assert!(!holds.is_held_off(a));
        assert!(holds.is_ours(b, 3), "another peer's hold-off stays");
        assert_eq!(holds.forget_peer(phone), 0);
    }
}
