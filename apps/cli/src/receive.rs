//! `suite receive`: this computer as a receiver in the Mac's menu.
//!
//! UDP receiver → jitter buffer → playout renderer in the cpal output
//! callback, advertised as
//! `_macaudiobridge._udp` under the bridge-proto receiver name, with a
//! control connection to a Mac. Like the iOS app, the receiver only says
//! `hello` on its own: the Mac's menu choice decides whether it streams here.
//! `--source` is the explicit "Use this Mac": it also sends `connect` (and
//! `disconnect` on exit).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_io::{AudioSink, Clock, CpalSink, SystemClock};
use bridge_core::{JitterBuffer, JitterBufferConfig, JitterLatencyMode, StreamProfile};
use bridge_engine::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, OpusPlayoutDecoder,
    PlayoutOptions, ReceiverPlayout, StatsLine, StatsSampler, UdpReceiver, UdpReceiverConfig,
};
use bridge_proto::control::{ControlMessage, SourceStatus};
use bridge_proto::selection::ReceiverService;
use discovery::{
    Advertisement, BrowseEvent, Discovery, MdnsDiscovery, ServiceInstance, RECEIVER_SERVICE_TYPE, SOURCE_SERVICE_TYPE,
};

use crate::identity::{device_name, Identity};

/// Size cap of the stats log: about 4.5 h of 1 Hz lines (~1 kB each), so a
/// long listening test keeps its start (the iOS app's 2 MB keeps ~35 min).
const STATS_LOG_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Options of `suite receive`.
#[derive(Clone, Debug, PartialEq)]
pub struct ReceiveOptions {
    pub name: Option<String>,
    pub device: Option<String>,
    pub latency: JitterLatencyMode,
    pub expensive: bool,
    pub source: Option<String>,
    pub log_dir: Option<PathBuf>,
    pub volume: f32,
}

impl Default for ReceiveOptions {
    fn default() -> Self {
        Self {
            name: None,
            device: None,
            latency: JitterLatencyMode::Balanced,
            expensive: false,
            source: None,
            log_dir: None,
            volume: 1.0,
        }
    }
}

/// How the control target is chosen.
enum SourceChoice {
    /// The first Mac that shows up (hello only).
    FirstFound,
    /// A Mac by its Bonjour name (case-insensitive), else a host on the
    /// default control port after a few seconds.
    Named(String),
    /// `host:port` (IPv6 in brackets).
    Address { host: String, port: u16 },
}

fn parse_source(source: &str) -> SourceChoice {
    if let Ok(address) = source.parse::<SocketAddr>() {
        return SourceChoice::Address { host: address.ip().to_string(), port: address.port() };
    }
    if let Some((host, port)) = source.rsplit_once(':') {
        if let Ok(port) = port.parse::<u16>() {
            if !host.is_empty() && !host.contains(':') {
                return SourceChoice::Address { host: host.to_owned(), port };
            }
        }
    }
    SourceChoice::Named(source.to_owned())
}

fn latency_name(mode: JitterLatencyMode) -> &'static str {
    match mode {
        JitterLatencyMode::Low => "low",
        JitterLatencyMode::Balanced => "balanced",
        JitterLatencyMode::Safe => "safe",
    }
}

fn profile_name(profile: StreamProfile) -> &'static str {
    match profile {
        StreamProfile::Lan => "lan",
        StreamProfile::Wan => "wan",
    }
}

/// State of the control side for the status line.
#[derive(Default)]
struct ControlState {
    mac: Option<String>,
    connected: bool,
    status: Option<SourceStatus>,
    sent_connect: bool,
    note: Option<String>,
}

pub fn run(options: ReceiveOptions) -> Result<(), String> {
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst)).map_err(|e| format!("signal handler: {e}"))?;
    }

    let identity = Identity::load_or_create().map_err(|e| format!("identity file: {e}"))?;
    let base_name = options.name.clone().unwrap_or_else(device_name);
    let service_name = ReceiverService::service_name(&base_name, &identity.suffix);

    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(options.latency)));
    let receiver = Arc::new(
        UdpReceiver::start(
            Arc::clone(&buffer),
            Arc::clone(&clock),
            UdpReceiverConfig {
                expensive_path: options.expensive,
                latency_mode: options.latency,
                ..Default::default()
            },
        )
        .map_err(|e| format!("UDP receiver: {e}"))?,
    );

    let device = options.device.clone();
    let follow_default = device.is_none();
    if let Some(name) = &device {
        if audio_io::is_bridge_virtual_device(name) {
            return Err(format!(
                "output device \"{name}\" is Mac Audio Bridge's own virtual device: what plays there goes back \
                 into the bridge, a loop with no sound. Pick a real output (see `suite list --devices`)"
            ));
        }
        let probe = CpalSink::named(name.clone());
        probe.config().map_err(|e| format!("output device \"{name}\": {e} (see `suite list --devices`)"))?;
    }
    let playout = Arc::new(
        ReceiverPlayout::start(
            Arc::clone(&buffer),
            Box::new(OpusPlayoutDecoder::boxed),
            move || match device {
                Some(name) => CpalSink::named(name),
                None => CpalSink::default_output(),
            },
            follow_default.then(|| Box::new(audio_io::default_output_device_name) as bridge_engine::DefaultDeviceProbe),
            Arc::clone(&clock),
            PlayoutOptions::default(),
        )
        .map_err(|e| format!("audio output: {e}"))?,
    );
    playout.set_gain(options.volume);

    let discovery = MdnsDiscovery::new().map_err(|e| e.to_string())?;
    let advertisement = discovery
        .advertise(Advertisement {
            service_type: RECEIVER_SERVICE_TYPE.to_owned(),
            instance_name: service_name.clone(),
            port: receiver.port(),
            txt: vec![(ReceiverService::VERSION_KEY.to_owned(), ReceiverService::PROTOCOL_VERSION.to_owned())],
        })
        .map_err(|e| format!("advertise: {e}"))?;
    let registered = advertisement.instance_name().to_owned();
    let device_status = playout.status().device;
    println!(
        "receiving as \"{registered}\" on UDP port {} ({} latency{}), output {} @ {} Hz{}",
        receiver.port(),
        latency_name(options.latency),
        if options.expensive { ", expensive path" } else { "" },
        device_status.as_ref().map_or("-", |d| d.name.as_str()),
        device_status.as_ref().map_or(0, |d| d.sample_rate),
        if follow_default { " (following the default output)" } else { "" },
    );
    if follow_default {
        if let Some(default) = audio_io::default_output_device_name().filter(|n| audio_io::is_bridge_virtual_device(n)) {
            println!("{}", virtual_default_note(&default, device_status.as_ref().map(|d| d.name.as_str())));
        }
    }
    if let Some(path) = &identity.path {
        println!("identity: {}", path.display());
    }

    let sampler = match &options.log_dir {
        Some(dir) => {
            let path = dir.join("receiver-stats.jsonl");
            let (buffer, receiver, playout) = (Arc::clone(&buffer), Arc::clone(&receiver), Arc::clone(&playout));
            let mode = options.latency;
            let sampler = StatsSampler::start(
                &path,
                STATS_LOG_MAX_BYTES,
                StatsSampler::DEFAULT_INTERVAL,
                move || {
                    let source = receiver.current_sender().map(|a| a.to_string()).unwrap_or_default();
                    let mut line = StatsLine::new(
                        bridge_engine::unix_timestamp(),
                        &buffer.stats(),
                        &receiver.counters(),
                        receiver.take_max_inter_arrival_gap_seconds(),
                        receiver.profile(),
                        mode,
                        &source,
                    );
                    playout.add_stats(&mut line);
                    line
                },
            )
            .map_err(|e| format!("stats log {}: {e}", path.display()))?;
            println!("stats: {}", path.display());
            Some(sampler)
        }
        None => None,
    };

    // Control: browse the Macs and connect to the chosen one.
    let choice = options.source.as_deref().map_or(SourceChoice::FirstFound, parse_source);
    let explicit = options.source.is_some();
    let hello = receiver_hello(&identity.receiver_id, &registered, "other", options.expensive, Vec::new());
    let mut browse = discovery.browse(SOURCE_SERVICE_TYPE).map_err(|e| e.to_string())?;
    let mut browse_started = Instant::now();
    let mut control: Option<(ControlClient, Receiver<ControlEvent>)> = None;
    let mut state = ControlState::default();
    let started = Instant::now();
    if let SourceChoice::Address { host, port } = &choice {
        control = Some(start_control(ControlTarget::Host { host: host.clone(), port: *port }, &hello)?);
        state.mac = Some(format!("{host}:{port}"));
    }

    let mut next_status = Instant::now() + Duration::from_secs(2);
    let mut reported_restarts = 0;
    while !stop.load(Ordering::SeqCst) {
        let sink = playout.status();
        if sink.restarts != reported_restarts {
            reported_restarts = sink.restarts;
            println!("{}", restart_note(&sink));
        }
        while let Ok(event) = browse.try_recv() {
            if control.is_some() {
                continue;
            }
            if let BrowseEvent::Resolved(instance) = event {
                if source_matches(&choice, &instance) {
                    state.mac = Some(instance.instance_name.clone());
                    println!("control: Mac \"{}\" at {}:{}", instance.instance_name, instance.host_name, instance.port);
                    control = Some(start_control(ControlTarget::Service(instance), &hello)?);
                }
            }
        }
        // A Mac that starts after us is not always announced to a running
        // mdns-sd browse on macOS (the local daemon answers over loopback),
        // so a fresh query is sent every 10 s until a Mac is found.
        if control.is_none() && browse_started.elapsed() > Duration::from_secs(10) {
            browse = discovery.browse(SOURCE_SERVICE_TYPE).map_err(|e| e.to_string())?;
            browse_started = Instant::now();
        }
        if control.is_none() {
            if let SourceChoice::Named(name) = &choice {
                if started.elapsed() > Duration::from_secs(5) {
                    println!("control: no Mac named \"{name}\" on Bonjour; trying it as a host name");
                    state.mac = Some(name.clone());
                    control = Some(start_control(ControlTarget::host(name.clone()), &hello)?);
                }
            }
        }
        if let Some((client, events)) = &control {
            while let Ok(event) = events.try_recv() {
                handle_control_event(event, client, explicit, &mut state);
            }
        }
        if Instant::now() >= next_status {
            next_status += Duration::from_secs(2);
            println!("{}", status_line(&buffer, &receiver, &playout, &state));
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    println!("stopping ...");
    if let Some((client, _)) = control.take() {
        if state.sent_connect && client.is_connected() {
            match client.disconnect() {
                Ok(()) => println!("control: sent disconnect"),
                Err(e) => println!("control: disconnect not sent: {e}"),
            }
        }
        client.stop();
    }
    drop(advertisement);
    drop(browse);
    if let Some(sampler) = sampler {
        sampler.stop();
    }
    if let Ok(playout) = Arc::try_unwrap(playout) {
        playout.stop();
    }
    if let Ok(receiver) = Arc::try_unwrap(receiver) {
        receiver.stop();
    }
    drop(discovery);
    println!("stopped");
    Ok(())
}

/// Why the receiver does not play to the system default output.
fn virtual_default_note(default: &str, playing_to: Option<&str>) -> String {
    format!(
        "note: the default output \"{default}\" is Mac Audio Bridge's own virtual device (playing there would loop \
         the stream back into the bridge); playing to \"{}\" instead, and following the default again once it is a \
         real output. Pick one with --device",
        playing_to.unwrap_or("-")
    )
}

fn source_matches(choice: &SourceChoice, instance: &ServiceInstance) -> bool {
    match choice {
        SourceChoice::FirstFound => true,
        SourceChoice::Named(name) => instance.instance_name.eq_ignore_ascii_case(name),
        SourceChoice::Address { .. } => false,
    }
}

fn start_control(
    target: ControlTarget,
    hello: &bridge_proto::control::PhoneHello,
) -> Result<(ControlClient, Receiver<ControlEvent>), String> {
    ControlClient::start(ControlClientConfig::new(target, hello.clone())).map_err(|e| format!("control client: {e}"))
}

/// One line per output restart: why, how long it took, and the error if the
/// new start failed.
fn restart_note(sink: &bridge_engine::PlayoutStatus) -> String {
    let reason = sink.last_restart.map_or("unknown", bridge_engine::RestartReason::describe);
    let took = sink.last_restart_ms.map_or_else(String::new, |ms| format!(" in {ms:.0} ms"));
    match &sink.last_error {
        Some(error) => format!("output: restart {} ({reason}) failed{took}: {error}", sink.restarts),
        None => format!("output: restart {} ({reason}){took}", sink.restarts),
    }
}

fn handle_control_event(event: ControlEvent, client: &ControlClient, explicit: bool, state: &mut ControlState) {
    match event {
        ControlEvent::Connected { peer, kind } => {
            state.connected = true;
            println!("control: connected to {peer} ({kind:?}), hello sent");
        }
        ControlEvent::Message(ControlMessage::Status(status)) => {
            let first = state.status.is_none();
            if first {
                println!(
                    "control: Mac \"{}\" (control v{}), streaming to {}",
                    status.name,
                    status.protocol_version.map_or("?".to_owned(), |v| v.to_string()),
                    status.streaming_to.as_deref().unwrap_or("nobody")
                );
            }
            state.mac = Some(status.name.clone());
            state.status = Some(status);
            // "Use this Mac" once per run, after the Mac has seen our hello.
            if explicit && !state.sent_connect {
                match client.connect() {
                    Ok(()) => {
                        state.sent_connect = true;
                        println!("control: sent connect");
                    }
                    Err(e) => state.note = Some(format!("connect not sent: {e}")),
                }
            }
        }
        ControlEvent::Message(ControlMessage::Claim) => {
            println!("control: the Mac selected this receiver")
        }
        ControlEvent::Message(_) => {}
        ControlEvent::Incompatible(version) => {
            state.note = Some(format!("the Mac speaks control version {version}; update one side"));
            println!("control: {}", state.note.as_deref().unwrap_or_default());
        }
        ControlEvent::Refused(peer) => {
            println!("control: refused {peer} (not on the LAN, tailnet or loopback)")
        }
        ControlEvent::Disconnected => {
            if state.connected {
                println!("control: disconnected, reconnecting");
            }
            state.connected = false;
        }
    }
}

fn status_line(
    buffer: &JitterBuffer,
    receiver: &UdpReceiver,
    playout: &ReceiverPlayout,
    state: &ControlState,
) -> String {
    let jitter = buffer.stats();
    let device = playout.counters().snapshot();
    let concealment = playout.reader().stats();
    let frame_ms = bridge_core::AudioFormat::FRAME_DURATION_MS;
    let sender = receiver.current_sender().map_or("-".to_owned(), |a| a.to_string());
    let mac = match (&state.mac, state.connected) {
        (Some(name), true) => {
            let streaming = state.status.as_ref().is_some_and(|s| s.streaming_to_you);
            let detail = state.status.as_ref().map_or(String::new(), |s| {
                format!(
                    "{}{}{}",
                    if s.audio_playing { " playing" } else { " idle" },
                    if s.output_is_ours { "" } else { " output-not-bridge" },
                    s.problem.as_deref().map_or(String::new(), |p| format!(" problem: {p}"))
                )
            });
            format!("{name}{}{detail}", if streaming { " (streaming here)" } else { "" })
        }
        (Some(name), false) => format!("{name} (connecting)"),
        (None, _) => "-".to_owned(),
    };
    let codec = playout
        .reader()
        .stream()
        .map_or("-".to_owned(), |s| format!("{:?}/{}ms", s.codec, s.frame_slots * frame_ms).to_lowercase());
    let status = playout.status();
    let output = status
        .device
        .as_ref()
        .map_or("down".to_owned(), |d| format!("\"{}\" {} Hz", d.name, d.sample_rate));
    let latency = playout.latency(jitter.depth_frames);
    format!(
        "mac {mac} | sender {sender} {} {codec} | jitter target {} ms depth {} ms | latency {:.0} ms (buffer {:.0} + \
         output {:.1}) | output {output} buffer {:.1} ms xruns {} underrun frames {} errors {} restarts {} | jb \
         underruns {} lost {} concealed {}{}",
        profile_name(receiver.profile()),
        jitter.target_frames * frame_ms,
        jitter.depth_frames * frame_ms,
        latency.total_ms(),
        latency.buffer_ms,
        latency.output_ms + latency.carry_ms,
        latency.io_buffer_ms,
        device.xruns,
        device.underrun_frames,
        device.errors,
        status.restarts,
        jitter.underruns,
        jitter.lost,
        concealment.concealed_frames,
        state.note.as_ref().map_or(String::new(), |n| format!(" | {n}")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_note_names_the_reason_and_duration() {
        use bridge_core::StallReason;
        use bridge_engine::{PlayoutStatus, RestartReason};
        let mut sink = PlayoutStatus {
            restarts: 1,
            last_restart: Some(RestartReason::Watchdog(StallReason::NothingPlayable)),
            last_restart_ms: Some(212.4),
            ..PlayoutStatus::default()
        };
        assert_eq!(restart_note(&sink), "output: restart 1 (watchdog: rendering but nothing playable) in 212 ms");
        sink.last_error = Some("device gone".into());
        assert_eq!(
            restart_note(&sink),
            "output: restart 1 (watchdog: rendering but nothing playable) failed in 212 ms: device gone"
        );
    }

    #[test]
    fn source_is_an_address_or_a_mac_name() {
        assert!(matches!(parse_source("192.168.1.20:49001"), SourceChoice::Address { port: 49001, .. }));
        assert!(matches!(parse_source("[fe80::1]:49001"), SourceChoice::Address { port: 49001, .. }));
        assert!(
            matches!(parse_source("studio.local:5000"), SourceChoice::Address { ref host, port: 5000 } if host == "studio.local")
        );
        assert!(matches!(parse_source("Bart's MacBook Pro"), SourceChoice::Named(_)));
        assert!(matches!(parse_source("fe80::1"), SourceChoice::Named(_)));
    }

    #[test]
    fn virtual_default_note_names_both_devices() {
        let note = virtual_default_note("iPhone (Mac Audio Bridge)", Some("MacBook Pro Speakers"));
        assert!(note.contains("\"iPhone (Mac Audio Bridge)\""));
        assert!(note.contains("playing to \"MacBook Pro Speakers\""));
    }
}
