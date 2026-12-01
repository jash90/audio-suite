//! `suite bt-idle`: disconnect idle Bluetooth headphones after N minutes of output silence.
//!
//! The macOS host loop: CoreAudio listeners (`bt_idle::macos_input`) wake this thread through a
//! channel, the thread feeds `PlaybackDetector`, drives `IdleController::tick` and logs every
//! state change with a timestamp.

#[derive(Debug, Clone, PartialEq)]
pub struct BtIdleOptions {
    pub minutes: f64,
    pub grace_seconds: f64,
    pub exclude: Vec<String>,
    pub dry_run: bool,
}

impl Default for BtIdleOptions {
    fn default() -> Self {
        Self { minutes: 10.0, grace_seconds: 30.0, exclude: Vec::new(), dry_run: false }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn run(_options: BtIdleOptions) -> Result<(), String> {
    Err("bt-idle has only a macOS input so far (Linux and Windows inputs are open)".to_owned())
}

#[cfg(target_os = "macos")]
pub use macos::run;

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::Arc;
    use std::time::Duration;

    use audio_io::{Clock, SystemClock};
    use bt_idle::backend::macos::MacBluetooth;
    use bt_idle::macos_input::{self, BtOutput, BtOutputMonitor, Event};
    use bt_idle::{BtBackend, BtDeviceInfo, DisconnectOutcome, DryRun, ExcludeByName, LogDisconnect, GlobalSettings, IdleController, NoApps, Notifier, PlaybackDetector};

    use super::BtIdleOptions;

    /// How often the device list and the Bluetooth connection list are re-read, and the longest
    /// the loop sleeps without an event. CoreAudio events make playback changes immediate; this
    /// is the safety net (and how a connect/disconnect is noticed: IOBluetooth has no listener
    /// here).
    const POLL: Duration = Duration::from_secs(1);
    const RESCAN_EVERY_TICKS: u64 = 5;
    const COUNTDOWN_LOG_SECONDS: f64 = 30.0;

    fn stamp() -> String {
        let now = unsafe { libc::time(std::ptr::null_mut()) };
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&now, &mut tm) };
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }

    fn log(message: impl AsRef<str>) {
        println!("[{}] {}", stamp(), message.as_ref());
    }

    struct LogNotifier;

    impl Notifier for LogNotifier {
        fn send_pre_disconnect(&self, device_names: &[String], grace_seconds: f64, _with_sound: bool) {
            log(format!("notice: disconnecting {} in {grace_seconds:.0}s (press Ctrl-C to quit; start playback to cancel)", device_names.join(", ")));
        }
        fn clear_pending(&self) {}
    }

    pub fn run(options: BtIdleOptions) -> Result<(), String> {
        if options.dry_run {
            drive(DryRun::new(ExcludeByName::new(MacBluetooth, &options.exclude), |address: &str| log(format!("DRY RUN: would close the connection to {address} (not calling closeConnection)"))), &options)
        } else {
            let logged = LogDisconnect::new(ExcludeByName::new(MacBluetooth, &options.exclude), |address: &str, outcome: &DisconnectOutcome| {
                log(format!("disconnect {address}: {outcome}"));
            });
            drive(logged, &options)
        }
    }

    fn describe_devices(connected: &[BtDeviceInfo]) -> String {
        if connected.is_empty() {
            return "none".to_owned();
        }
        connected.iter().map(|d| format!("{} ({})", d.name, d.address)).collect::<Vec<_>>().join(", ")
    }

    fn print_banner(options: &BtIdleOptions, connected: &[BtDeviceInfo]) {
        log(format!(
            "bt-idle: timeout {} min, grace {}s{}{}",
            options.minutes,
            options.grace_seconds,
            if options.dry_run { ", DRY RUN" } else { "" },
            if options.exclude.is_empty() { String::new() } else { format!(", excluding: {}", options.exclude.join(", ")) },
        ));
        let default = macos_input::default_output_device();
        let outputs = macos_input::output_devices();
        if outputs.is_empty() {
            log("output devices: none");
        }
        for p in &outputs {
            let kind = if macos_input::is_bluetooth_transport(p.transport) { "Bluetooth" } else { "other" };
            let mark = if default == Some(p.id) { " [default]" } else { "" };
            log(format!("output device: {} (uid {}, {kind}){mark}", p.name, p.uid));
        }
        log(format!("connected Bluetooth audio devices (IOBluetooth): {}", describe_devices(connected)));
    }

    /// Bluetooth outputs worth watching: not excluded, and not mapped to a device that is not
    /// connected right now.
    fn watched<'a>(outputs: &'a [BtOutput], connected: &[BtDeviceInfo], filter: &ExcludeByName<()>) -> Vec<&'a BtOutput> {
        outputs
            .iter()
            .filter(|o| !filter.is_excluded(&o.name))
            .filter(|o| o.address.as_ref().map_or(true, |a| connected.iter().any(|d| &d.address == a)))
            .collect()
    }

    fn drive<B: BtBackend>(backend: B, options: &BtIdleOptions) -> Result<(), String> {
        let stop = Arc::new(AtomicBool::new(false));
        {
            let stop = stop.clone();
            ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst)).map_err(|e| e.to_string())?;
        }

        let settings = GlobalSettings {
            global_timeout_seconds: options.minutes * 60.0,
            pre_disconnect_grace_seconds: options.grace_seconds,
            ..GlobalSettings::default()
        };
        let clock = SystemClock::new();
        let mut detector = PlaybackDetector::new(settings.playback_confirm_seconds);
        let mut controller = IdleController::new(backend, NoApps, LogNotifier, clock, settings);

        let (tx, rx) = mpsc::channel();
        let mut monitor = BtOutputMonitor::new(tx)?;
        let filter = ExcludeByName::new((), &options.exclude);
        let raw_bluetooth = MacBluetooth;

        let mut connected = raw_bluetooth.connected_audio_devices();
        print_banner(options, &connected);
        let mut outputs = monitor.rescan(&connected);
        for o in &outputs {
            log(format!("watching Bluetooth output: {} (address {})", o.name, o.address.as_deref().unwrap_or("unmapped")));
        }

        let mut last_state = (false, false, false);
        let mut last_countdown_log = f64::NEG_INFINITY;
        let mut tick_count = 0u64;
        let mut rescan = false;

        // The first pass reports the initial state (PlaybackDetector always emits it).
        loop {
            let mut events = Vec::new();
            match rx.recv_timeout(POLL) {
                Ok(e) => events.push(e),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            events.extend(rx.try_iter());
            if stop.load(Ordering::SeqCst) {
                break;
            }
            tick_count += 1;
            for e in &events {
                match e {
                    Event::DevicesChanged => {
                        log("CoreAudio: device list changed");
                        rescan = true;
                    }
                    Event::DefaultOutputChanged => {
                        log("CoreAudio: default output device changed");
                        detector.device_changed();
                    }
                    Event::Running(id) => {
                        let name = outputs.iter().find(|o| o.id == *id).map_or("?", |o| o.name.as_str());
                        log(format!("CoreAudio: DeviceIsRunningSomewhere changed on {name}: {:?}", macos_input::is_running_somewhere(*id)));
                    }
                }
            }
            if tick_count % RESCAN_EVERY_TICKS == 0 {
                rescan = true;
            }
            if rescan {
                rescan = false;
                let now_connected = raw_bluetooth.connected_audio_devices();
                let changed = now_connected != connected;
                if changed {
                    log(format!("connected Bluetooth audio devices: {}", describe_devices(&now_connected)));
                    connected = now_connected;
                }
                outputs = monitor.rescan(&connected);
                if changed {
                    controller.recompute_monitored_state();
                }
            }

            let reads: Vec<Option<bool>> = watched(&outputs, &connected, &filter).iter().map(|o| macos_input::is_running_somewhere(o.id)).collect();
            if let Some(playing) = detector.update(macos_input::any_running(&reads), clock.now()) {
                log(if playing { "playback confirmed on a Bluetooth output" } else { "Bluetooth output idle" });
                controller.audio_playback_changed(playing);
            }
            controller.tick();

            let state = (controller.is_audio_playing(), controller.in_grace_period(), controller.idle_started_at().is_some());
            let now = clock.now();
            if state != last_state {
                last_state = state;
                last_countdown_log = now;
                log(match state {
                    (true, _, _) => "state: playing, no countdown".to_owned(),
                    (false, true, _) => format!("state: grace window, disconnect in {:.0}s", controller.remaining_seconds_for_ui()),
                    (false, false, true) => format!("state: idle, disconnect in {:.0}s", controller.remaining_seconds_for_ui()),
                    (false, false, false) => "state: no countdown (no monitored device connected, or waiting for playback after our disconnect)".to_owned(),
                });
            } else if !state.0 && state.2 && now - last_countdown_log >= COUNTDOWN_LOG_SECONDS {
                last_countdown_log = now;
                log(format!("idle, {:.0}s left{}", controller.remaining_seconds_for_ui(), if state.1 { " (grace)" } else { "" }));
            }
        }
        log("bt-idle: stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_swift_app() {
        let o = BtIdleOptions::default();
        assert_eq!((o.minutes, o.grace_seconds, o.dry_run), (10.0, 30.0, false));
    }
}
