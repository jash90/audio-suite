//! `suite send`: the desktop sender. Captures an input device (or a loopback
//! of an output device, or a test tone), advertises `_macaudiosrc._tcp` and
//! streams to the receiver the phone or `--receiver` picks.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use audio_io::{AudioSource, Clock, CpalSource, StreamCounters, SystemClock};
use bridge_core::spsc_ring;
use bridge_engine::now_playing::platform_media_system;
use bridge_engine::sender_control::SenderIdentity;
use bridge_engine::sender_core::{RingSource, SenderSource, ToneSource};
use bridge_engine::sender_service::{SenderService, SenderServiceConfig, SenderStatus};
use bridge_engine::tailscale_monitor::CliTailscaleProbe;
use bridge_proto::quality::StreamProfileExt;
use bridge_proto::control::ControlProtocol;
use bridge_proto::quality::StreamQuality;
use discovery::{Advertisement, Discovery, MdnsDiscovery, RECEIVER_SERVICE_TYPE, SOURCE_SERVICE_TYPE};

use crate::identity::{device_name, load_or_create_source_id};

const STATUS_INTERVAL: Duration = Duration::from_secs(5);
/// What the phone shows when the capture device fails.
const CAPTURE_FAILED: &str = "Audio capture on this computer failed; restart suite send";
/// mdns-sd on macOS can miss a service at the start of a browse; browsing
/// again now and then picks it up (resolved events repeat harmlessly).
const REBROWSE_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub struct SendOptions {
    pub device: Option<String>,
    pub tone: bool,
    pub quality: StreamQuality,
    pub name: Option<String>,
    pub receiver: Option<String>,
    pub log_dir: Option<PathBuf>,
    pub volume: f32,
    /// Now Playing and the phone's play / pause / next / previous.
    pub media_control: bool,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            device: None,
            tone: false,
            quality: StreamQuality::default(),
            name: None,
            receiver: None,
            log_dir: None,
            volume: 1.0,
            media_control: true,
        }
    }
}

/// The capture: the source the sender reads and the device stream that
/// fills it (kept alive while sending).
struct Capture {
    source: Box<dyn SenderSource>,
    device: Option<(CpalSource, Arc<StreamCounters>)>,
    label: String,
}

fn open_capture(options: &SendOptions) -> Result<Capture, String> {
    if options.tone {
        return Ok(Capture { source: Box::new(ToneSource::new()), device: None, label: "Test tone".into() });
    }
    let checked = options.device.clone().or_else(audio_io::default_input_device_name);
    if let Some(refusal) = checked.and_then(|device| audio_io::capture_refusal(&device, options.device.is_none())) {
        return Err(refusal);
    }
    let mut device = match &options.device {
        Some(name) => CpalSource::named(name.clone()),
        None => CpalSource::default_input(),
    };
    let what = options.device.clone().unwrap_or_else(|| "the default input".into());
    let loopback =
        device.is_loopback().map_err(|e| format!("capture device \"{what}\": {e} (see `suite list --devices`)"))?;
    let config = device.config().map_err(|e| format!("capture device \"{what}\": {e}"))?;
    // One second of stereo at the device rate.
    let (producer, consumer) = spsc_ring(config.sample_rate as usize * 2);
    let counters = Arc::new(StreamCounters::default());
    let started = device.start(producer, Arc::clone(&counters)).map_err(|e| format!("capture \"{what}\": {e}"))?;
    let label = started.name.clone();
    println!(
        "capture: \"{}\" {} Hz, {} ch{}",
        started.name,
        started.sample_rate,
        started.channels,
        if loopback { ", loopback of an output device (needs the System Audio Recording permission)" } else { "" }
    );
    let source = Box::new(RingSource::new(consumer, f64::from(started.sample_rate)));
    Ok(Capture { source, device: Some((device, counters)), label })
}

fn status_line(status: &SenderStatus) -> String {
    let link = match (status.link, status.keepalive_age) {
        (Some(state), Some(age)) => format!("{} (keepalive {:.0} ms ago)", state.raw_value(), age * 1000.0),
        (Some(state), None) => state.raw_value().to_owned(),
        _ => "-".into(),
    };
    let to = match (&status.streaming_to, &status.used_by) {
        (Some(receiver), _) => receiver.clone(),
        (None, Some(other)) => format!("nobody (used by {other})"),
        (None, None) if status.released => "nobody (released)".into(),
        (None, None) => "nobody".into(),
    };
    let via = match status.path {
        Some(path) => format!(" via {} ({})", path.display_name(), status.profile.stats_name()),
        None => String::new(),
    };
    format!(
        "[{}] to: {} at {}{} | link {}{} | {} vol {:.2}{} | frames {} (zero {}) | {} | tick max {:.1} ms | phones {}",
        status.name,
        to,
        status.endpoint.map(|a| a.to_string()).unwrap_or_else(|| "-".into()),
        via,
        link,
        if status.send_errors > 0 { format!(" | SEND ERRORS {}", status.send_errors) } else { String::new() },
        status.quality.raw_value(),
        status.volume,
        if status.muted { " muted" } else { "" },
        status.frames,
        status.zero_frames,
        if status.audio_playing { "audio" } else { "silence" },
        status.max_tick_ms,
        status.phones.len(),
    )
}

pub fn run(options: SendOptions) -> Result<(), String> {
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst)).map_err(|e| format!("signal handler: {e}"))?;
    }
    let (source_id, identity_path) = load_or_create_source_id().map_err(|e| format!("identity file: {e}"))?;
    let name = options.name.clone().unwrap_or_else(device_name);
    let mut capture = open_capture(&options)?;

    let discovery = MdnsDiscovery::new().map_err(|e| e.to_string())?;
    let mut browse = discovery.browse(RECEIVER_SERVICE_TYPE).map_err(|e| e.to_string())?;
    let mut browse_started = Instant::now();
    let (browse_tx, browse_rx) = mpsc::channel();

    let identity = SenderIdentity {
        source_id: source_id.clone(),
        name: name.clone(),
        output_device_name: Some(capture.label.clone()),
    };
    let mut config = SenderServiceConfig::new(identity);
    config.quality = options.quality;
    config.volume = options.volume;
    config.stored_receiver = options.receiver.clone();
    config.stats_path = options.log_dir.as_ref().map(|dir| dir.join("sender-stats.jsonl"));
    config.events_path = options.log_dir.as_ref().map(|dir| dir.join("sender-events.jsonl"));
    // Internet mode: own tailnet addresses and direct/relay paths (read-only).
    config.tailscale_probe = Some(Arc::new(CliTailscaleProbe::new()));
    // "Talk through iPhone": the driver's iPhone Mic (macOS).
    config.mic = bridge_engine::sender_mic::platform_mic_system();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let source = std::mem::replace(&mut capture.source, Box::new(ToneSource::new()));
    let media = if options.media_control {
        match platform_media_system() {
            Ok(media) => {
                #[cfg(target_os = "macos")]
                if bridge_engine::now_playing_macos::AdapterPaths::find().is_none() {
                    println!(
                        "media control: commands only; Now Playing needs mediaremote-adapter (set {})",
                        bridge_engine::now_playing_macos::ADAPTER_ENV
                    );
                }
                Some(media)
            }
            Err(reason) => {
                // Elsewhere media control does not exist yet: nothing to say.
                #[cfg(target_os = "macos")]
                println!("{reason}");
                #[cfg(not(target_os = "macos"))]
                let _ = reason;
                None
            }
        }
    } else {
        None
    };
    let service =
        SenderService::start_with_media(config, source, browse_rx, clock, media).map_err(|e| format!("sender: {e}"))?;

    let advertisement = discovery
        .advertise(Advertisement {
            service_type: SOURCE_SERVICE_TYPE.to_owned(),
            instance_name: name.clone(),
            port: service.control_port(),
            txt: vec![
                (ControlProtocol::VERSION_KEY.to_owned(), ControlProtocol::TXT_VERSION.to_owned()),
                (ControlProtocol::ID_KEY.to_owned(), source_id.clone()),
            ],
        })
        .map_err(|e| format!("advertise: {e}"))?;
    let registered = advertisement.instance_name().to_owned();
    if registered != name {
        println!("bonjour: \"{name}\" is taken, registered as \"{registered}\"");
        service.set_name(registered.clone());
    }
    println!(
        "sending as \"{registered}\" (control port {}, source id {source_id}), {} vol {:.2}; Ctrl-C stops",
        service.control_port(),
        options.quality.raw_value(),
        options.volume
    );
    if service.control_port() != ControlProtocol::PREFERRED_PORT {
        println!(
            "note: port {} is taken (Mac Audio Bridge running?), Bonjour carries the real one",
            ControlProtocol::PREFERRED_PORT
        );
    }
    if let Some(path) = identity_path {
        println!("identity: {}", path.display());
    }
    if let Some(dir) = &options.log_dir {
        println!("stats: {}", dir.join("sender-stats.jsonl").display());
        println!("events: {}", dir.join("sender-events.jsonl").display());
    }
    if let Some(receiver) = &options.receiver {
        println!("receiver: streaming to \"{receiver}\" once it is visible");
    }

    let mut last_status = Instant::now();
    let mut last_errors = 0;
    let mut last_mic = None;
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
        while let Ok(event) = browse.try_recv() {
            let _ = browse_tx.send(event);
        }
        if browse_started.elapsed() > REBROWSE_INTERVAL {
            if let Ok(fresh) = discovery.browse(RECEIVER_SERVICE_TYPE) {
                browse = fresh;
                browse_started = Instant::now();
            }
        }
        if let Some((_, counters)) = &capture.device {
            let errors = counters.errors.load(Ordering::Relaxed);
            if errors != last_errors {
                last_errors = errors;
                println!("capture: the device stream failed; the receiver gets silence (restart `suite send`)");
                service.set_problem(Some(CAPTURE_FAILED.to_owned()));
            }
        }
        // The phone mic: a line when its state changes.
        if let Some(mic) = service.mic() {
            let line = match &mic.feeder_error {
                Some(error) => format!("{} (the mic feed could not start: {error})", mic.status.text()),
                None => mic.status.text(),
            };
            if last_mic.as_ref() != Some(&line) {
                println!("{line}");
                last_mic = Some(line);
            }
        }
        if last_status.elapsed() >= STATUS_INTERVAL {
            last_status = Instant::now();
            println!("{}", status_line(&service.status()));
        }
    }
    println!("stopping ...");
    drop(advertisement);
    service.stop();
    if let Some((mut device, _)) = capture.device.take() {
        device.stop();
    }
    println!("stopped");
    Ok(())
}
