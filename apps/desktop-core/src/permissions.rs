//! Privacy permissions macOS reports only indirectly (Swift Sender:
//! `ControlServer.isPolicyDenied` and `FrameConverter.onCaptureStalled`):
//!
//! - **Local Network**: a denied grant makes the Bonjour registration fail
//!   with `kDNSServiceErr_PolicyDenied` (-65570, `dns_sd.h`); the discovery
//!   backend puts the raw code in its error, so a sender start that fails
//!   with it says why.
//! - **System Audio Recording**: a denied grant gives an all-zero capture.
//!   Silence is normal when nothing plays, so it counts only while an app
//!   plays to "iPhone (Mac Audio Bridge)" (`DeviceIsRunningSomewhere`) and
//!   nothing audible arrived for [`RECORDING_GRACE`] seconds of the run.
//!   "Running" means an app has the device open, not that it plays sound
//!   (a call app idles with its output running), so the warning reads as a
//!   possibility, not a verdict.
//!
//! Pure logic; the engine supplies the device check.

use std::net::IpAddr;

use serde::Serialize;

/// `kDNSServiceErr_PolicyDenied` in `dns_sd.h`.
pub const DNS_SERVICE_POLICY_DENIED: i32 = -65570;

/// Seconds of a run without an audible sample before a denied recording
/// grant is assumed (Swift `captureGraceInterval`).
pub const RECORDING_GRACE: f64 = 3.0;

/// A permission problem as the window shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionView {
    /// `localNetwork` or `recording`.
    pub kind: String,
    pub title: String,
    pub detail: String,
    /// Opens the matching pane of System Settings.
    pub settings_url: String,
}

pub fn local_network_view() -> PermissionView {
    PermissionView {
        kind: "localNetwork".into(),
        title: "Local Network access is off".into(),
        detail: "Phones cannot find this Mac. Allow Audio Suite in System Settings → Privacy & Security → Local Network, then start again."
            .into(),
        settings_url: "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork".into(),
    }
}

pub fn recording_view() -> PermissionView {
    PermissionView {
        kind: "recording".into(),
        title: "Only silence is captured".into(),
        detail: "An app has iPhone (Mac Audio Bridge) open, but only silence arrives. If it is playing and the phone hears nothing, allow Audio Suite in System Settings → Privacy & Security → Screen & System Audio Recording."
            .into(),
        settings_url: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture".into(),
    }
}

/// An error that carries the Bonjour policy-denied code.
pub fn local_network_denied(error: &str) -> bool {
    let code = DNS_SERVICE_POLICY_DENIED.to_string();
    error
        .split(|c: char| !(c.is_ascii_digit() || c == '-'))
        .any(|word| word == code)
}

/// A hint after "datagrams were refused" when the phone is on the local
/// network (not the tailnet): Local Network privacy refuses those sends.
pub fn refused_hint(endpoint: Option<IpAddr>) -> &'static str {
    let local = match endpoint {
        Some(IpAddr::V4(ip)) => ip.is_private() || ip.is_link_local(),
        Some(IpAddr::V6(ip)) => (ip.segments()[0] & 0xffc0) == 0xfe80,
        None => false,
    };
    if local {
        " If the phone is on this Wi-Fi, check System Settings → Privacy & Security → Local Network for Audio Suite."
    } else {
        ""
    }
}

/// Swift's rule for a denied System Audio Recording grant, per run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingCheck {
    /// When the current run (a stream capturing the bridge) began.
    started: Option<f64>,
    /// Audible audio arrived during this run.
    heard: bool,
    denied: bool,
}

impl RecordingCheck {
    /// One poll. `run`: streaming while capturing the bridge output;
    /// `audible`: audio arrived recently; `bridge_playing`: an app plays to
    /// the bridge (asked only once the grace is over). True while the
    /// grant looks denied.
    pub fn update(
        &mut self,
        run: bool,
        audible: bool,
        now: f64,
        bridge_playing: impl FnOnce() -> Option<bool>,
    ) -> bool {
        if !run {
            *self = Self::default();
            return false;
        }
        let started = *self.started.get_or_insert(now);
        if audible {
            self.heard = true;
            self.denied = false;
        }
        if !self.heard && !self.denied && now - started >= RECORDING_GRACE {
            self.denied = bridge_playing() == Some(true);
        }
        self.denied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_denied_code_is_found_in_discovery_errors() {
        assert!(local_network_denied(
            "advertise: discovery backend: registration failed: -65570"
        ));
        assert!(local_network_denied("DNSServiceRegister failed: -65570"));
        assert!(!local_network_denied("registration failed: -65563"));
        assert!(!local_network_denied("registration failed: -655700"));
        assert!(!local_network_denied("Bonjour (mDNS) is not available"));
    }

    #[test]
    fn the_refused_hint_is_for_local_addresses_only() {
        assert!(!refused_hint(Some("192.168.1.20".parse().unwrap())).is_empty());
        assert!(!refused_hint(Some("fe80::1".parse().unwrap())).is_empty());
        assert!(
            refused_hint(Some("100.64.0.20".parse().unwrap())).is_empty(),
            "tailnet"
        );
        assert!(refused_hint(Some("192.0.2.7".parse().unwrap())).is_empty());
        assert!(refused_hint(None).is_empty());
    }

    #[test]
    fn silence_counts_only_after_the_grace_while_an_app_plays() {
        let mut check = RecordingCheck::default();
        assert!(!check.update(true, false, 10.0, || panic!("not asked during the grace")));
        assert!(!check.update(true, false, 12.9, || panic!("not asked during the grace")));
        assert!(
            !check.update(true, false, 13.0, || Some(false)),
            "nothing plays: silence is normal"
        );
        assert!(
            check.update(true, false, 14.0, || Some(true)),
            "an app plays, only zeros arrive"
        );
        assert!(
            check.update(true, false, 15.0, || panic!("not asked again")),
            "it stays until heard"
        );
        assert!(
            !check.update(true, true, 16.0, || None),
            "audio arrives: the grant is fine"
        );
        assert!(
            !check.update(true, false, 30.0, || Some(true)),
            "heard once this run"
        );
    }

    #[test]
    fn a_new_run_starts_over() {
        let mut check = RecordingCheck::default();
        check.update(true, true, 0.0, || None);
        assert!(!check.update(false, false, 1.0, || None));
        check.update(true, false, 2.0, || None);
        assert!(check.update(true, false, 5.0, || Some(true)));
        assert!(
            check.update(true, false, 5.5, || None),
            "still denied in the same run"
        );
        assert!(!check.update(false, false, 7.0, || Some(true)), "stopped");
        assert!(
            !check.update(true, false, 8.0, || Some(true)),
            "the next run has its own grace"
        );
    }

    #[test]
    fn an_unknown_device_state_is_no_warning() {
        let mut check = RecordingCheck::default();
        check.update(true, false, 0.0, || None);
        assert!(!check.update(true, false, 5.0, || None));
    }
}
