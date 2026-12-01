//! Path failover between the local path and a peer's remote addresses
//! (Swift `PathFailover.swift`).
//!
//! Which concrete path reaches one peer: the local one (a Bonjour endpoint,
//! re-resolved on every connection) or one of the peer's remote addresses
//! (its tailnet IPs learnt while on the same LAN, or a typed-in address).
//! Pure state machine shared by both apps: the Mac uses it for the audio
//! target of a receiver, the phone for the control connection to a Mac.
//! Time (`now`, seconds) is passed in by the caller.
//!
//! Rules:
//! - Preference order: local (while available), then the remote addresses
//!   in the given order. Local is preferred whenever both work.
//! - `path_failed` (keepalive timeout / connection failure on the current
//!   path) marks it failed and moves to the next usable candidate. A failed
//!   remote is usable again after `remote_retry`; a failed local only after
//!   fresh evidence that the LAN works: the local endpoint re-appearing
//!   (`set_local_available` false → true), or `local_evidence` once the
//!   backoff since the failure has passed (`local_retry`, doubling per
//!   consecutive local failure up to `max_local_retry`).
//! - With nothing usable, the candidate that failed longest ago is retried
//!   (with no candidate at all: local), so the owner keeps trying.
//! - Losing the local endpoint does not abandon a current local path by
//!   itself; the keepalive timeout decides.
//! - `path_alive` clears the failure record of the current path.

use std::collections::{HashMap, HashSet};

use crate::trust::trim_whitespaces;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Path {
    Local,
    Remote(String),
}

impl Path {
    pub fn is_remote(&self) -> bool {
        matches!(self, Path::Remote(_))
    }

    pub fn remote_address(&self) -> Option<&str> {
        match self {
            Path::Remote(address) => Some(address),
            Path::Local => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Failure {
    at: f64,
    count: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathFailover {
    remote_retry: f64,
    local_retry: f64,
    max_local_retry: f64,
    current: Option<Path>,
    local_available: bool,
    remote_addresses: Vec<String>,
    failures: HashMap<Path, Failure>,
    /// Consecutive local failures carried across an evidence-triggered retry.
    local_failure_count: u32,
}

impl PathFailover {
    pub const DEFAULT_REMOTE_RETRY: f64 = 15.0;
    pub const DEFAULT_LOCAL_RETRY: f64 = 10.0;
    pub const DEFAULT_MAX_LOCAL_RETRY: f64 = 300.0;

    /// With the default retry intervals.
    pub fn new(local_available: bool, remote_addresses: &[&str], now: f64) -> Self {
        Self::with_retries(
            local_available,
            remote_addresses,
            now,
            Self::DEFAULT_REMOTE_RETRY,
            Self::DEFAULT_LOCAL_RETRY,
            Self::DEFAULT_MAX_LOCAL_RETRY,
        )
    }

    pub fn with_retries(
        local_available: bool,
        remote_addresses: &[&str],
        now: f64,
        remote_retry: f64,
        local_retry: f64,
        max_local_retry: f64,
    ) -> Self {
        let mut failover = PathFailover {
            remote_retry,
            local_retry,
            max_local_retry,
            current: None,
            local_available,
            remote_addresses: Self::deduplicated(remote_addresses),
            failures: HashMap::new(),
            local_failure_count: 0,
        };
        failover.reselect(now, None);
        failover
    }

    pub fn remote_retry(&self) -> f64 {
        self.remote_retry
    }

    pub fn local_retry(&self) -> f64 {
        self.local_retry
    }

    pub fn max_local_retry(&self) -> f64 {
        self.max_local_retry
    }

    pub fn current(&self) -> Option<&Path> {
        self.current.as_ref()
    }

    pub fn local_available(&self) -> bool {
        self.local_available
    }

    pub fn remote_addresses(&self) -> &[String] {
        &self.remote_addresses
    }

    /// Candidates in preference order.
    pub fn candidates(&self) -> Vec<Path> {
        let mut list = Vec::with_capacity(self.remote_addresses.len() + 1);
        if self.local_available {
            list.push(Path::Local);
        }
        list.extend(self.remote_addresses.iter().cloned().map(Path::Remote));
        list
    }

    pub fn is_local_failed(&self) -> bool {
        self.failures.contains_key(&Path::Local)
    }

    // MARK: - Inputs

    pub fn set_local_available(&mut self, available: bool, now: f64) {
        if available == self.local_available {
            return;
        }
        self.local_available = available;
        if available {
            // A fresh announcement is evidence the LAN path is back.
            self.failures.remove(&Path::Local);
            self.local_failure_count = 0;
            if self.current != Some(Path::Local) {
                self.reselect(now, None);
            }
        } else if self.current.is_none() {
            self.reselect(now, None);
        }
    }

    pub fn set_remote_addresses(&mut self, addresses: &[&str], now: f64) {
        let list = Self::deduplicated(addresses);
        if list == self.remote_addresses {
            return;
        }
        self.remote_addresses = list;
        let remote = &self.remote_addresses;
        self.failures.retain(|path, _| match path {
            Path::Remote(address) => remote.contains(address),
            Path::Local => true,
        });
        let current_gone = matches!(&self.current, Some(Path::Remote(address)) if !self.remote_addresses.contains(address));
        if current_gone
            || self.current.is_none()
            || (self.current == Some(Path::Local) && !self.local_available)
        {
            self.reselect(now, None);
        }
    }

    /// A level signal that the LAN path works (e.g. the peer's control
    /// connection comes from a LAN address). Switches back to local once the
    /// backoff since the last local failure has passed.
    pub fn local_evidence(&mut self, now: f64) {
        if !self.local_available || !self.current.as_ref().is_some_and(Path::is_remote) {
            return;
        }
        let Some(failure) = self.failures.get(&Path::Local).copied() else { return };
        if now - failure.at < self.local_backoff(failure.count) {
            return;
        }
        // Keep the count: a repeated failure backs off further.
        self.failures.remove(&Path::Local);
        self.local_failure_count = failure.count;
        self.reselect(now, None);
    }

    /// The current path timed out or failed.
    pub fn path_failed(&mut self, now: f64) {
        let Some(current) = self.current.clone() else {
            self.reselect(now, None);
            return;
        };
        let previous_count = match self.failures.get(&current) {
            Some(failure) => failure.count,
            None if current == Path::Local => self.local_failure_count,
            None => 0,
        };
        self.failures.insert(current.clone(), Failure { at: now, count: previous_count + 1 });
        self.reselect(now, Some(&current));
    }

    /// Traffic confirmed on the current path.
    pub fn path_alive(&mut self, _now: f64) {
        let Some(current) = self.current.clone() else { return };
        self.failures.remove(&current);
        if current == Path::Local {
            self.local_failure_count = 0;
        }
    }

    /// Re-evaluates time-based rules (a failed remote becoming usable).
    pub fn tick(&mut self, now: f64) {
        if self.current.is_none() {
            self.reselect(now, None);
        }
    }

    // MARK: - Selection

    fn local_backoff(&self, count: u32) -> f64 {
        let exponent = count.saturating_sub(1).min(16);
        (self.local_retry * 2f64.powi(exponent as i32)).min(self.max_local_retry)
    }

    fn is_usable(&self, path: &Path, now: f64) -> bool {
        let Some(failure) = self.failures.get(path) else { return true };
        match path {
            Path::Local => false, // only evidence clears it
            Path::Remote(_) => now - failure.at >= self.remote_retry,
        }
    }

    fn reselect(&mut self, now: f64, failed: Option<&Path>) {
        let candidates = self.candidates();
        if let Some(usable) = candidates.iter().find(|&path| self.is_usable(path, now) && Some(path) != failed) {
            self.current = Some(usable.clone());
            return;
        }
        // Nothing usable: retry the one that failed longest ago, preferring
        // anything but the path that just failed.
        let others: Vec<&Path> = candidates.iter().filter(|&path| Some(path) != failed).collect();
        let pool: Vec<&Path> = if others.is_empty() { candidates.iter().collect() } else { others };
        let failed_at = |path: &Path| self.failures.get(path).map_or(f64::NEG_INFINITY, |f| f.at);
        // Swift `min(by:)` keeps the first of equal minima.
        let mut oldest: Option<&Path> = None;
        for path in pool {
            if oldest.map_or(true, |best| failed_at(path) < failed_at(best)) {
                oldest = Some(path);
            }
        }
        self.current = Some(oldest.cloned().unwrap_or(Path::Local));
    }

    fn deduplicated(addresses: &[&str]) -> Vec<String> {
        let mut seen = HashSet::new();
        addresses
            .iter()
            .map(|address| trim_whitespaces(address))
            .filter(|trimmed| !trimmed.is_empty() && seen.insert(trimmed.to_string()))
            .map(str::to_owned)
            .collect()
    }
}
