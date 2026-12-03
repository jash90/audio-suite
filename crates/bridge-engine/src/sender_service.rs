//! The desktop sender: threads, sockets and timers around
//! [`SenderController`] (control logic) and [`SenderCore`] (audio path).
//!
//! - Pipeline thread: a 2.5 ms drain tick with absolute deadlines (Swift
//!   `FrameConverter`: a strict 2.5 ms timer on a user-interactive queue);
//!   each tick runs [`SenderCore::tick_with_clock`] and sends the datagrams
//!   at once.
//!   On Apple platforms the thread runs the Mach time-constraint policy
//!   (user-interactive QoS if that fails), so a loaded machine cannot keep
//!   it off a core for tens of ms. It never waits for a lock: settings,
//!   target and report go through `try_lock` with a cached copy, so a
//!   preempted control or receive thread cannot stall the tick.
//! - Control thread: control-server events, the receiver browse, the 500 ms
//!   liveness check (Swift `UDPSender`), the 1 Hz pass (status heartbeats,
//!   data usage, the stats line). It and the socket's receive threads run
//!   user-interactive (Swift: the main actor and the user-interactive
//!   `UDPSender` queue).
//!
//! Media control (Now Playing out, `media` in): an optional
//! [`MediaSystem`] passed to [`SenderService::start_with_media`], driven on
//! the control thread through [`MediaLink`].
//!
//! The phone's microphone ("Talk through iPhone"): an optional
//! [`MicSystemSource`] in the config; its [`MicRunner`] runs on the control
//! thread, the socket's receive threads feed its [`MicEngine`]
//! ([`SenderService::mic`], [`SenderService::mic_level`]).
//!
//! The receiver's address: see [`ReceiverPath`] (the local path first,
//! chosen once per target and kept until the liveness check says
//! Reconnect, like Swift's `UDPSender`; the phone's tailnet address after
//! a timeout, back to the local path on fresh evidence). The stream link
//! (profile, path) follows the address streamed to; the liveness timeout
//! follows the profile.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use audio_io::Clock;
use bridge_core::AudioCodec;
use bridge_proto::control::{ControlMessage, ControlProtocol, ControlProtocolError};
use bridge_proto::keepalive::KeepaliveFlags;
use bridge_proto::media::{MediaCommand, NowPlayingInfo};
use bridge_proto::quality::{DataUsageMeter, InternetQuality, StreamPath, StreamProfileExt, StreamQuality};
use bridge_proto::selection::{LivenessDecision, LivenessState, ReceiverTarget};
use bridge_proto::trust::{NetworkAddress, NetworkAddressKind};
use discovery::BrowseEvent;
use serde::Serialize;

use crate::control_server::{ControlServer, ServerEvent};
use crate::jsonl::RollingJsonlWriter;
use crate::mic_engine::MicEngine;
use crate::now_playing::{artwork_key, phone_budget, MediaLink, MediaSystem, PhoneBudget};
use crate::receiver_path::{PathInputs, ReceiverPath};
use crate::sender_internet::TailscaleState;
use crate::sender_output::{OutputLink, OutputState};
use crate::sender_mic::{MicReport, MicRunner, MicSystemSource};
use crate::sender_control::{LocalCommand, SenderCommand, SenderController, SenderIdentity, StreamReport};
use crate::sender_core::{SenderCore, SenderSettings, SenderSource};
use crate::sender_frames::{FrameLevel, SenderFramer};
use crate::stats::unix_timestamp;
use crate::tailscale_monitor::{TailscaleMonitor, TailscaleProbe};
use crate::thread_qos;
use crate::udp_sender::{TargetCache, UdpSender};

/// Swift `FrameConverter.timerIntervalSeconds`.
pub const DRAIN_TICK: Duration = Duration::from_micros(2_500);
const CONTROL_POLL: Duration = Duration::from_millis(20);
const LIVENESS_INTERVAL: f64 = 0.5;
const STATS_INTERVAL: f64 = 1.0;

#[derive(Clone, Debug)]
pub struct SenderServiceConfig {
    pub identity: SenderIdentity,
    /// A receiver service picked up front (Swift: the persisted menu pick).
    pub stored_receiver: Option<String>,
    pub quality: StreamQuality,
    pub volume: f32,
    /// Usually [`ControlProtocol::PREFERRED_PORT`]; 0 for any.
    pub control_port: u16,
    /// Where to append the 1 Hz stats line (`None`: no log).
    pub stats_path: Option<PathBuf>,
    /// Where to append control events: sessions, commands, endpoint
    /// changes (`None`: no log).
    pub events_path: Option<PathBuf>,
    /// Reads `tailscale status` (`None`: Internet mode without Tailscale
    /// status: no own tailnet addresses, no direct/relay distinction).
    pub tailscale_probe: Option<Arc<dyn TailscaleProbe>>,
    /// A receiver address chosen up front (a tray's "Manual address"): it
    /// wins over every Bonjour receiver until [`SenderService::choose_host`]
    /// clears it. An IP literal and the receiver's UDP port.
    pub stored_host: Option<SocketAddr>,
    /// The phone microphone's OS side (`None`: no phone mic; see
    /// [`crate::sender_mic::platform_mic_system`]).
    pub mic: Option<MicSystemSource>,
    /// The Internet quality to start with (a tray's saved pick; the phone
    /// may change it).
    pub internet_quality: InternetQuality,
    /// The tailnet address book saved from an earlier run (receiver
    /// service → tailnet addresses); phones' hellos add to it.
    pub tailnet_book: BTreeMap<String, Vec<String>>,
}

impl SenderServiceConfig {
    pub fn new(identity: SenderIdentity) -> Self {
        Self {
            identity,
            stored_receiver: None,
            quality: StreamQuality::default(),
            volume: 1.0,
            control_port: ControlProtocol::PREFERRED_PORT,
            stats_path: None,
            events_path: None,
            tailscale_probe: None,
            stored_host: None,
            mic: None,
            internet_quality: InternetQuality::default(),
            tailnet_book: BTreeMap::new(),
        }
    }
}

/// What the CLI prints, refreshed once per second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SenderStatus {
    pub name: String,
    pub streaming_to: Option<String>,
    pub endpoint: Option<SocketAddr>,
    pub link: Option<LivenessState>,
    pub keepalive_age: Option<f64>,
    pub reconnects: u64,
    /// Datagrams the socket refused since the start.
    pub send_errors: u64,
    pub quality: StreamQuality,
    pub volume: f32,
    pub muted: bool,
    pub phones: Vec<String>,
    pub frames: u64,
    pub zero_frames: u64,
    pub datagrams: u64,
    pub audio_playing: bool,
    /// Largest gap between drain ticks in the last second, ms.
    pub max_tick_ms: f64,
    /// Path of the stream (`None`: not streaming).
    pub path: Option<StreamPath>,
    pub profile: bridge_core::StreamProfile,
    pub internet_quality: InternetQuality,
    /// Paused by a phone's release (`used_by`: the computer that took over).
    pub released: bool,
    pub used_by: Option<String>,
    /// Wire bytes this streaming session.
    pub session_bytes: u64,
    /// ≈ MB per hour at the recent rate.
    pub megabytes_per_hour: f64,
    /// The last Tailscale poll (`Unknown` without a probe).
    pub tailscale: TailscaleState,
    /// The stream goes to a chosen address ([`SenderService::choose_host`]),
    /// not a Bonjour receiver.
    pub host_target: bool,
    /// Media control (`None`: started without a media system).
    pub media: Option<MediaStatus>,
    /// The bridge output (`None`: started without [`SenderHooks::output`]).
    pub output: Option<OutputState>,
    /// The tailnet address book (receiver service → tailnet addresses),
    /// learnt from phones' hellos and seeded from
    /// [`SenderServiceConfig::tailnet_book`]: a tray saves it.
    pub tailnet_book: BTreeMap<String, Vec<String>>,
}

/// What a sender start may add beyond [`SenderServiceConfig`] (not
/// `Clone`, so kept apart from it).
#[derive(Default)]
pub struct SenderHooks {
    /// The capture device is the bridge output: its volume keys are the
    /// gain and, when it follows the default output, streaming does too
    /// (see `sender_output`).
    pub output: Option<OutputLink>,
    /// Called on the control thread when a run starts (`true`) or stops
    /// (`false`), before the pipeline sees it: the owner opens the capture
    /// only while streaming (a process tap shows the system's recording
    /// indicator). It must not block.
    pub on_run: Option<Box<dyn Fn(bool) + Send>>,
}

/// The sender's receiver choice as a tray saves it, so a restart streams
/// where the sender did ([`SenderService::selection`]). Unlike
/// [`SenderStatus`] (once a second) it is published as soon as the choice
/// changes, before the replies to the phones go out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SenderSelection {
    /// The receiver picked by service name: at start, on this computer,
    /// or by a phone's `connect`
    /// ([`SenderController::selected_receiver`]). `None`: automatic, or a
    /// chosen host. Never empty.
    pub receiver: Option<String>,
    /// The host chosen on this computer ([`SenderService::choose_host`],
    /// or the stored host at start); a phone's `connect` clears it.
    pub host: Option<String>,
    /// Bumped whenever `receiver` or `host` changes, whoever changed it (a
    /// phone, this computer): a tray reconciles only on a new generation.
    pub generation: u64,
    /// A pick sent from this computer ([`LocalCommand::SelectReceiver`],
    /// [`SenderService::choose_host`]) is not applied yet: this selection
    /// is from before it, and the pick will replace it.
    pub pending: bool,
}

/// [`SenderSelection`] with the last pick from this computer it includes.
#[derive(Clone, Debug, Default)]
struct PublishedSelection {
    selection: SenderSelection,
    /// The ticket of the last pick from this computer applied.
    applied: u64,
}

impl PublishedSelection {
    fn of(controller: &SenderController) -> Self {
        Self {
            selection: SenderSelection {
                receiver: controller.selected_receiver().map(str::to_owned),
                host: controller.chosen_host().map(str::to_owned),
                generation: 0,
                pending: false,
            },
            applied: 0,
        }
    }
}

/// Media control as a tray shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaStatus {
    /// The phone's play / pause / next / previous reach this computer's
    /// player (false: the phone falls back to muting).
    pub can_control: bool,
    /// Why Now Playing cannot be read (`None`: it can, or nothing reported
    /// yet).
    pub problem: Option<String>,
    /// What plays, as the phones get it but without the picture
    /// (`artwork` is `None`: see [`SenderService::artwork`]), so a status
    /// stays small to clone.
    pub now_playing: Option<NowPlayingInfo>,
    /// [`artwork_key`] of the large artwork (`None`: no picture).
    pub artwork_key: Option<String>,
}

/// The 1 Hz stats line (`sender-stats.jsonl`), close to the Swift sender's.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SenderStatsLine {
    timestamp: f64,
    mode: &'static str,
    receiver: String,
    endpoint: String,
    link: &'static str,
    keepalive_age_ms: f64,
    reconnects: u64,
    send_errors: u64,
    codec: &'static str,
    quality: &'static str,
    volume: f32,
    packets_sent: u64,
    bytes_sent: u64,
    frames: u64,
    zero_frames: u64,
    max_tick_ms: f64,
    max_tick_body_ms: f64,
    ring_fill_samples: usize,
    ring_dropped_samples: usize,
    samples_captured: usize,
    audio_playing: bool,
    phones: usize,
    /// Swift: the path's display name while streaming, else "".
    path: &'static str,
    /// "lan" / "wan".
    profile: &'static str,
    bytes_total: u64,
    mb_per_hour: f64,
}

/// One line of `sender-events.jsonl`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SenderEventLine<'a> {
    timestamp: f64,
    event: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<u64>,
    /// The session's address kind (lan, tailnet, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<NetworkAddressKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
    /// What a phone command asked for (mute, volume, quality, ...) or the
    /// version of a rejected frame.
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<serde_json::Value>,
    /// The command came before the session's hello, so it was ignored.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    before_hello: bool,
}

impl<'a> SenderEventLine<'a> {
    fn new(event: &'a str, session: Option<u64>, kind: Option<NetworkAddressKind>) -> Self {
        Self { timestamp: unix_timestamp(), event, session, kind, endpoint: None, value: None, before_hello: false }
    }
}

/// The event name and value logged for a control message (`None`: not
/// logged). Never the phone's name (the hello is logged without it).
fn message_event(message: &ControlMessage) -> Option<(&'static str, Option<serde_json::Value>)> {
    use serde_json::{json, to_value};
    let value = match message {
        ControlMessage::Hello(_)
        | ControlMessage::Connect
        | ControlMessage::Disconnect
        | ControlMessage::Release { .. }
        | ControlMessage::MicState(_) => None,
        // The f32's shortest text (0.8, not 0.800000011920929), as on the wire.
        ControlMessage::SetVolume(volume) => volume.to_string().parse::<f64>().ok().map(|v| json!(v)),
        ControlMessage::SetMuted(muted) => Some(json!(muted)),
        ControlMessage::SetQuality(quality) => to_value(quality).ok(),
        ControlMessage::SetInternetQuality(quality) => to_value(quality).ok(),
        ControlMessage::Media(command) => to_value(command).ok(),
        // Mac → phone only.
        ControlMessage::Status(_)
        | ControlMessage::Claim
        | ControlMessage::NowPlaying(_)
        | ControlMessage::MicStart
        | ControlMessage::MicStop => return None,
    };
    Some((message.type_name(), value))
}

/// What the owner (a tray or the CLI) asks of the control thread.
#[derive(Clone, Debug, PartialEq)]
enum ServiceRequest {
    /// The name Bonjour registered.
    SetName(String),
    /// A problem to show on the phone (`None`: cleared).
    SetProblem(Option<String>),
    /// "Resume streaming" after another computer took the phone over.
    ResumeAfterRelease,
    /// Volume, mute, quality or receiver pick from this computer's UI; a
    /// receiver pick carries its ticket ([`SenderSelection::pending`]).
    Local(LocalCommand, Option<u64>),
    /// "Use iPhone as output" (with an output port that follows).
    UseBridgeOutput,
    /// "Switch back to …".
    SwitchBackOutput,
    /// A receiver address chosen in this computer's UI (`None`: back to
    /// the Bonjour receivers), with its ticket.
    ChooseHost(Option<SocketAddr>, u64),
    /// Previous, play / pause or next from this computer's UI, for its own
    /// player (the media system the phone's commands reach).
    Media(MediaCommand),
}

/// What the control thread tells the pipeline thread.
struct PipelineControl {
    settings: Mutex<SenderSettings>,
    /// Bumped on every run start or stop.
    generation: AtomicU64,
    running: AtomicBool,
    stop: AtomicBool,
}

/// What the pipeline thread reports back.
#[derive(Clone, Copy, Debug, Default)]
struct PipelineReport {
    frames: u64,
    zero_frames: u64,
    datagrams: u64,
    last_codec: Option<AudioCodec>,
    audible: bool,
    max_tick_gap: f64,
    /// Longest pass (tick start to the last datagram), seconds: tells a
    /// stall inside the pass from a late wake-up.
    max_tick_body: f64,
    ring_fill: usize,
    ring_dropped: usize,
    captured: usize,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The lock if it is free right now (a poisoned lock counts as free).
fn try_lock<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

pub struct SenderService {
    control_port: u16,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<SenderStatus>>,
    /// The Now Playing artwork, kept out of [`SenderStatus`] so that a
    /// status clone does not copy the picture ([`Self::artwork`]).
    artwork: Arc<Mutex<Option<Arc<Vec<u8>>>>>,
    selection: Arc<Mutex<PublishedSelection>>,
    /// The ticket of the last pick sent from this computer. Held while
    /// the pick is sent, so tickets reach the control thread in order
    /// whichever thread sends them.
    picks_sent: Mutex<u64>,
    requests: std::sync::mpsc::Sender<ServiceRequest>,
    threads: Vec<JoinHandle<()>>,
    /// The mic's published report and its engine (`None`: no mic system).
    mic: Option<(Arc<Mutex<MicReport>>, Arc<MicEngine>)>,
    /// The output peaks the framer raises ([`Self::send_level`]).
    level: Arc<FrameLevel>,
}

impl SenderService {
    /// Starts the control listener, the audio socket and both threads.
    /// `browse` delivers `_macaudiobridge._udp` events.
    pub fn start(
        config: SenderServiceConfig,
        source: Box<dyn SenderSource>,
        browse: Receiver<BrowseEvent>,
        clock: Arc<dyn Clock>,
    ) -> io::Result<Self> {
        Self::start_with_media(config, source, browse, clock, None)
    }

    /// [`Self::start`] plus media control through `media` (`None`: none;
    /// the phone then falls back to muting for play / pause).
    pub fn start_with_media(
        config: SenderServiceConfig,
        source: Box<dyn SenderSource>,
        browse: Receiver<BrowseEvent>,
        clock: Arc<dyn Clock>,
        media: Option<Box<dyn MediaSystem>>,
    ) -> io::Result<Self> {
        Self::start_with_hooks(config, source, browse, clock, media, SenderHooks::default())
    }

    /// [`Self::start_with_media`] plus the bridge output and the run hook
    /// ([`SenderHooks`]).
    pub fn start_with_hooks(
        config: SenderServiceConfig,
        source: Box<dyn SenderSource>,
        browse: Receiver<BrowseEvent>,
        clock: Arc<dyn Clock>,
        media: Option<Box<dyn MediaSystem>>,
        hooks: SenderHooks,
    ) -> io::Result<Self> {
        let (server, events) = ControlServer::start(config.control_port)?;
        let control_port = server.port();
        let udp = Arc::new(UdpSender::start(Arc::clone(&clock))?);
        let mic = config.mic.as_ref().map(|source| {
            let engine = Arc::new(MicEngine::new());
            udp.set_mic_engine(Arc::clone(&engine));
            MicRunner::new(source.make(), engine)
        });
        let mic_handles = mic.as_ref().map(|runner| (runner.report(), runner.engine()));
        let framer = SenderFramer::new(&config.identity.source_id);
        let level = framer.level();
        let core = SenderCore::new(source, framer);
        let pipeline = Arc::new(PipelineControl {
            settings: Mutex::new(SenderSettings { gain: config.volume, ..Default::default() }),
            generation: AtomicU64::new(0),
            running: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let report = Arc::new(Mutex::new(PipelineReport::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(SenderStatus::default()));
        let artwork: Arc<Mutex<Option<Arc<Vec<u8>>>>> = Arc::default();
        let (requests_tx, requests_rx) = std::sync::mpsc::channel();
        let writer = |path: &Option<PathBuf>| -> io::Result<Option<RollingJsonlWriter>> {
            path.as_ref().map(|p| RollingJsonlWriter::new(p, RollingJsonlWriter::DEFAULT_MAX_BYTES)).transpose()
        };
        let stats = writer(&config.stats_path)?;
        let event_log = writer(&config.events_path)?;
        let tailscale = config.tailscale_probe.clone().map(TailscaleMonitor::start).transpose()?;

        let pipeline_thread = {
            let (pipeline, report, udp, clock) =
                (Arc::clone(&pipeline), Arc::clone(&report), Arc::clone(&udp), Arc::clone(&clock));
            std::thread::Builder::new()
                .name("sender-pipeline".into())
                .spawn(move || pipeline_loop(core, &pipeline, &report, &udp, clock.as_ref()))?
        };
        let mut controller =
            SenderController::new(config.identity.clone(), config.stored_receiver.as_deref(), config.quality, clock.now());
        controller.set_local_volume(config.volume);
        controller.set_initial_internet_quality(config.internet_quality);
        controller.seed_tailnet_book(&config.tailnet_book, clock.now());
        let mut path = ReceiverPath::new();
        if let Some(host) = config.stored_host {
            path.set_host_port(Some(host.port()));
            // No sessions yet: nothing to send.
            let _ = controller.choose_host(Some(&host.ip().to_string()), clock.now());
        }
        if let Some(link) = hooks.output {
            // No sessions yet: nothing to send.
            let _ = controller.attach_output(link, clock.now());
            // The output side from the start, not only after the first pass
            // (a reader would take "no output state" for a missing driver).
            lock(&status).output = controller.output_state();
        }
        // The start's choice is the selection from the first moment.
        let selection = Arc::new(Mutex::new(PublishedSelection::of(&controller)));
        let control_thread = {
            let (stop, status) = (Arc::clone(&stop), Arc::clone(&status));
            let mut runner = ControlRunner {
                controller,
                server,
                udp,
                pipeline: Arc::clone(&pipeline),
                report,
                clock,
                stats,
                event_log,
                session_kinds: HashMap::new(),
                path,
                usage: DataUsageMeter::default(),
                last_stream: None,
                tailscale,
                media: media.map(MediaLink::start),
                selection: Arc::clone(&selection),
                artwork: Arc::clone(&artwork),
                on_run: hooks.on_run,
                mic,
            };
            let spawned = std::thread::Builder::new()
                .name("sender-control".into())
                .spawn(move || runner.run(&events, &browse, &requests_rx, &stop, &status));
            match spawned {
                Ok(thread) => thread,
                Err(e) => {
                    // Only the control thread stops the pipeline thread.
                    pipeline.stop.store(true, Ordering::SeqCst);
                    let _ = pipeline_thread.join();
                    return Err(e);
                }
            }
        };
        Ok(Self {
            control_port,
            stop,
            status,
            artwork,
            selection,
            picks_sent: Mutex::new(0),
            requests: requests_tx,
            threads: vec![control_thread, pipeline_thread],
            mic: mic_handles,
            level,
        })
    }

    /// The phone mic's status (`None`: started without a mic system).
    pub fn mic(&self) -> Option<MicReport> {
        self.mic.as_ref().map(|(report, _)| lock(report).clone())
    }

    /// The level of what the call hears (decaying RMS, 0...1). Cheap: for a
    /// meter polled several times a second.
    pub fn mic_level(&self) -> f32 {
        self.mic.as_ref().map_or(0.0, |(_, engine)| engine.level())
    }

    /// `[left, right]` peaks of what went out since the last call (after
    /// the gain, 0 ..= 1). Cheap: for a meter polled several times a second.
    pub fn send_level(&self) -> [f32; 2] {
        self.level.take()
    }

    pub fn control_port(&self) -> u16 {
        self.control_port
    }

    /// The name Bonjour registered (it may rename on a conflict).
    pub fn set_name(&self, name: String) {
        let _ = self.requests.send(ServiceRequest::SetName(name));
    }

    /// A problem to show on every phone's status (capture failed, …);
    /// `None` clears it. Streaming goes on, as in Swift.
    pub fn set_problem(&self, problem: Option<String>) {
        let _ = self.requests.send(ServiceRequest::SetProblem(problem));
    }

    /// "Resume streaming" after another computer took the phone over:
    /// streams again and claims the phone (Swift `resumeAfterRelease`).
    pub fn resume_after_release(&self) {
        let _ = self.requests.send(ServiceRequest::ResumeAfterRelease);
    }

    /// "Use iPhone as output": makes the bridge the default output
    /// (remembering the current one); the phone streamed to is claimed.
    /// Only with an output port that follows the default output.
    pub fn use_bridge_output(&self) {
        let _ = self.requests.send(ServiceRequest::UseBridgeOutput);
    }

    /// "Switch back to …": restores the remembered output (else the
    /// built-in one, else any other).
    pub fn switch_back_output(&self) {
        let _ = self.requests.send(ServiceRequest::SwitchBackOutput);
    }

    pub fn status(&self) -> SenderStatus {
        lock(&self.status).clone()
    }

    /// The JPEG whose key [`MediaStatus::artwork_key`] names (`None`:
    /// nothing plays or it has no picture). A shared handle, not a copy.
    pub fn artwork(&self) -> Option<Arc<Vec<u8>>> {
        lock(&self.artwork).clone()
    }

    /// The receiver choice now (published as it changes, not once a
    /// second).
    pub fn selection(&self) -> SenderSelection {
        let sent = *lock(&self.picks_sent);
        let published = lock(&self.selection);
        SenderSelection { pending: published.applied < sent, ..published.selection.clone() }
    }

    /// Sends a pick from this computer with the next ticket.
    fn send_pick(&self, request: impl FnOnce(u64) -> ServiceRequest) {
        let mut sent = lock(&self.picks_sent);
        *sent += 1;
        let _ = self.requests.send(request(*sent));
    }

    /// Volume, mute, quality or receiver pick from this computer's UI
    /// (applied on the control thread; [`Self::status`] shows it within
    /// a second, [`Self::selection`] marks a pick pending until then).
    pub fn command(&self, command: LocalCommand) {
        if matches!(command, LocalCommand::SelectReceiver(_)) {
            self.send_pick(|ticket| ServiceRequest::Local(command, Some(ticket)));
        } else {
            let _ = self.requests.send(ServiceRequest::Local(command, None));
        }
    }

    /// Streams to `address` (an IP literal and the receiver's UDP port)
    /// even while Bonjour receivers are visible (Swift `chooseHost`, the
    /// "Manual address"); `None` goes back to the receivers (automatic;
    /// send [`LocalCommand::SelectReceiver`] after it to restore a pick).
    pub fn choose_host(&self, address: Option<SocketAddr>) {
        self.send_pick(|ticket| ServiceRequest::ChooseHost(address, ticket));
    }

    /// Previous, play / pause or next for this computer's player, through
    /// the media system the phone's commands reach (no phone needed; a
    /// no-op when started without one).
    pub fn media(&self, command: MediaCommand) {
        let _ = self.requests.send(ServiceRequest::Media(command));
    }

    /// Stops the threads and returns the final selection: picks sent from
    /// this computer and phone messages that arrived before the stop are
    /// in it (a tray saves it, so the next start streams where this one
    /// did).
    pub fn stop(mut self) -> SenderSelection {
        self.shutdown();
        self.selection()
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for SenderService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// MARK: - Pipeline thread

fn pipeline_loop(
    mut core: SenderCore,
    control: &PipelineControl,
    report: &Mutex<PipelineReport>,
    udp: &UdpSender,
    clock: &dyn Clock,
) {
    thread_qos::raise_pipeline_thread();
    let mut generation = 0;
    let mut next = Instant::now();
    let mut last_tick: Option<Instant> = None;
    let (mut max_gap, mut max_body) = (0.0f64, 0.0f64);
    // Nothing on this thread waits for a lock another thread may hold:
    // the settings, the target and the report go through `try_lock`
    // (Swift reads gain and encoding from atomics on its drain path).
    let mut settings = *lock(&control.settings);
    let mut target = TargetCache::default();
    while !control.stop.load(Ordering::SeqCst) {
        next += DRAIN_TICK;
        let now_instant = Instant::now();
        if let Some(wait) = next.checked_duration_since(now_instant) {
            std::thread::sleep(wait);
        } else if now_instant.duration_since(next) > Duration::from_millis(100) {
            // Far behind (suspended): restart the deadline grid.
            next = now_instant;
        }
        let tick = Instant::now();
        if let Some(last) = last_tick {
            max_gap = max_gap.max(tick.duration_since(last).as_secs_f64());
        }
        last_tick = Some(tick);
        let current = control.generation.load(Ordering::SeqCst);
        if current != generation {
            generation = current;
            if control.running.load(Ordering::SeqCst) {
                core.start_run(clock.now());
            } else {
                core.stop_run();
            }
        }
        if let Some(fresh) = try_lock(&control.settings) {
            settings = *fresh;
        }
        udp.refresh(&mut target);
        core.tick_with_clock(&|| clock.now(), settings, &mut |datagram| udp.send_cached(&target, datagram));
        max_body = max_body.max(tick.elapsed().as_secs_f64());
        if let Some(mut r) = try_lock(report) {
            let counters = core.counters();
            let diagnostics = core.source_diagnostics();
            r.frames = counters.frames;
            r.zero_frames = counters.zero_frames;
            r.datagrams = counters.datagrams;
            r.last_codec = counters.last_codec;
            r.audible = core.audible_within(SenderController::AUDIBLE_WINDOW);
            r.max_tick_gap = r.max_tick_gap.max(max_gap);
            r.max_tick_body = r.max_tick_body.max(max_body);
            r.ring_fill = diagnostics.fill_samples;
            r.ring_dropped = diagnostics.dropped_samples;
            r.captured = diagnostics.captured_samples;
            max_gap = 0.0;
            max_body = 0.0;
        }
    }
}

// MARK: - Control thread

struct ControlRunner {
    controller: SenderController,
    server: ControlServer,
    udp: Arc<UdpSender>,
    pipeline: Arc<PipelineControl>,
    report: Arc<Mutex<PipelineReport>>,
    clock: Arc<dyn Clock>,
    stats: Option<RollingJsonlWriter>,
    event_log: Option<RollingJsonlWriter>,
    /// Address kind of each open session (for the event log).
    session_kinds: HashMap<u64, NetworkAddressKind>,
    /// The receivers seen, the local / tailnet path and the address the
    /// UDP sender is pointed at.
    path: ReceiverPath,
    usage: DataUsageMeter,
    /// The stream target the pipeline last saw.
    last_stream: Option<ReceiverTarget>,
    tailscale: Option<TailscaleMonitor>,
    media: Option<MediaLink>,
    artwork: Arc<Mutex<Option<Arc<Vec<u8>>>>>,
    /// [`SenderService::selection`], published by [`Self::publish_selection`].
    selection: Arc<Mutex<PublishedSelection>>,
    /// [`SenderHooks::on_run`].
    on_run: Option<Box<dyn Fn(bool) + Send>>,
    /// The phone microphone (`None`: no mic system).
    mic: Option<MicRunner>,
}

impl ControlRunner {
    fn run(
        &mut self,
        events: &Receiver<ServerEvent>,
        browse: &Receiver<BrowseEvent>,
        requests: &Receiver<ServiceRequest>,
        stop: &AtomicBool,
        status: &Mutex<SenderStatus>,
    ) {
        thread_qos::raise_to_user_interactive();
        let mut next_liveness = self.clock.now() + LIVENESS_INTERVAL;
        let mut next_stats = self.clock.now() + STATS_INTERVAL;
        let mut previous_frames = (0, 0);
        while !stop.load(Ordering::SeqCst) {
            let now = self.clock.now();
            while let Ok(request) = requests.try_recv() {
                let (commands, ticket) = self.request(request, now);
                // Published before the replies: a phone that stopped
                // reading stalls `execute`, not the selection.
                self.publish_selection(ticket);
                self.execute(commands);
            }
            if self.controller.take_output_changes() {
                let commands = self.controller.output_changed(now);
                self.execute(commands);
            }
            if let Some((state, status)) = self.tailscale.as_ref().and_then(TailscaleMonitor::latest) {
                let commands = self.controller.set_tailscale(state, status, now);
                self.execute(commands);
            }
            let mut receivers_changed = false;
            while let Ok(event) = browse.try_recv() {
                receivers_changed |= self.path.browse_event(event);
            }
            if receivers_changed {
                let names = self.path.names();
                let commands = self.controller.receivers_changed(&names, now);
                self.execute(commands);
            }
            while let Ok(event) = events.try_recv() {
                self.log_server_event(&event);
                let commands = match event {
                    ServerEvent::Opened(id, peer) => {
                        self.controller.session_opened(id, peer);
                        Vec::new()
                    }
                    ServerEvent::Message(id, message) => {
                        let mic = matches!(message, ControlMessage::MicState(_)).then(|| message.clone());
                        let media = self
                            .media
                            .as_ref()
                            .filter(|_| matches!(message, ControlMessage::Hello(_) | ControlMessage::Media(_)))
                            .map(|_| message.clone());
                        let mut commands = self.controller.handle(id, message, now);
                        if let (Some(link), Some(message)) = (self.media.as_mut(), media) {
                            commands.extend(link.message(id, &message, self.controller.has_hello(id)));
                        }
                        if let (Some(runner), Some(message)) = (self.mic.as_mut(), mic) {
                            commands.extend(runner.message(id, &message, &self.controller, now));
                        }
                        commands
                    }
                    ServerEvent::Rejected(..) => Vec::new(),
                    ServerEvent::Closed(id) => {
                        if let Some(runner) = self.mic.as_mut() {
                            runner.session_closed(id);
                        }
                        self.controller.session_closed(id, now)
                    }
                };
                // A phone's `connect` is in the selection before the
                // statuses go out (see above).
                self.publish_selection(None);
                self.execute(commands);
            }
            if let Some(link) = self.media.as_mut() {
                // Each phone's artwork budget comes from its hello (protocol
                // version, expensive path).
                let phones: Vec<PhoneBudget> =
                    self.controller.hellos().into_iter().map(|(id, hello)| phone_budget(id, hello)).collect();
                let commands = link.poll(now, unix_timestamp(), &phones);
                self.execute(commands);
            }
            self.apply_state(now);
            let mic_commands = self.mic.as_mut().map(|runner| runner.poll(&self.controller, now)).unwrap_or_default();
            self.execute(mic_commands);
            if now >= next_liveness {
                next_liveness = now + LIVENESS_INTERVAL;
                let timeout = self.controller.profile().liveness_timeout();
                if self.udp.check_liveness(timeout) == LivenessDecision::Reconnect {
                    // The current path failed: the next path, or resolve
                    // again (the phone may have a new address).
                    let target = self.controller.stream_target().cloned();
                    let peer = self.session_peer(target.as_ref());
                    let tailnet = self.tailnet_addresses(target.as_ref());
                    let tailnet_usable = self.controller.internet().tailscale_state().tailnet_usable();
                    let inputs = PathInputs { session_peer: peer, tailnet_addresses: &tailnet, tailnet_usable };
                    let address = self.path.reconnect(target.as_ref(), &inputs, now);
                    self.log_event("reconnect", None, None, address);
                    self.udp.set_target(address);
                    self.update_link(now);
                }
            }
            if now >= next_stats {
                next_stats = now + STATS_INTERVAL;
                previous_frames = self.second_pass(now, previous_frames, status);
            }
            std::thread::sleep(CONTROL_POLL);
        }
        if let (Some(_), Some(on_run)) = (&self.last_stream, &self.on_run) {
            on_run(false);
        }
        let mic_commands = self.mic.as_mut().map(MicRunner::shutdown).unwrap_or_default();
        self.execute(mic_commands);
        self.final_selection(events, requests);
        self.pipeline.stop.store(true, Ordering::SeqCst);
        self.udp.set_target(None);
        // Stops the media system (its adapter child) before the thread ends.
        self.media = None;
    }

    /// A request from the owner (the tray or the CLI), and the ticket of
    /// the pick it carried.
    fn request(&mut self, request: ServiceRequest, now: f64) -> (Vec<SenderCommand>, Option<u64>) {
        match request {
            ServiceRequest::SetName(name) => (self.controller.set_name(name, now), None),
            ServiceRequest::SetProblem(problem) => (self.controller.set_problem(problem, now), None),
            ServiceRequest::ResumeAfterRelease => {
                self.log_event("resume", None, None, None);
                (self.controller.resume_after_release(now), None)
            }
            ServiceRequest::Local(command, ticket) => (self.controller.local(command, now), ticket),
            ServiceRequest::UseBridgeOutput => {
                self.log_event("useBridgeOutput", None, None, None);
                (self.controller.use_bridge_output(now), None)
            }
            ServiceRequest::SwitchBackOutput => {
                self.log_event("switchBackOutput", None, None, None);
                (self.controller.switch_back_output(now), None)
            }
            ServiceRequest::ChooseHost(address, ticket) => {
                self.path.set_host_port(address.map(|a| a.port()));
                let host = address.map(|a| a.ip().to_string());
                (self.controller.choose_host(host.as_deref(), now), Some(ticket))
            }
            ServiceRequest::Media(command) => {
                if let Some(link) = &mut self.media {
                    link.perform(command);
                }
                (Vec::new(), None)
            }
        }
    }

    /// Publishes the receiver choice (a new generation if it changed) and,
    /// in the same step, the pick from this computer it includes: a
    /// selection never shows a pick applied without its result.
    fn publish_selection(&mut self, applied: Option<u64>) {
        let receiver = self.controller.selected_receiver();
        let host = self.controller.chosen_host();
        let mut published = lock(&self.selection);
        if let Some(ticket) = applied {
            published.applied = ticket;
        }
        let current = &mut published.selection;
        if current.receiver.as_deref() != receiver || current.host.as_deref() != host {
            current.receiver = receiver.map(str::to_owned);
            current.host = host.map(str::to_owned);
            current.generation += 1;
        }
    }

    /// At stop: the picks from this computer and the phone messages that
    /// arrived before it still count for the selection a tray saves. The
    /// replies are not sent (the sessions close) and media commands are
    /// not carried out.
    fn final_selection(&mut self, events: &Receiver<ServerEvent>, requests: &Receiver<ServiceRequest>) {
        let now = self.clock.now();
        let pending: Vec<ServiceRequest> = requests.try_iter().collect();
        // A switch back asked for right before the stop (automatic mode
        // turned off) still gives the Mac its output back: nothing will
        // capture the bridge any more.
        if pending.iter().any(|r| matches!(r, ServiceRequest::SwitchBackOutput)) {
            self.log_event("switchBackOutput", None, None, None);
            let _ = self.controller.switch_back_output(now);
        }
        // A Connect replayed here must not switch the Mac's output with no
        // sender left to stream.
        self.controller.detach_output();
        for request in pending {
            if matches!(request, ServiceRequest::SwitchBackOutput | ServiceRequest::Media(_)) {
                continue;
            }
            let (_, ticket) = self.request(request, now);
            self.publish_selection(ticket);
        }
        while let Ok(event) = events.try_recv() {
            let _ = match event {
                ServerEvent::Opened(id, peer) => {
                    self.controller.session_opened(id, peer);
                    Vec::new()
                }
                ServerEvent::Message(_, ControlMessage::Media(_)) | ServerEvent::Rejected(..) => Vec::new(),
                ServerEvent::Message(id, message) => self.controller.handle(id, message, now),
                ServerEvent::Closed(id) => self.controller.session_closed(id, now),
            };
        }
        self.publish_selection(None);
    }

    fn execute(&mut self, commands: Vec<SenderCommand>) {
        for command in commands {
            match command {
                SenderCommand::Send(id, message) => self.server.send(id, &message),
                SenderCommand::Close(id) => self.server.close(id),
            }
        }
    }

    /// The tailnet addresses of the phone receiving on `target`.
    fn tailnet_addresses(&self, target: Option<&ReceiverTarget>) -> Vec<String> {
        match target {
            Some(ReceiverTarget::Service(name)) => self.controller.tailnet_addresses_for(name).to_vec(),
            _ => Vec::new(),
        }
    }

    /// Decides profile and path from the address streamed to (Swift
    /// `updateProfile`).
    fn update_link(&mut self, now: f64) {
        let target = self.controller.stream_target().cloned();
        let expensive = self.udp.snapshot().peer_flags.contains(KeepaliveFlags::EXPENSIVE_PATH);
        let link = self.controller.internet().decide_link(target.is_some(), self.path.current(), target.as_ref(), expensive);
        let commands = self.controller.set_link(link, now);
        self.execute(commands);
    }

    /// The peer of the control session of the phone receiving on `target`.
    fn session_peer(&self, target: Option<&ReceiverTarget>) -> Option<SocketAddr> {
        match target? {
            ReceiverTarget::Service(name) => self.controller.peer_for_service(name),
            ReceiverTarget::Host(_) => None,
        }
    }

    fn log_server_event(&mut self, event: &ServerEvent) {
        match event {
            ServerEvent::Opened(id, peer) => {
                let kind = NetworkAddress::kind_of(peer.ip());
                self.session_kinds.insert(*id, kind);
                self.log_event("sessionOpened", Some(*id), Some(kind), None);
            }
            ServerEvent::Closed(id) => {
                let kind = self.session_kinds.remove(id);
                self.log_event("sessionClosed", Some(*id), kind, None);
            }
            ServerEvent::Message(id, message) => {
                let Some((name, value)) = message_event(message) else { return };
                let mut line = SenderEventLine::new(name, Some(*id), self.session_kinds.get(id).copied());
                line.value = value;
                // Called before the controller sees the message.
                line.before_hello = !matches!(message, ControlMessage::Hello(_)) && !self.controller.has_hello(*id);
                self.write_event(&line);
            }
            ServerEvent::Rejected(id, error) => {
                let (name, value) = match error {
                    ControlProtocolError::VersionMismatch(version) => ("versionMismatch", Some((*version).into())),
                    ControlProtocolError::Malformed => ("malformedFrame", None),
                    ControlProtocolError::FrameTooLarge(_) | ControlProtocolError::EmptyFrame => ("badFraming", None),
                };
                let mut line = SenderEventLine::new(name, Some(*id), self.session_kinds.get(id).copied());
                line.value = value;
                self.write_event(&line);
            }
        }
    }

    fn log_event(&self, event: &str, session: Option<u64>, kind: Option<NetworkAddressKind>, endpoint: Option<SocketAddr>) {
        let mut line = SenderEventLine::new(event, session, kind);
        line.endpoint = endpoint.map(|a| a.to_string());
        self.write_event(&line);
    }

    fn write_event(&self, line: &SenderEventLine<'_>) {
        let Some(log) = &self.event_log else { return };
        if let Ok(bytes) = serde_json::to_vec(line) {
            log.append(bytes);
        }
    }

    /// Carries the controller's state to the pipeline and the socket.
    fn apply_state(&mut self, now: f64) {
        let target = self.controller.stream_target().cloned();
        if target != self.last_stream {
            let was_streaming = self.last_stream.is_some();
            self.last_stream = target.clone();
            if target.is_some() != was_streaming {
                // A run starts or stops; a receiver change keeps the run
                // (Swift replaces only the connection).
                if let Some(on_run) = &self.on_run {
                    on_run(target.is_some());
                }
                self.pipeline.running.store(target.is_some(), Ordering::SeqCst);
                self.pipeline.generation.fetch_add(1, Ordering::SeqCst);
                if target.is_some() {
                    self.usage.reset();
                }
            }
        }
        let peer = self.session_peer(target.as_ref());
        let tailnet = self.tailnet_addresses(target.as_ref());
        let tailnet_usable = self.controller.internet().tailscale_state().tailnet_usable();
        let inputs = PathInputs { session_peer: peer, tailnet_addresses: &tailnet, tailnet_usable };
        if let Some(address) = self.path.update(target.as_ref(), &inputs, now) {
            self.log_event("target", None, None, address);
            self.udp.set_target(address);
        }
        self.update_link(now);
        if let Some(monitor) = &self.tailscale {
            monitor.set_active(target.is_some());
        }
        let mut settings = lock(&self.pipeline.settings);
        settings.gain = self.controller.gain();
        settings.encoding = self.controller.encoding();
        settings.profile = self.controller.profile();
    }

    fn second_pass(&mut self, now: f64, previous: (u64, u64), status: &Mutex<SenderStatus>) -> (u64, u64) {
        let (report, body) = {
            let mut r = lock(&self.report);
            (std::mem::take(&mut r.max_tick_gap), std::mem::take(&mut r.max_tick_body))
        };
        let pipeline = *lock(&self.report);
        let (datagrams, bytes) = self.udp.take_sent_counts();
        let streaming = self.controller.stream_target().is_some();
        let link_state = self.controller.internet().link();
        if streaming {
            self.usage.record(datagrams as usize, bytes as usize, link_state.path);
        }
        // Keepalives from the address the path chose (set_target resets
        // the link, so an Alive here belongs to the current connection).
        let snapshot = self.udp.snapshot();
        if snapshot.link == Some(LivenessState::Alive)
            && snapshot.keepalive_age.is_some()
            && snapshot.target == self.path.current().map(crate::udp_sender::canonical)
        {
            self.path.alive(now);
        }
        self.controller.set_report(StreamReport {
            audio_playing: pipeline.audible,
            session_bytes: self.usage.total_bytes() as u64,
            megabytes_per_hour: self.usage.megabytes_per_hour(),
        });
        let commands = self.controller.tick(now);
        self.execute(commands);
        let link = self.udp.snapshot();
        let quality = self.controller.quality();
        let line = SenderStatsLine {
            timestamp: unix_timestamp(),
            mode: if streaming { "streaming" } else { "waiting" },
            receiver: self.controller.stream_target().map(|t| t.display_name().to_owned()).unwrap_or_default(),
            endpoint: link.target.map(|a| a.to_string()).unwrap_or_default(),
            link: link.link.map_or("", LivenessState::raw_value),
            keepalive_age_ms: link.keepalive_age.map_or(-1.0, |a| (a * 1000.0).round()),
            reconnects: link.reconnects,
            send_errors: self.udp.send_errors(),
            codec: pipeline.last_codec.map_or("", StreamQuality::stats_name),
            quality: quality.raw_value(),
            volume: self.controller.gain(),
            packets_sent: datagrams,
            bytes_sent: bytes,
            frames: pipeline.frames - previous.0,
            zero_frames: pipeline.zero_frames - previous.1,
            max_tick_ms: (report * 1e5).round() / 100.0,
            max_tick_body_ms: (body * 1e5).round() / 100.0,
            ring_fill_samples: pipeline.ring_fill,
            ring_dropped_samples: pipeline.ring_dropped,
            samples_captured: pipeline.captured,
            audio_playing: pipeline.audible,
            phones: self.controller.phones().len(),
            path: if streaming { link_state.path.display_name() } else { "" },
            profile: link_state.profile.stats_name(),
            bytes_total: self.usage.total_bytes() as u64,
            mb_per_hour: (self.usage.megabytes_per_hour() * 10.0).round() / 10.0,
        };
        if let Some(stats) = &self.stats {
            if let Ok(bytes) = serde_json::to_vec(&line) {
                stats.append(bytes);
            }
        }
        *lock(status) = SenderStatus {
            name: self.controller.identity().name.clone(),
            streaming_to: self.controller.stream_target().map(|t| t.display_name().to_owned()),
            endpoint: link.target,
            link: link.link,
            keepalive_age: link.keepalive_age,
            reconnects: link.reconnects,
            send_errors: self.udp.send_errors(),
            quality,
            volume: self.controller.volume(),
            muted: self.controller.muted(),
            phones: self.controller.phones().into_iter().map(|(_, name)| name).collect(),
            frames: pipeline.frames,
            zero_frames: pipeline.zero_frames,
            datagrams: pipeline.datagrams,
            audio_playing: pipeline.audible,
            max_tick_ms: report * 1000.0,
            path: streaming.then_some(link_state.path),
            profile: link_state.profile,
            internet_quality: self.controller.internet_quality(),
            released: self.controller.is_released(),
            used_by: self.controller.used_by().map(str::to_owned),
            session_bytes: self.usage.total_bytes() as u64,
            megabytes_per_hour: self.usage.megabytes_per_hour(),
            tailscale: self.controller.internet().tailscale_state().clone(),
            tailnet_book: self.controller.internet().book().clone(),
            host_target: matches!(self.controller.stream_target(), Some(ReceiverTarget::Host(_))),
            media: self.media.as_ref().map(|link| {
                let mut now_playing = link.relay().now_playing(unix_timestamp());
                let picture =
                    now_playing.as_mut().and_then(|info| info.artwork.take().filter(|bytes| !bytes.is_empty()));
                let key = picture.as_deref().map(artwork_key);
                let mut slot = lock(&self.artwork);
                if picture.as_deref() != slot.as_deref().map(Vec::as_slice) {
                    *slot = picture.map(Arc::new);
                }
                MediaStatus {
                    can_control: link.can_control(),
                    problem: link.relay().problem().map(str::to_owned),
                    now_playing,
                    artwork_key: key,
                }
            }),
            output: self.controller.output_state(),
        };
        (pipeline.frames, pipeline.zero_frames)
    }
}
