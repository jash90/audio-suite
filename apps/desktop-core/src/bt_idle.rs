//! "Disconnect idle Bluetooth headphones" in the tray app: the `bt-idle`
//! listener ([`BtIdleRunner`], macOS), the report the window and the tray
//! menu read ([`BtIdleReport`]) and the status line ([`status_line`]).
//!
//! Set `AUDIO_SUITE_BT_IDLE_DRY_RUN=1` before launching to log what would be
//! disconnected without closing any connection (for trying it out).

use bt_idle::{IdlePhase, IdleStatus};

/// What the listener says right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BtIdleReport {
    /// The listener thread runs.
    pub running: bool,
    pub status: IdleStatus,
    /// Why it could not start, or ended on its own.
    pub error: Option<String>,
}

/// The report for a listener thread: one that ended with no error while it
/// should run (it panicked) reads as stopped, not as "starting".
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn thread_report(finished: bool, status: IdleStatus, error: Option<String>) -> BtIdleReport {
    let error = error.or_else(|| finished.then(|| "the listener thread ended unexpectedly".to_owned()));
    BtIdleReport { running: !finished, status, error }
}

/// How long is left, for a menu line: "45 s", "7 min".
fn remaining(seconds: f64) -> String {
    let seconds = seconds.max(0.0).ceil() as u64;
    if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min", seconds.div_ceil(60))
    }
}

fn names(devices: &[String]) -> String {
    match devices {
        [] => "headphones".to_owned(),
        [one] => one.clone(),
        many => many.join(", "),
    }
}

/// The status line of the menu and the window. `enabled` is the setting.
pub fn status_line(supported: bool, enabled: bool, report: &BtIdleReport) -> String {
    const PREFIX: &str = "Bluetooth idle disconnect";
    if !supported {
        return format!("{PREFIX}: not available on this system");
    }
    if !enabled {
        return format!("{PREFIX}: off");
    }
    if let Some(error) = &report.error {
        return format!("{PREFIX}: stopped ({error})");
    }
    if !report.running {
        return format!("{PREFIX}: starting ...");
    }
    let status = &report.status;
    match status.phase {
        IdlePhase::Starting => format!("{PREFIX}: starting ..."),
        IdlePhase::Playing => format!("{}: playing, no countdown", names(&status.devices)),
        IdlePhase::Counting => match status.remaining_seconds {
            Some(left) => format!("{} disconnects in {}", names(&status.devices), remaining(left)),
            None => format!("{}: idle", names(&status.devices)),
        },
        IdlePhase::Grace => {
            format!("{} disconnecting in {}", names(&status.devices), remaining(status.remaining_seconds.unwrap_or(0.0)))
        }
        // Held devices (disconnected by the listener, or a dry run) that are
        // connected again wait for playback before a countdown restarts.
        IdlePhase::NoCountdown if !status.devices.is_empty() => {
            format!("{}: waiting for playback", names(&status.devices))
        }
        IdlePhase::NoCountdown => format!("{PREFIX}: no Bluetooth headphones connected"),
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use bt_idle::host::{self, HostOptions, HostSink};
    use bt_idle::IdleStatus;

    use super::BtIdleReport;

    #[derive(Default)]
    struct Shared {
        status: IdleStatus,
        error: Option<String>,
    }

    struct Sink {
        shared: Arc<Mutex<Shared>>,
    }

    impl HostSink for Sink {
        fn log(&self, message: &str) {
            // Always: the grace-window notice and a failed disconnect leave
            // a trace in the log file, not only with detailed logs.
            log::warn!("bt-idle: {message}");
        }
        fn status(&self, status: IdleStatus) {
            self.shared.lock().unwrap_or_else(|e| e.into_inner()).status = status;
        }
    }

    struct Run {
        stop: Arc<AtomicBool>,
        thread: JoinHandle<()>,
        shared: Arc<Mutex<Shared>>,
    }

    /// Runs the `bt-idle` loop on a thread of its own.
    #[derive(Default)]
    pub struct BtIdleRunner {
        run: Option<Run>,
    }

    impl BtIdleRunner {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn supported(&self) -> bool {
            true
        }

        /// Starts (or restarts with a new timeout) the listener.
        pub fn start(&mut self, minutes: f64) -> Result<(), String> {
            self.stop();
            let dry_run = std::env::var_os("AUDIO_SUITE_BT_IDLE_DRY_RUN").is_some();
            let shared = Arc::new(Mutex::new(Shared::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let sink = Arc::new(Sink { shared: shared.clone() });
            let options = HostOptions { minutes, dry_run, ..HostOptions::default() };
            let thread = {
                let (stop, shared) = (stop.clone(), shared.clone());
                std::thread::Builder::new()
                    .name("bt-idle".into())
                    .spawn(move || {
                        if let Err(error) = host::run(options, sink, stop) {
                            shared.lock().unwrap_or_else(|e| e.into_inner()).error = Some(error);
                        }
                    })
                    .map_err(|e| format!("bt-idle: {e}"))?
            };
            self.run = Some(Run { stop, thread, shared });
            Ok(())
        }

        pub fn stop(&mut self) {
            if let Some(run) = self.run.take() {
                run.stop.store(true, Ordering::SeqCst);
                // The loop wakes within a second.
                let _ = run.thread.join();
            }
        }

        pub fn report(&mut self) -> BtIdleReport {
            let Some(run) = &self.run else { return BtIdleReport::default() };
            let shared = run.shared.lock().unwrap_or_else(|e| e.into_inner());
            super::thread_report(run.thread.is_finished(), shared.status.clone(), shared.error.clone())
        }
    }

    impl Drop for BtIdleRunner {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::BtIdleRunner;

/// No listener off macOS yet (`bt-idle` has only a macOS input).
#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub struct BtIdleRunner;

#[cfg(not(target_os = "macos"))]
impl BtIdleRunner {
    pub fn new() -> Self {
        Self
    }
    pub fn supported(&self) -> bool {
        false
    }
    pub fn start(&mut self, _minutes: f64) -> Result<(), String> {
        Err("the Bluetooth listener has only a macOS input so far".to_owned())
    }
    pub fn stop(&mut self) {}
    pub fn report(&mut self) -> BtIdleReport {
        BtIdleReport::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(phase: IdlePhase, devices: &[&str], remaining_seconds: Option<f64>) -> BtIdleReport {
        BtIdleReport {
            running: true,
            status: IdleStatus { phase, devices: devices.iter().map(|d| (*d).to_owned()).collect(), remaining_seconds },
            error: None,
        }
    }

    #[test]
    fn off_unsupported_and_failed_lines() {
        let idle = BtIdleReport::default();
        assert_eq!(status_line(true, false, &idle), "Bluetooth idle disconnect: off");
        assert!(status_line(false, true, &idle).contains("not available"));
        let failed = BtIdleReport { error: Some("no CoreAudio".into()), ..BtIdleReport::default() };
        assert_eq!(status_line(true, true, &failed), "Bluetooth idle disconnect: stopped (no CoreAudio)");
        assert!(status_line(true, true, &idle).ends_with("starting ..."));
    }

    #[test]
    fn countdown_names_the_device_and_the_time() {
        let counting = report(IdlePhase::Counting, &["Test Headphones"], Some(421.0));
        assert_eq!(status_line(true, true, &counting), "Test Headphones disconnects in 8 min");
        let soon = report(IdlePhase::Counting, &["Test Headphones"], Some(45.2));
        assert_eq!(status_line(true, true, &soon), "Test Headphones disconnects in 46 s");
        let grace = report(IdlePhase::Grace, &["A", "B"], Some(12.0));
        assert_eq!(status_line(true, true, &grace), "A, B disconnecting in 12 s");
    }

    #[test]
    fn playing_and_nothing_connected() {
        let playing = report(IdlePhase::Playing, &["Test Headphones"], None);
        assert_eq!(status_line(true, true, &playing), "Test Headphones: playing, no countdown");
        let none = report(IdlePhase::NoCountdown, &[], None);
        assert!(status_line(true, true, &none).contains("no Bluetooth headphones connected"));
    }

    #[test]
    fn held_devices_that_are_connected_wait_for_playback() {
        let held = report(IdlePhase::NoCountdown, &["Test Headphones"], None);
        assert_eq!(status_line(true, true, &held), "Test Headphones: waiting for playback");
    }

    #[test]
    fn a_finished_thread_without_an_error_reads_as_stopped() {
        let gone = thread_report(true, IdleStatus::default(), None);
        assert!(!gone.running);
        assert_eq!(status_line(true, true, &gone), "Bluetooth idle disconnect: stopped (the listener thread ended unexpectedly)");
        let alive = thread_report(false, IdleStatus::default(), None);
        assert!(alive.running && alive.error.is_none());
        let failed = thread_report(true, IdleStatus::default(), Some("no CoreAudio".into()));
        assert_eq!(failed.error.as_deref(), Some("no CoreAudio"));
    }

    #[test]
    fn the_setting_wins_over_a_stale_report() {
        // A listener still reporting after the toggle went off shows "off".
        let counting = report(IdlePhase::Counting, &["Test Headphones"], Some(60.0));
        assert_eq!(status_line(true, false, &counting), "Bluetooth idle disconnect: off");
    }
}
