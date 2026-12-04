//! The macOS listener loop: CoreAudio listeners ([`crate::macos_input`]) wake a thread through a
//! channel, the thread feeds [`PlaybackDetector`], drives [`IdleController::tick`] and tells its
//! [`HostSink`] what happens. `suite bt-idle` (log lines, Ctrl-C) and the tray app (a menu status
//! line, a Settings toggle) both run [`run`]; neither owns a copy of the loop.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use audio_io::{Clock, SystemClock};

use crate::backend::macos::MacBluetooth;
use crate::macos_input::{self, BtOutput, BtOutputMonitor, Event};
use crate::status::{IdlePhase, IdleStatus};
use crate::{BtBackend, BtDeviceInfo, DisconnectOutcome, DryRun, ExcludeByName, GlobalSettings, IdleController, LogDisconnect, NoApps, Notifier, PlaybackDetector};

/// What one run needs.
#[derive(Debug, Clone, PartialEq)]
pub struct HostOptions {
    pub minutes: f64,
    pub grace_seconds: f64,
    /// Devices whose name contains one of these fragments are never touched.
    pub exclude: Vec<String>,
    /// Log what would be disconnected, never call `closeConnection`.
    pub dry_run: bool,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self { minutes: 10.0, grace_seconds: 30.0, exclude: Vec::new(), dry_run: false }
    }
}

/// Where a run reports to. Called from the loop's thread.
pub trait HostSink: Send + Sync {
    /// One human-readable event (the CLI prints it with a time stamp).
    fn log(&self, message: &str);
    /// The countdown state, once per pass (about every second).
    fn status(&self, status: IdleStatus);
}

fn say(sink: &Arc<dyn HostSink>, message: impl AsRef<str>) {
    sink.log(message.as_ref());
}

struct LogNotifier(Arc<dyn HostSink>);

impl Notifier for LogNotifier {
    fn send_pre_disconnect(&self, device_names: &[String], grace_seconds: f64, _with_sound: bool) {
        self.0.log(&format!("notice: disconnecting {} in {grace_seconds:.0}s (start playback to cancel)", device_names.join(", ")));
    }
    fn clear_pending(&self) {}
}

/// Runs the loop until `stop` is set (or the CoreAudio channel closes).
pub fn run(options: HostOptions, sink: Arc<dyn HostSink>, stop: Arc<AtomicBool>) -> Result<(), String> {
    let bluetooth = ExcludeByName::new(MacBluetooth, &options.exclude);
    if options.dry_run {
        let log = sink.clone();
        drive(
            DryRun::new(bluetooth, move |address: &str| {
                log.log(&format!("DRY RUN: would close the connection to {address} (not calling closeConnection)"));
            }),
            &options,
            &sink,
            stop,
        )
    } else {
        let log = sink.clone();
        let logged = LogDisconnect::new(bluetooth, move |address: &str, outcome: &DisconnectOutcome| {
            log.log(&format!("disconnect {address}: {outcome}"));
        });
        drive(logged, &options, &sink, stop)
    }
}

/// How often the device list and the Bluetooth connection list are re-read, and the longest
/// the loop sleeps without an event. CoreAudio events make playback changes immediate; this
/// is the safety net (and how a connect/disconnect is noticed: IOBluetooth has no listener
/// here).
const POLL: Duration = Duration::from_secs(1);
const RESCAN_EVERY_TICKS: u64 = 5;
const COUNTDOWN_LOG_SECONDS: f64 = 30.0;

fn describe_devices(connected: &[BtDeviceInfo]) -> String {
    if connected.is_empty() {
        return "none".to_owned();
    }
    connected.iter().map(|d| format!("{} ({})", d.name, d.address)).collect::<Vec<_>>().join(", ")
}

fn print_banner(sink: &Arc<dyn HostSink>, options: &HostOptions, connected: &[BtDeviceInfo]) {
    say(sink, format!(
        "bt-idle: timeout {} min, grace {}s{}{}",
        options.minutes,
        options.grace_seconds,
        if options.dry_run { ", DRY RUN" } else { "" },
        if options.exclude.is_empty() { String::new() } else { format!(", excluding: {}", options.exclude.join(", ")) },
    ));
    let default = macos_input::default_output_device();
    let outputs = macos_input::output_devices();
    if outputs.is_empty() {
        say(sink, "output devices: none");
    }
    for p in &outputs {
        let kind = if macos_input::is_bluetooth_transport(p.transport) { "Bluetooth" } else { "other" };
        let mark = if default == Some(p.id) { " [default]" } else { "" };
        say(sink, format!("output device: {} (uid {}, {kind}){mark}", p.name, p.uid));
    }
    say(sink, format!("connected Bluetooth audio devices (IOBluetooth): {}", describe_devices(connected)));
}

/// Bluetooth outputs worth watching: not excluded, and not mapped to a device that is not
/// connected right now.
fn watched<'a>(outputs: &'a [BtOutput], connected: &[BtDeviceInfo], filter: &ExcludeByName<()>) -> Vec<&'a BtOutput> {
    outputs
        .iter()
        .filter(|o| !filter.is_excluded(&o.name))
        .filter(|o| o.address.as_ref().is_none_or(|a| connected.iter().any(|d| &d.address == a)))
        .collect()
}

fn drive<B: BtBackend>(backend: B, options: &HostOptions, sink: &Arc<dyn HostSink>, stop: Arc<AtomicBool>) -> Result<(), String> {
    let settings = GlobalSettings {
        global_timeout_seconds: options.minutes * 60.0,
        pre_disconnect_grace_seconds: options.grace_seconds,
        ..GlobalSettings::default()
    };
    let clock = SystemClock::new();
    let mut detector = PlaybackDetector::new(settings.playback_confirm_seconds);
    let mut controller = IdleController::new(backend, NoApps, LogNotifier(sink.clone()), clock, settings);

    let (tx, rx) = mpsc::channel();
    let mut monitor = BtOutputMonitor::new(tx)?;
    let filter = ExcludeByName::new((), &options.exclude);
    let raw_bluetooth = MacBluetooth;

    let mut connected = raw_bluetooth.connected_audio_devices();
    print_banner(sink, options, &connected);
    let mut outputs = monitor.rescan(&connected);
    for o in &outputs {
        say(sink, format!("watching Bluetooth output: {} (address {})", o.name, o.address.as_deref().unwrap_or("unmapped")));
    }

    let mut monitored_names: Vec<String> = controller.monitored_connected_devices().into_iter().map(|d| d.name).collect();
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
                    say(sink, "CoreAudio: device list changed");
                    rescan = true;
                }
                Event::DefaultOutputChanged => {
                    say(sink, "CoreAudio: default output device changed");
                    detector.device_changed();
                }
                Event::Running(id) => {
                    let name = outputs.iter().find(|o| o.id == *id).map_or("?", |o| o.name.as_str());
                    say(sink, format!("CoreAudio: DeviceIsRunningSomewhere changed on {name}: {:?}", macos_input::is_running_somewhere(*id)));
                }
            }
        }
        if tick_count.is_multiple_of(RESCAN_EVERY_TICKS) {
            rescan = true;
        }
        if rescan {
            rescan = false;
            let now_connected = raw_bluetooth.connected_audio_devices();
            let changed = now_connected != connected;
            if changed {
                say(sink, format!("connected Bluetooth audio devices: {}", describe_devices(&now_connected)));
                connected = now_connected;
            }
            outputs = monitor.rescan(&connected);
            if changed {
                controller.recompute_monitored_state();
            }
            monitored_names = controller.monitored_connected_devices().into_iter().map(|d| d.name).collect();
        }

        let reads: Vec<Option<bool>> = watched(&outputs, &connected, &filter).iter().map(|o| macos_input::is_running_somewhere(o.id)).collect();
        if let Some(playing) = detector.update(macos_input::any_running(&reads), clock.now()) {
            say(sink, if playing { "playback confirmed on a Bluetooth output" } else { "Bluetooth output idle" });
            controller.audio_playback_changed(playing);
        }
        controller.tick();

        let state = (controller.is_audio_playing(), controller.in_grace_period(), controller.idle_started_at().is_some());
        let now = clock.now();
        let phase = IdlePhase::from_flags(state.0, state.1, state.2);
        sink.status(IdleStatus {
            phase,
            devices: monitored_names.clone(),
            remaining_seconds: matches!(phase, IdlePhase::Counting | IdlePhase::Grace).then(|| controller.remaining_seconds_for_ui()),
        });
        if state != last_state {
            last_state = state;
            last_countdown_log = now;
            say(sink, match state {
                (true, _, _) => "state: playing, no countdown".to_owned(),
                (false, true, _) => format!("state: grace window, disconnect in {:.0}s", controller.remaining_seconds_for_ui()),
                (false, false, true) => format!("state: idle, disconnect in {:.0}s", controller.remaining_seconds_for_ui()),
                (false, false, false) => "state: no countdown (no monitored device connected, or waiting for playback after our disconnect)".to_owned(),
            });
        } else if !state.0 && state.2 && now - last_countdown_log >= COUNTDOWN_LOG_SECONDS {
            last_countdown_log = now;
            say(sink, format!("idle, {:.0}s left{}", controller.remaining_seconds_for_ui(), if state.1 { " (grace)" } else { "" }));
        }
    }
    say(sink, "bt-idle: stopped");
    Ok(())
}
