//! A receiver session: UDP ingest into the jitter buffer, an optional
//! control connection to one Mac, the playout watchdog, and the event
//! thread that reports state changes to the app's listener.
//!
//! The app owns the audio device and calls the session's [`Renderer`] from
//! its render callback (see [`crate::render`]). Everything here runs on the
//! session's own threads or on the caller's thread; nothing touches the
//! audio thread.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use audio_io::{Clock, SystemClock};
use bridge_core::{AudioFormat, JitterBuffer, JitterBufferConfig, PlaybackWatchdog, PlayoutStream, WatchdogVerdict};
use bridge_engine::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, SendError, StatsLine, UdpReceiver,
    UdpReceiverConfig,
};
use bridge_proto::control::{ControlMessage, PhoneHello};
use bridge_proto::quality::StreamProfileExt;
use bridge_proto::trust::NetworkAddress;
use serde_json::Value;

use crate::events::{translate, ReceiverEvent, ReceiverListener};
use crate::render::Renderer;
use crate::types::{
    Codec, GateMode, InternetQuality, LatencyMode, MediaCommand, NetworkKind, ReceiverConfig, ReceiverError, SourceInfo,
    SourceTarget, StreamProfile, StreamQuality,
};

/// Event-thread tick: control events, sender and codec changes.
const TICK: Duration = Duration::from_millis(20);
/// Pause before trying again when a dead socket could not be rebound.
const REBIND_RETRY: Duration = Duration::from_secs(1);
/// Watchdog cadence (Swift `PlaybackController.superviseInterval`).
const WATCHDOG_INTERVAL: f64 = 0.25;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    bridge_core::realtime::assert_may_block("suite-ffi session");
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The control client and what was sent through it.
struct ControlSlot {
    client: Option<ControlClient>,
    events: Option<mpsc::Receiver<ControlEvent>>,
    target: SourceTarget,
    /// `connect` was sent and not taken back: `disconnect` on switch / stop.
    sent_connect: bool,
}

impl Default for ControlSlot {
    fn default() -> Self {
        Self { client: None, events: None, target: SourceTarget::None, sent_connect: false }
    }
}

/// What the control side has learned, for the stats.
#[derive(Default)]
struct ControlState {
    connected: bool,
    status: Option<SourceInfo>,
    name: Option<String>,
}

struct Inner {
    buffer: Arc<JitterBuffer>,
    renderer: Arc<Renderer>,
    udp: Mutex<Option<UdpReceiver>>,
    /// The bound UDP port; changes only when a rebind cannot get it back.
    port: AtomicU16,
    control: Mutex<ControlSlot>,
    state: Mutex<ControlState>,
    listener: Mutex<Option<Arc<dyn ReceiverListener>>>,
    stopping: AtomicBool,
    worker: OnceLock<ThreadId>,
    receiver_id: String,
    hello_parts: Mutex<HelloParts>,
    connect_on_status: bool,
    watchdog: bool,
    latency: Mutex<LatencyMode>,
    /// Source tags the open gate adopted (UDP receive threads), reported on
    /// the event thread as [`ReceiverEvent::SourceAdopted`].
    adopted: Mutex<mpsc::Receiver<u32>>,
}

/// The changing parts of the control hello (Swift `SourcesModel.hello()`).
struct HelloParts {
    advertised_name: String,
    network: String,
    expensive_path: bool,
    tailnet_addresses: Vec<String>,
}

/// One receiver session. Create it with [`Receiver::start`], render through
/// [`Receiver::renderer`], end it with [`Receiver::stop`] (also on drop).
///
/// The session keeps the listener until `stop`, so a listener that holds the
/// receiver forms a cycle that `stop` breaks.
#[derive(uniffi::Object)]
pub struct Receiver {
    inner: Arc<Inner>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

/// A snapshot of the session for the UI: the fields the iOS
/// `ReceiverModel.refreshStats` / `logStats` read.
#[derive(uniffi::Record, Clone, Debug, PartialEq)]
pub struct ReceiverStats {
    // Jitter buffer (cumulative counters since start, frames are 5 ms).
    pub received: u64,
    pub redundant_received: u64,
    pub played: u64,
    pub recovered: u64,
    pub lost: u64,
    pub late: u64,
    pub duplicates: u64,
    pub overflow_dropped: u64,
    pub trimmed: u64,
    pub underruns: u64,
    pub underrun_frames: u64,
    pub wait_frames: u64,
    pub rebuffers: u64,
    pub buffering_pops: u64,
    pub depth_frames: u64,
    pub target_frames: u64,
    pub jitter_ms: f64,
    pub delay_p50_ms: f64,
    pub delay_p95_ms: f64,
    pub delay_p99_ms: f64,
    pub delay_max_ms: f64,
    // Latency readout in the iOS terms.
    /// Jitter-buffer depth plus the partially played frame.
    pub buffer_ms: f64,
    pub target_ms: f64,
    /// `outputLatency + ioBufferDuration` as reported by the app.
    pub output_ms: f64,
    pub io_buffer_ms: f64,
    pub total_latency_ms: f64,
    // UDP side.
    pub datagrams: u64,
    pub bytes: u64,
    pub malformed: u64,
    pub foreign: u64,
    pub keepalives_sent: u64,
    pub sender: Option<String>,
    pub sender_network: Option<NetworkKind>,
    pub seconds_since_last_audio: Option<f64>,
    pub profile: StreamProfile,
    pub latency_mode: LatencyMode,
    // Playout reader.
    pub codec: Option<Codec>,
    pub codec_frame_ms: u32,
    pub payload_bytes: u32,
    pub concealed_frames: u64,
    pub concealments: u64,
    pub fade_outs: u64,
    pub fade_ins: u64,
    pub crossfades: u64,
    pub opus_plc_frames: u64,
    pub decode_errors: u64,
    // Render callback (since start).
    pub render_calls: u64,
    pub rendered_frames: u64,
    pub contended_renders: u64,
    /// Playout slots concealed because the jitter buffer was locked when the
    /// render callback asked (it never waits for the lock).
    pub contended_pops: u64,
    pub max_render_us: f64,
    pub max_callback_gap_ms: f64,
    pub max_pop_us: f64,
    // Control.
    pub control_connected: bool,
    pub source_name: Option<String>,
    pub streaming_to_you: bool,
}

impl Inner {
    fn hello(&self) -> PhoneHello {
        let parts = lock(&self.hello_parts);
        receiver_hello(
            &self.receiver_id,
            &parts.advertised_name,
            &parts.network,
            parts.expensive_path,
            parts.tailnet_addresses.clone(),
        )
    }

    fn start_control(&self, target: &SourceTarget) -> Result<ControlSlot, ReceiverError> {
        let Some(control_target) = target.to_control() else {
            return Ok(ControlSlot::default());
        };
        let (client, events) = ControlClient::start(ControlClientConfig::new(control_target, self.hello()))?;
        Ok(ControlSlot { client: Some(client), events: Some(events), target: target.clone(), sent_connect: false })
    }

    fn end_control(slot: ControlSlot) {
        if let Some(client) = slot.client {
            if slot.sent_connect && client.is_connected() {
                let _ = client.disconnect();
            }
            client.stop();
        }
    }

    fn with_client<R>(&self, f: impl FnOnce(&ControlClient) -> Result<R, SendError>) -> Result<R, ReceiverError> {
        if self.stopping.load(Ordering::Relaxed) {
            return Err(ReceiverError::Stopped);
        }
        let slot = lock(&self.control);
        let client = slot.client.as_ref().ok_or(ReceiverError::NotConnected)?;
        Ok(f(client)?)
    }

    fn current_sender(&self) -> Option<SocketAddr> {
        lock(&self.udp).as_ref().and_then(UdpReceiver::current_sender)
    }

    /// When the UDP socket died, binds a new one (the gate, the senders and
    /// the counters carry over). `SocketRebound` on success, `Error` when
    /// the bind failed (tried again after `REBIND_RETRY`).
    fn rebind_if_dead(&self) -> Option<ReceiverEvent> {
        let mut udp = lock(&self.udp);
        let udp = udp.as_mut().filter(|udp| udp.receive_failed())?;
        Some(match udp.rebind() {
            Ok(()) => {
                self.port.store(udp.port(), Ordering::Relaxed);
                ReceiverEvent::SocketRebound { port: udp.port() }
            }
            Err(error) => ReceiverEvent::Error { message: format!("UDP socket rebind failed: {error}") },
        })
    }

    /// Test hook: see [`UdpReceiver::inject_receive_failure`].
    #[cfg(feature = "test-support")]
    fn inject_receive_failure(&self) {
        if let Some(udp) = lock(&self.udp).as_ref() {
            udp.inject_receive_failure();
        }
    }

    /// Session bookkeeping for one control event (no listener calls here).
    fn note_control(&self, event: &ControlEvent) {
        let mut send_connect = false;
        {
            let mut state = lock(&self.state);
            match event {
                ControlEvent::Connected { .. } => state.connected = true,
                ControlEvent::Disconnected => state.connected = false,
                ControlEvent::Message(ControlMessage::Status(status)) => {
                    state.name = Some(status.name.clone());
                    state.status = Some(SourceInfo::from(status));
                    send_connect = self.connect_on_status;
                }
                _ => {}
            }
        }
        if send_connect {
            let mut slot = lock(&self.control);
            if !slot.sent_connect {
                if let Some(client) = slot.client.as_ref() {
                    if client.connect().is_ok() {
                        slot.sent_connect = true;
                    }
                }
            }
        }
    }

    fn emit(&self, events: Vec<ReceiverEvent>) {
        if events.is_empty() {
            return;
        }
        let listener = lock(&self.listener).clone();
        if let Some(listener) = listener {
            for event in events {
                listener.on_event(event);
            }
        }
    }
}

/// The event thread: control events, sender and codec changes, watchdog.
fn run_events(inner: Arc<Inner>) {
    let _ = inner.worker.set(std::thread::current().id());
    let started = Instant::now();
    let mut watchdog = PlaybackWatchdog::default();
    let mut next_watch = WATCHDOG_INTERVAL;
    let mut sender: Option<SocketAddr> = None;
    let mut stream_key: Option<(Codec, usize)> = None;
    let mut next_rebind = Instant::now();
    while !inner.stopping.load(Ordering::Relaxed) {
        let mut out = Vec::new();
        if Instant::now() >= next_rebind {
            if let Some(event) = inner.rebind_if_dead() {
                if matches!(event, ReceiverEvent::Error { .. }) {
                    next_rebind = Instant::now() + REBIND_RETRY;
                }
                out.push(event);
            }
        }
        let drained: Vec<ControlEvent> =
            lock(&inner.control).events.as_ref().map(|events| events.try_iter().collect()).unwrap_or_default();
        for event in &drained {
            inner.note_control(event);
            out.extend(translate(event));
        }
        out.extend(lock(&inner.adopted).try_iter().map(|tag| ReceiverEvent::SourceAdopted { tag }));
        let current = inner.current_sender();
        if current != sender {
            sender = current;
            out.push(ReceiverEvent::SenderChanged { address: current.map(|a| a.to_string()) });
        }
        if let Some(stream) = inner.renderer.reader_shared().stream() {
            let key = (Codec::from(stream.codec), stream.frame_slots);
            if stream_key != Some(key) {
                stream_key = Some(key);
                out.push(codec_event(&stream));
            }
        }
        let now = started.elapsed().as_secs_f64();
        if inner.watchdog && now >= next_watch {
            next_watch = now + WATCHDOG_INTERVAL;
            let stats = inner.buffer.stats();
            let calls = inner.renderer.render_calls() as usize;
            if let WatchdogVerdict::Restart(reason) = watchdog.evaluate(now, stats.received, stats.played, calls) {
                // Like Swift: record first, then restart.
                watchdog.record_restart(now);
                out.push(ReceiverEvent::AudioStalled { reason: reason.into() });
            }
        }
        inner.emit(out);
        std::thread::sleep(TICK);
    }
}

fn codec_event(stream: &PlayoutStream) -> ReceiverEvent {
    ReceiverEvent::CodecChanged {
        codec: stream.codec.into(),
        frame_ms: (stream.frame_slots * AudioFormat::FRAME_DURATION_MS) as u32,
        payload_bytes: stream.payload_bytes as u32,
    }
}

#[uniffi::export]
impl Receiver {
    /// Binds the UDP socket, starts keepalives, the control client (when
    /// `config.source` names a Mac) and the event thread. Audio plays once
    /// the app's callback calls the [`Receiver::renderer`].
    #[uniffi::constructor]
    pub fn start(
        config: ReceiverConfig,
        listener: Option<Arc<dyn ReceiverListener>>,
    ) -> Result<Arc<Self>, ReceiverError> {
        let mode = config.latency.into();
        let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(mode)));
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let (adopted_tx, adopted) = mpsc::channel();
        let udp = UdpReceiver::start(
            Arc::clone(&buffer),
            clock,
            UdpReceiverConfig {
                preferred_port: config.udp_port,
                ipv6: config.ipv6,
                expensive_path: config.expensive_path,
                latency_mode: mode,
                on_source_adopted: Some(Box::new(move |tag| {
                    // The event thread is gone only once the session stops.
                    let _ = adopted_tx.send(tag);
                })),
                ..Default::default()
            },
        )?;
        let renderer = Arc::new(Renderer::new(Arc::clone(&buffer)));
        let inner = Arc::new(Inner {
            port: AtomicU16::new(udp.port()),
            buffer,
            renderer,
            udp: Mutex::new(Some(udp)),
            control: Mutex::new(ControlSlot::default()),
            state: Mutex::new(ControlState { name: config.source.display_name(), ..Default::default() }),
            listener: Mutex::new(listener),
            stopping: AtomicBool::new(false),
            worker: OnceLock::new(),
            receiver_id: config.receiver_id,
            hello_parts: Mutex::new(HelloParts {
                advertised_name: config.advertised_name,
                network: config.network,
                expensive_path: config.expensive_path,
                tailnet_addresses: config.tailnet_addresses,
            }),
            connect_on_status: config.connect_on_status,
            watchdog: config.watchdog,
            latency: Mutex::new(config.latency),
            adopted: Mutex::new(adopted),
        });
        let slot = match inner.start_control(&config.source) {
            Ok(slot) => slot,
            Err(error) => {
                if let Some(udp) = lock(&inner.udp).take() {
                    udp.stop();
                }
                return Err(error);
            }
        };
        *lock(&inner.control) = slot;
        let worker = {
            let inner = Arc::clone(&inner);
            std::thread::Builder::new().name("suite-ffi-events".into()).spawn(move || run_events(inner))
        };
        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                let slot = std::mem::take(&mut *lock(&inner.control));
                Inner::end_control(slot);
                if let Some(udp) = lock(&inner.udp).take() {
                    udp.stop();
                }
                return Err(error.into());
            }
        };
        Ok(Arc::new(Self { inner, worker: Mutex::new(Some(worker)) }))
    }

    /// Ends the session: `disconnect` if this session sent `connect`, closes
    /// the control connection and the UDP socket, drops the listener and
    /// joins the event thread (unless called from the listener itself).
    /// Idempotent. The renderer stays valid and renders concealment, then
    /// silence.
    pub fn stop(&self) {
        if self.inner.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        // Bound first: the control lock must not be held while the client's
        // thread is joined.
        let slot = std::mem::take(&mut *lock(&self.inner.control));
        Inner::end_control(slot);
        if let Some(udp) = lock(&self.inner.udp).take() {
            udp.stop();
        }
        *lock(&self.inner.listener) = None;
        let on_worker = self.inner.worker.get() == Some(&std::thread::current().id());
        if let Some(worker) = lock(&self.worker).take() {
            if !on_worker {
                let _ = worker.join();
            }
        }
    }

    /// The renderer the app's audio callback pulls (same object every call).
    pub fn renderer(&self) -> Arc<Renderer> {
        Arc::clone(&self.inner.renderer)
    }

    /// The bound UDP port; the app advertises it as `_macaudiobridge._udp`.
    /// It changes only after a rebind that could not get it back (see
    /// [`ReceiverEvent::SocketRebound`]).
    pub fn udp_port(&self) -> u16 {
        self.inner.port.load(Ordering::Relaxed)
    }

    /// Replaces the control connection: closes the old one (sending
    /// `disconnect` if this session had sent `connect`) and connects to
    /// `target`. [`SourceTarget::None`] leaves only playback.
    pub fn set_source(&self, target: SourceTarget) -> Result<(), ReceiverError> {
        if self.inner.stopping.load(Ordering::Relaxed) {
            return Err(ReceiverError::Stopped);
        }
        let slot = self.inner.start_control(&target)?;
        let old = std::mem::replace(&mut *lock(&self.inner.control), slot);
        *lock(&self.inner.state) = ControlState { name: target.display_name(), ..Default::default() };
        Inner::end_control(old);
        Ok(())
    }

    /// Like `ReceiverModel.setLatencyMode`: future profile retunes use the
    /// mode, and the live buffer is reconfigured for the current profile.
    pub fn set_latency_mode(&self, mode: LatencyMode) {
        *lock(&self.inner.latency) = mode;
        let profile = {
            let udp = lock(&self.inner.udp);
            let Some(udp) = udp.as_ref() else { return };
            udp.set_latency_mode(mode.into());
            udp.profile()
        };
        self.inner.buffer.apply_config(profile.jitter_config(mode.into()));
    }

    /// The network changed or the Bonjour registration was renamed (Swift
    /// `SourcesModel.networkChanged` / `resendHello`): updates the
    /// keepalive's expensive-path flag (cellular / hotspot asks the Mac for
    /// the WAN profile) and the hello, and sends the hello again when
    /// connected. The next connection uses it too.
    pub fn update_hello(
        &self,
        advertised_name: String,
        network: String,
        expensive_path: bool,
        tailnet_addresses: Vec<String>,
    ) {
        *lock(&self.inner.hello_parts) = HelloParts { advertised_name, network, expensive_path, tailnet_addresses };
        if let Some(udp) = lock(&self.inner.udp).as_ref() {
            udp.set_expensive_path(expensive_path);
        }
        let hello = self.inner.hello();
        let _ = self.inner.with_client(|client| client.update_hello(hello));
    }

    /// Which streams (source tags) play: the app's source arbiter sets it
    /// whenever the active Mac changes, so the session follows the Mac the
    /// user picks and reopens when that Mac leaves (Swift
    /// `UDPReceiver.setGateMode`). A newly let-through stream starts a fresh
    /// sequence space in the jitter buffer.
    pub fn set_gate_mode(&self, mode: GateMode) {
        if let Some(udp) = lock(&self.inner.udp).as_ref() {
            udp.set_gate_mode(mode.into());
        }
    }

    /// The keepalive's expensive-path flag (cellular / hotspot asks the Mac
    /// for the WAN profile), for an app that keeps its own control clients
    /// and so never calls [`Receiver::update_hello`]. Also used in the next
    /// hello of this session's own control client.
    pub fn set_expensive_path(&self, expensive: bool) {
        lock(&self.inner.hello_parts).expensive_path = expensive;
        if let Some(udp) = lock(&self.inner.udp).as_ref() {
            udp.set_expensive_path(expensive);
        }
    }

    /// Sends the phone's mic datagrams (already encoded, `MABA` version 5)
    /// back on the flow of the Mac streaming with `source_tag`, from the
    /// session's own socket (Swift `UDPReceiver.sendMic`). False, nothing
    /// sent, when no flow carries that tag or the session stopped.
    pub fn send_mic(&self, datagrams: Vec<Vec<u8>>, source_tag: u32) -> bool {
        lock(&self.inner.udp).as_ref().is_some_and(|udp| udp.send_to_source(&datagrams, source_tag))
    }

    /// The current stream profile (cheap: one relaxed load), which the mic
    /// encoder follows.
    pub fn stream_profile(&self) -> StreamProfile {
        lock(&self.inner.udp).as_ref().map(|udp| udp.profile().into()).unwrap_or(StreamProfile::Lan)
    }

    /// Seconds since the last accepted audio (`None`: none yet), without the
    /// cost of a full [`Receiver::stats`].
    pub fn seconds_since_last_audio(&self) -> Option<f64> {
        lock(&self.inner.udp).as_ref().and_then(UdpReceiver::seconds_since_last_audio)
    }

    /// "Use this Mac": asks the Mac to stream here.
    pub fn connect(&self) -> Result<(), ReceiverError> {
        self.inner.with_client(ControlClient::connect)?;
        lock(&self.inner.control).sent_connect = true;
        Ok(())
    }

    /// Asks the Mac to stop streaming here and restore its output.
    pub fn disconnect(&self) -> Result<(), ReceiverError> {
        self.inner.with_client(ControlClient::disconnect)?;
        lock(&self.inner.control).sent_connect = false;
        Ok(())
    }

    /// The Mac's virtual-device volume, 0...1 (a control message; the phone
    /// plays at full level, as the Swift app does).
    pub fn set_volume(&self, volume: f32) -> Result<(), ReceiverError> {
        self.inner.with_client(|client| client.set_volume(volume))
    }

    pub fn set_muted(&self, muted: bool) -> Result<(), ReceiverError> {
        self.inner.with_client(|client| client.set_muted(muted))
    }

    /// The Mac's LAN codec.
    pub fn set_quality(&self, quality: StreamQuality) -> Result<(), ReceiverError> {
        self.inner.with_client(|client| client.set_quality(quality.into()))
    }

    /// The Mac's Internet quality (control version 5).
    pub fn set_internet_quality(&self, quality: InternetQuality) -> Result<(), ReceiverError> {
        self.inner.with_client(|client| client.set_internet_quality(quality.into()))
    }

    /// Play / pause / next / previous on the Mac (control version 2).
    pub fn media(&self, command: MediaCommand) -> Result<(), ReceiverError> {
        self.inner.with_client(|client| client.media(command.into()))
    }

    pub fn is_control_connected(&self) -> bool {
        lock(&self.inner.control).client.as_ref().is_some_and(ControlClient::is_connected)
    }

    /// The control target in use.
    pub fn source(&self) -> SourceTarget {
        lock(&self.inner.control).target.clone()
    }

    /// The Mac's last status, if any.
    pub fn source_status(&self) -> Option<SourceInfo> {
        lock(&self.inner.state).status.clone()
    }

    /// The current snapshot (cheap: a few relaxed loads and two short
    /// locks; call it at UI rate).
    pub fn stats(&self) -> ReceiverStats {
        let inner = &self.inner;
        let jitter = inner.buffer.stats();
        let renderer = &inner.renderer;
        let (counters, profile, sender, since_audio) = match lock(&inner.udp).as_ref() {
            Some(udp) => (udp.counters(), udp.profile(), udp.current_sender(), udp.seconds_since_last_audio()),
            None => (Default::default(), Default::default(), None, None),
        };
        let concealment = renderer.reader_shared().stats();
        let stream = renderer.reader_shared().stream();
        let timing = renderer.stream_counters().timing();
        let frame_ms = AudioFormat::FRAME_DURATION_MS as f64;
        let buffer_ms = (jitter.depth_frames as f64 + renderer.partially_played_frames()) * frame_ms;
        let io_buffer_ms = renderer.reported_io_buffer_ms();
        let output_ms = io_buffer_ms + renderer.reported_output_latency_ms();
        let state = lock(&inner.state);
        ReceiverStats {
            received: jitter.received as u64,
            redundant_received: jitter.redundant_received as u64,
            played: jitter.played as u64,
            recovered: jitter.recovered as u64,
            lost: jitter.lost as u64,
            late: jitter.late as u64,
            duplicates: jitter.duplicates as u64,
            overflow_dropped: jitter.overflow_dropped as u64,
            trimmed: jitter.trimmed as u64,
            underruns: jitter.underruns as u64,
            underrun_frames: jitter.underrun_frames as u64,
            wait_frames: jitter.wait_frames as u64,
            rebuffers: jitter.rebuffers as u64,
            buffering_pops: jitter.buffering_pops as u64,
            depth_frames: jitter.depth_frames as u64,
            target_frames: jitter.target_frames as u64,
            jitter_ms: jitter.jitter_seconds * 1000.0,
            delay_p50_ms: jitter.delay_p50_seconds * 1000.0,
            delay_p95_ms: jitter.delay_p95_seconds * 1000.0,
            delay_p99_ms: jitter.delay_p99_seconds * 1000.0,
            delay_max_ms: jitter.delay_max_seconds * 1000.0,
            buffer_ms,
            target_ms: jitter.target_frames as f64 * frame_ms,
            output_ms,
            io_buffer_ms,
            total_latency_ms: buffer_ms + output_ms,
            datagrams: counters.datagrams,
            bytes: counters.bytes,
            malformed: counters.malformed,
            foreign: counters.foreign,
            keepalives_sent: counters.keepalives_sent,
            sender: sender.map(|a| a.to_string()),
            sender_network: sender.map(|a| NetworkAddress::kind_of(a.ip()).into()),
            seconds_since_last_audio: since_audio,
            profile: profile.into(),
            latency_mode: *lock(&inner.latency),
            codec: stream.map(|s| s.codec.into()),
            codec_frame_ms: stream.map_or(0, |s| (s.frame_slots * AudioFormat::FRAME_DURATION_MS) as u32),
            payload_bytes: stream.map_or(0, |s| s.payload_bytes as u32),
            concealed_frames: concealment.concealed_frames as u64,
            concealments: concealment.concealments as u64,
            fade_outs: concealment.fade_outs as u64,
            fade_ins: concealment.fade_ins as u64,
            crossfades: concealment.crossfades as u64,
            opus_plc_frames: concealment.opus_plc_frames as u64,
            decode_errors: concealment.decode_errors as u64,
            render_calls: renderer.render_calls(),
            rendered_frames: renderer.stream_counters().snapshot().frames_played,
            contended_renders: renderer.render_counters().contended.load(Ordering::Relaxed),
            contended_pops: renderer.playout_shared().contended_pops(),
            max_render_us: timing.max_render.as_secs_f64() * 1e6,
            max_callback_gap_ms: timing.max_gap.as_secs_f64() * 1000.0,
            max_pop_us: renderer.playout_shared().max_pop().as_secs_f64() * 1e6,
            control_connected: state.connected,
            source_name: state.name.clone(),
            streaming_to_you: state.status.as_ref().is_some_and(|s| s.streaming_to_you),
        }
    }

    /// One JSON stats line with the desktop receiver's keys (the Swift
    /// `StatsLine` fields plus the playout readouts), keys sorted, no
    /// newline. Starts new windows for the per-line maxima (inter-arrival
    /// gap, render time, callback gap, pop time), so call it from one place
    /// at a fixed rate (1 Hz like the iOS log). The app adds its own fields
    /// (route, interruptions) by merging the object.
    pub fn stats_json_line(&self) -> String {
        let inner = &self.inner;
        let jitter = inner.buffer.stats();
        let mode = *lock(&inner.latency);
        let source = lock(&inner.state).name.clone().unwrap_or_default();
        let mut line = match lock(&inner.udp).as_ref() {
            Some(udp) => StatsLine::new(
                bridge_engine::unix_timestamp(),
                &jitter,
                &udp.counters(),
                udp.take_max_inter_arrival_gap_seconds(),
                udp.profile(),
                mode.into(),
                &source,
            ),
            None => StatsLine::new(
                bridge_engine::unix_timestamp(),
                &jitter,
                &Default::default(),
                0.0,
                Default::default(),
                mode.into(),
                &source,
            ),
        };
        let renderer = &inner.renderer;
        let timing = renderer.stream_counters().take_timing();
        let max_pop = renderer.playout_shared().take_max_pop();
        let concealment = renderer.reader_shared().stats();
        let frame_ms = AudioFormat::FRAME_DURATION_MS as f64;
        let buffer_ms = (jitter.depth_frames as f64 + renderer.partially_played_frames()) * frame_ms;
        let io_buffer_ms = renderer.reported_io_buffer_ms();
        let output_ms = io_buffer_ms + renderer.reported_output_latency_ms();
        let tenths = |ms: f64| Value::from((ms * 10.0).round() / 10.0);
        let hundredths = |ms: f64| Value::from((ms * 100.0).round() / 100.0);
        let extra = &mut line.extra;
        let mut put = |key: &str, value: Value| {
            extra.insert(key.to_owned(), value);
        };
        put("engine", Value::from("rust"));
        put("sessionSampleRate", Value::from(f64::from(renderer.sample_rate())));
        put("ioBufferMs", tenths(io_buffer_ms));
        put("outputMs", tenths(output_ms));
        put("bufferMs", tenths(buffer_ms));
        put("totalLatencyMs", tenths(buffer_ms + output_ms));
        put("renderCalls", Value::from(renderer.render_calls()));
        put("contendedRenders", Value::from(renderer.render_counters().contended.load(Ordering::Relaxed)));
        put("contendedPops", Value::from(renderer.playout_shared().contended_pops()));
        put("caughtUpPops", Value::from(renderer.playout_shared().caught_up_pops()));
        put("maxRenderMs", hundredths(timing.max_render.as_secs_f64() * 1000.0));
        put("maxCallbackGapMs", hundredths(timing.max_gap.as_secs_f64() * 1000.0));
        put("maxPopUs", Value::from((max_pop.as_secs_f64() * 1e6).round()));
        put("concealedFrames", Value::from(concealment.concealed_frames));
        put("concealments", Value::from(concealment.concealments));
        put("fadeOuts", Value::from(concealment.fade_outs));
        put("fadeIns", Value::from(concealment.fade_ins));
        put("crossfades", Value::from(concealment.crossfades));
        put("opusPlcFrames", Value::from(concealment.opus_plc_frames));
        put("decodeErrors", Value::from(concealment.decode_errors));
        if let Some(stream) = renderer.reader_shared().stream() {
            put("codec", Value::from(Codec::from(stream.codec).name()));
            put("codecFrameMs", Value::from(stream.frame_slots * AudioFormat::FRAME_DURATION_MS));
            put("payloadBytes", Value::from(stream.payload_bytes));
            // Swift `codecKbps`: payload bits per 5 ms slot.
            put("codecKbps", Value::from(stream.payload_bytes * 8 / AudioFormat::FRAME_DURATION_MS));
        }
        String::from_utf8(line.encode()).unwrap_or_default()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(feature = "test-support")]
impl Receiver {
    pub(crate) fn inject_receive_failure(&self) {
        self.inner.inject_receive_failure();
    }
}
