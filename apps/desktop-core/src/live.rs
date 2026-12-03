//! The real engine: `bridge-engine`'s sender service and receiver pipeline,
//! `audio-io` devices and mDNS discovery, the same way `suite send` and
//! `suite receive` drive them.
//!
//! cpal streams are not `Send`, so everything lives on one worker thread
//! that owns the sessions; [`LiveEngine`] is a handle that sends it jobs
//! and waits for the answer. Between jobs the worker pumps discovery, the
//! receiver's control events and the snapshots (every 100 ms).
//!
//! Nothing opens before it is asked for: discovery starts with the first
//! [`Engine::macs`] call (the window opening), the Tailscale monitor with
//! the first [`Engine::tailscale`] call, the sender and receiver with their
//! start commands.
//!
//! The sender runs like `suite send`: with the Tailscale probe (Internet
//! mode: own tailnet addresses, direct / relayed paths) and, unless turned
//! off, the platform's media system (Now Playing, the phone's media
//! commands).
//!
//! On macOS, when the capture device is "iPhone (Mac Audio Bridge)" the
//! sender gets the Core Audio output link (`sender_output`): the bridge's
//! volume keys are the gain. In automatic mode ([`SenderRequest::follow_output`])
//! the link also follows the default output, and the capture (a process
//! tap, which shows the system's recording indicator) opens only while a
//! run is on: the service's run hook sends the worker a job that opens or
//! closes the stream on the same ring.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use audio_io::{AudioSource, Clock, CpalSink, CpalSource, StreamCounters, SystemClock};
use bridge_core::{spsc_ring, JitterBuffer, JitterBufferConfig};
use bridge_engine::now_playing::platform_media_system;
use bridge_engine::sender_mic::platform_mic_system;
use bridge_engine::sender_control::{LocalCommand, SenderIdentity};
use bridge_engine::sender_core::{RingSource, SenderSource};
use bridge_engine::sender_internet::TailscaleState;
use bridge_engine::sender_output::BRIDGE_OUTPUT_NAME;
use bridge_engine::sender_service::{SenderHooks, SenderSelection, SenderService, SenderServiceConfig};
use bridge_engine::tailscale_monitor::{CliTailscaleProbe, TailscaleMonitor};
use bridge_engine::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, OpusPlayoutDecoder,
    PlayoutOptions, ReceiverPlayout, UdpReceiver, UdpReceiverConfig,
};
use bridge_proto::control::{ControlMessage, ControlProtocol, PhoneHello, SourceStatus};
use bridge_proto::media::MediaCommand;
use bridge_proto::selection::ReceiverService;
use bridge_proto::tailscale::TailscaleStatus;
use discovery::{
    Advertisement, AdvertisementHandle, BrowseEvent, Discovery, MdnsDiscovery, ServiceInstance,
    RECEIVER_SERVICE_TYPE, SOURCE_SERVICE_TYPE,
};

use crate::bt_idle::{BtIdleReport, BtIdleRunner};
use crate::engine::{BridgeOutput, Engine, OutputAction, ReceiverRequest, ReceiverSnapshot, SenderRequest, SenderSnapshot};
use crate::identity::{config_dir, device_name, load_or_create_source_id, Identity};
use crate::model::{CaptureDevice, DeviceKind, MacEntry, SystemSoundView};
#[cfg(target_os = "macos")]
use crate::model::SoundDevice;

#[path = "live_output.rs"]
mod output;
use output::{bridge_output, output_link, prepare_bridge_capture, CaptureTrouble, LazyCapture};

const PUMP_INTERVAL: Duration = Duration::from_millis(100);
/// mdns-sd on macOS can miss a service at the start of a browse; a fresh
/// browse now and then picks it up (as `suite send` / `suite receive`).
const REBROWSE_INTERVAL: Duration = Duration::from_secs(20);

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// Handle to the worker thread.
pub struct LiveEngine {
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
    /// The idle Bluetooth listener (its own thread, not the worker's).
    bt_idle: BtIdleRunner,
}

impl LiveEngine {
    pub fn start() -> std::io::Result<Self> {
        let (jobs, receiver) = mpsc::channel::<Job>();
        let own_jobs = jobs.clone();
        let thread = std::thread::Builder::new().name("desktop-engine".into()).spawn(move || {
            let mut worker = Worker::new(own_jobs);
            worker.run(&receiver);
            worker.stop_sender();
            worker.stop_receiver();
        })?;
        Ok(Self { jobs: Some(jobs), thread: Some(thread), bt_idle: BtIdleRunner::new() })
    }

    /// Runs `job` on the worker and waits for its result (`None`: the
    /// worker is gone).
    fn call<R: Send + 'static>(&self, job: impl FnOnce(&mut Worker) -> R + Send + 'static) -> Option<R> {
        let (reply, answer) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |worker| {
            let _ = reply.send(job(worker));
        });
        self.jobs.as_ref()?.send(job).ok()?;
        answer.recv().ok()
    }
}

impl Drop for LiveEngine {
    fn drop(&mut self) {
        // The worker holds a sender of its own (for the run hook), so the
        // channel does not close: a last job ends the loop; it stops both
        // sides.
        if let Some(jobs) = self.jobs.take() {
            let _ = jobs.send(Box::new(|worker: &mut Worker| worker.quit = true));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Engine for LiveEngine {
    fn capture_devices(&self) -> Vec<CaptureDevice> {
        // Device enumeration needs no stream; still on the worker so the
        // CoreAudio calls stay on one thread.
        self.call(|_| capture_devices()).unwrap_or_default()
    }

    fn macs(&mut self) -> Vec<MacEntry> {
        self.call(|w| {
            w.ensure_discovery();
            w.mac_entries()
        })
        .unwrap_or_default()
    }

    fn start_sender(&mut self, request: SenderRequest) -> Result<(), String> {
        self.call(move |w| w.start_sender(request)).unwrap_or_else(|| Err("engine stopped".into()))
    }

    fn stop_sender(&mut self) -> Option<SenderSelection> {
        self.call(|w| w.stop_sender()).flatten()
    }

    fn sender_command(&mut self, command: LocalCommand) {
        self.call(move |w| {
            if let Some(sender) = &w.sender {
                sender.service.command(command);
            }
        });
    }

    fn sender_media(&mut self, command: MediaCommand) {
        self.call(move |w| {
            if let Some(sender) = &w.sender {
                sender.service.media(command);
            }
        });
    }

    fn sender_choose_host(&mut self, address: Option<SocketAddr>) {
        self.call(move |w| {
            if let Some(sender) = &w.sender {
                sender.service.choose_host(address);
            }
        });
    }

    fn sender_snapshot(&mut self) -> Option<SenderSnapshot> {
        self.call(|w| w.sender_snapshot()).flatten()
    }

    fn sender_running(&mut self) -> bool {
        self.call(|w| w.sender.is_some()).unwrap_or(false)
    }

    fn sender_artwork(&mut self) -> Option<std::sync::Arc<Vec<u8>>> {
        self.call(|w| w.sender.as_ref().and_then(|s| s.service.artwork())).flatten()
    }

    fn sender_mic_level(&mut self) -> f32 {
        self.call(|w| w.sender.as_ref().map_or(0.0, |s| s.service.mic_level())).unwrap_or(0.0)
    }

    fn sender_send_level(&mut self) -> [f32; 2] {
        self.call(|w| w.sender.as_ref().map_or([0.0; 2], |s| s.service.send_level())).unwrap_or([0.0; 2])
    }

    fn receiver_running(&mut self) -> bool {
        self.call(|w| w.receiver.is_some()).unwrap_or(false)
    }

    fn start_receiver(&mut self, request: ReceiverRequest) -> Result<(), String> {
        self.call(move |w| w.start_receiver(request)).unwrap_or_else(|| Err("engine stopped".into()))
    }

    fn stop_receiver(&mut self) {
        self.call(|w| w.stop_receiver());
    }

    fn set_receiver_volume(&mut self, volume: f32) {
        self.call(move |w| {
            if let Some(receiver) = &w.receiver {
                receiver.playout.set_gain(volume);
            }
        });
    }

    fn receiver_snapshot(&mut self) -> Option<ReceiverSnapshot> {
        self.call(|w| w.receiver.as_ref().map(ReceiverSession::snapshot)).flatten()
    }

    fn tailscale(&mut self) -> TailscaleState {
        // Never polls inside the job (a poll can take seconds): the monitor
        // polls on its own thread, the pump keeps its last answer.
        self.call(|w| {
            w.ensure_tailscale();
            w.tailscale_state.clone()
        })
        .unwrap_or_default()
    }

    fn tailscale_status(&mut self) -> Option<TailscaleStatus> {
        self.call(|w| {
            w.ensure_tailscale();
            w.tailscale_status.clone()
        })
        .flatten()
    }

    fn system_sound(&self) -> Option<SystemSoundView> {
        #[cfg(target_os = "macos")]
        {
            self.call(|_| system_sound())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    fn set_system_device(&mut self, input: bool, uid: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let uid = uid.to_owned();
            self.call(move |_| set_system_device(input, &uid)).unwrap_or_else(|| Err("The audio worker is not running.".into()))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (input, uid);
            Err("This computer's sound devices cannot be changed here.".into())
        }
    }

    fn set_system_volume(&mut self, volume: f32) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            self.call(move |_| set_system_volume(volume)).unwrap_or_else(|| Err("The audio worker is not running.".into()))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = volume;
            Err("This computer's volume cannot be changed here.".into())
        }
    }

    fn bt_idle_supported(&self) -> bool {
        self.bt_idle.supported()
    }

    fn bt_idle_start(&mut self, minutes: f64) -> Result<(), String> {
        self.bt_idle.start(minutes)
    }

    fn bt_idle_stop(&mut self) {
        self.bt_idle.stop();
    }

    fn bt_idle_report(&mut self) -> BtIdleReport {
        self.bt_idle.report()
    }

    fn media_note(&self) -> Option<String> {
        media_note()
    }

    fn bridge_output(&mut self) -> BridgeOutput {
        self.call(|_| bridge_output()).unwrap_or(BridgeOutput::Unsupported)
    }

    fn bridge_output_playing(&mut self) -> Option<bool> {
        self.call(|_| output::bridge_output_playing()).flatten()
    }

    fn sender_output_action(&mut self, action: OutputAction) {
        self.call(move |w| {
            if let Some(sender) = &w.sender {
                match action {
                    OutputAction::UseBridge => sender.service.use_bridge_output(),
                    OutputAction::SwitchBack => sender.service.switch_back_output(),
                    OutputAction::Resume => sender.service.resume_after_release(),
                }
            }
        });
    }

    fn sender_streaming(&mut self) -> bool {
        self.call(|w| w.sender.as_ref().is_some_and(|s| s.service.status().streaming_to.is_some())).unwrap_or(false)
    }
}

/// Why media control is limited on this computer (`None`: Now Playing and
/// commands are expected to work).
fn media_note() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        bridge_engine::now_playing_macos::AdapterPaths::find().is_none().then(|| {
            format!(
                "Now Playing needs mediaremote-adapter (bundled in the Audio Suite release app; a development build finds it at ${}).",
                bridge_engine::now_playing_macos::ADAPTER_ENV
            )
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some("Media control is not available on this platform yet.".to_owned())
    }
}

/// An engine error as a line for the window: capitalised, with a full stop.
fn sentence(error: &str) -> String {
    let error = error.trim().trim_end_matches('.');
    let mut chars = error.chars();
    let Some(first) = chars.next() else { return String::new() };
    format!("{}{}.", first.to_uppercase(), chars.as_str())
}

#[cfg(target_os = "macos")]
fn system_sound() -> SystemSoundView {
    use audio_io::macos_output::{default_device, device_info, output_volume, sound_settings_devices};
    let list = |input| sound_settings_devices(input).into_iter().map(|d| SoundDevice { uid: d.uid, name: d.name }).collect();
    let selected = |input| default_device(input).and_then(device_info).map(|d| d.uid);
    SystemSoundView {
        outputs: list(false),
        inputs: list(true),
        output: selected(false),
        input: selected(true),
        output_volume: default_device(false).and_then(output_volume),
    }
}

#[cfg(target_os = "macos")]
fn set_system_volume(volume: f32) -> Result<(), String> {
    use audio_io::macos_output::{default_device, device_info, set_output_volume};
    let id = default_device(false).ok_or("The Mac has no output.")?;
    if set_output_volume(id, volume) {
        Ok(())
    } else {
        let name = device_info(id).map_or_else(|| "This output".to_owned(), |d| d.name);
        Err(format!("{name} has no volume control: set it on the device."))
    }
}

/// Only a device Sound settings offer in that direction (by UID: ids change
/// when coreaudiod restarts).
#[cfg(target_os = "macos")]
fn set_system_device(input: bool, uid: &str) -> Result<(), String> {
    use audio_io::macos_output::{set_default_device, sound_settings_devices};
    let direction = if input { "input" } else { "output" };
    let device = sound_settings_devices(input)
        .into_iter()
        .find(|d| d.uid == uid)
        .ok_or_else(|| format!("That {direction} is not connected any more."))?;
    if set_default_device(input, device.id) {
        Ok(())
    } else {
        Err(format!("macOS did not switch the {direction} to {}.", device.name))
    }
}

fn capture_devices() -> Vec<CaptureDevice> {
    let inputs = audio_io::input_device_names().unwrap_or_default();
    let outputs = audio_io::output_device_names().unwrap_or_default();
    // As macOS Sound settings list them (helper devices left out).
    #[cfg(target_os = "macos")]
    let (inputs, outputs) = {
        let listed = |names: Vec<String>, input| {
            let offered = audio_io::macos_output::sound_settings_device_names(input);
            names.into_iter().filter(|name| offered.contains(name)).collect::<Vec<_>>()
        };
        (listed(inputs, true), listed(outputs, false))
    };
    capture_device_list(inputs, outputs)
}

/// Inputs, then outputs (captured as a loopback). A device that is both is
/// listed in both groups; as an output it goes by its output pick
/// (`audio_io::output_pick`), so choosing it captures what plays there.
/// Left out: the phone's own microphone (it would loop back) and this
/// app's per-app audio aggregates ("Audio Suite app audio N", one per
/// tapped app: private, yet listed to this process).
fn capture_device_list(inputs: Vec<String>, outputs: Vec<String>) -> Vec<CaptureDevice> {
    let offered = |name: &String| !audio_io::is_bridge_mic_device(name) && !app_audio::is_own_aggregate_device(name);
    let inputs: Vec<String> = inputs.into_iter().filter(offered).collect();
    let mut devices: Vec<CaptureDevice> = inputs
        .iter()
        .map(|name| CaptureDevice { bridge: audio_io::is_bridge_virtual_device(name), name: name.clone(), kind: DeviceKind::Input })
        .collect();
    for name in outputs.into_iter().filter(offered) {
        let bridge = audio_io::is_bridge_virtual_device(&name);
        let name = if inputs.contains(&name) { audio_io::output_pick(&name) } else { name };
        devices.push(CaptureDevice { bridge, name, kind: DeviceKind::Output });
    }
    devices
}

// MARK: - Worker

struct Browser {
    service_type: &'static str,
    events: Receiver<BrowseEvent>,
    started: Instant,
    found: BTreeMap<String, ServiceInstance>,
}

struct Worker {
    /// For the sender's run hook: it asks this worker to open or close the
    /// capture.
    jobs: Sender<Job>,
    quit: bool,
    clock: Arc<dyn Clock>,
    discovery: Option<MdnsDiscovery>,
    macs: Option<Browser>,
    receivers: Option<Browser>,
    source_id: Option<String>,
    sender: Option<SenderSession>,
    receiver: Option<ReceiverSession>,
    /// Polls `tailscale status` for the window (the sender service has
    /// its own monitor for its path decisions).
    tailscale: Option<TailscaleMonitor>,
    tailscale_state: TailscaleState,
    /// The peers behind it (the last poll that parsed).
    tailscale_status: Option<TailscaleStatus>,
}

impl Worker {
    fn new(jobs: Sender<Job>) -> Self {
        Self {
            jobs,
            quit: false,
            clock: Arc::new(SystemClock::new()),
            discovery: None,
            macs: None,
            receivers: None,
            source_id: None,
            sender: None,
            receiver: None,
            tailscale: None,
            tailscale_state: TailscaleState::Unknown,
            tailscale_status: None,
        }
    }

    fn ensure_tailscale(&mut self) {
        if self.tailscale.is_none() {
            self.tailscale = TailscaleMonitor::start(Arc::new(CliTailscaleProbe::new())).ok();
        }
    }

    fn run(&mut self, jobs: &Receiver<Job>) {
        loop {
            match jobs.recv_timeout(PUMP_INTERVAL) {
                Ok(job) => job(self),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if self.quit {
                return;
            }
            self.pump();
        }
    }

    fn ensure_discovery(&mut self) -> Option<&MdnsDiscovery> {
        if self.discovery.is_none() {
            self.discovery = MdnsDiscovery::new().ok();
        }
        if self.source_id.is_none() {
            self.source_id = load_or_create_source_id().ok().map(|(id, _)| id);
        }
        let discovery = self.discovery.as_ref()?;
        let browse = |service_type: &'static str| {
            discovery.browse(service_type).ok().map(|events| Browser {
                service_type,
                events,
                started: Instant::now(),
                found: BTreeMap::new(),
            })
        };
        if self.macs.is_none() {
            self.macs = browse(SOURCE_SERVICE_TYPE);
        }
        if self.receivers.is_none() {
            self.receivers = browse(RECEIVER_SERVICE_TYPE);
        }
        self.discovery.as_ref()
    }

    fn mac_entries(&self) -> Vec<MacEntry> {
        let Some(macs) = &self.macs else { return Vec::new() };
        macs.found
            .values()
            .map(|instance| MacEntry {
                name: instance.instance_name.clone(),
                this_computer: self.source_id.as_deref().is_some_and(|id| {
                    instance.txt.iter().any(|(k, v)| k == ControlProtocol::ID_KEY && v == id)
                }),
            })
            .collect()
    }

    /// Discovery events, the receiver's control events, the capture check.
    fn pump(&mut self) {
        if let Some((state, status)) = self.tailscale.as_ref().and_then(TailscaleMonitor::latest) {
            // Peers follow the newest poll that parsed; none when Tailscale
            // is gone (not installed or not running).
            if state.is_definite() {
                self.tailscale_status = status;
            }
            // A failed poll keeps the last answer (as `InternetMode` does).
            if state.is_definite() || matches!(self.tailscale_state, TailscaleState::Unknown | TailscaleState::ProbeFailed) {
                self.tailscale_state = state;
            }
        }
        let discovery = self.discovery.as_ref();
        for browser in [&mut self.macs, &mut self.receivers].into_iter().flatten() {
            if browser.started.elapsed() > REBROWSE_INTERVAL {
                if let Some(fresh) = discovery.and_then(|d| d.browse(browser.service_type).ok()) {
                    browser.events = fresh;
                    browser.started = Instant::now();
                }
            }
        }
        if let Some(macs) = &mut self.macs {
            while let Ok(event) = macs.events.try_recv() {
                apply(&mut macs.found, &event);
                if let (Some(receiver), BrowseEvent::Resolved(instance)) = (&mut self.receiver, &event) {
                    receiver.mac_seen(instance);
                }
            }
        }
        if let Some(receivers) = &mut self.receivers {
            while let Ok(event) = receivers.events.try_recv() {
                apply(&mut receivers.found, &event);
                if let Some(sender) = &self.sender {
                    let _ = sender.browse.send(event);
                }
            }
        }
        if let Some(receiver) = &mut self.receiver {
            receiver.pump();
        }
    }

    // MARK: Sender

    fn start_sender(&mut self, request: SenderRequest) -> Result<(), String> {
        self.stop_sender();
        self.ensure_discovery().ok_or("Bonjour (mDNS) is not available")?;
        let discovery = self.discovery.as_ref().expect("ensured above");
        let source_id = self.source_id.clone().ok_or("cannot store this Mac's source id")?;
        let name = device_name();
        let run_wanted = Arc::new(AtomicBool::new(false));
        let mut capture = if request.follow_output {
            prepare_bridge_capture(Arc::clone(&run_wanted))?
        } else {
            open_capture(request.device.as_deref())?
        };
        let mut hooks = SenderHooks::default();
        if request.follow_output {
            hooks.output = output_link(true, request.remembered_output.clone());
            if hooks.output.is_none() {
                return Err("Automatic streaming needs macOS and the audio driver.".into());
            }
            let jobs = self.jobs.clone();
            hooks.on_run = Some(Box::new(move |running| {
                run_wanted.store(running, Ordering::SeqCst);
                let _ = jobs.send(Box::new(|worker: &mut Worker| worker.sync_capture()));
            }));
        } else if capture.label == BRIDGE_OUTPUT_NAME {
            // The bridge picked by hand: its volume keys, no following.
            hooks.output = output_link(false, None);
        }
        let (browse, browse_rx) = mpsc::channel();
        // The receivers seen so far, so the service need not wait for the
        // next announcement.
        for instance in self.receivers.iter().flat_map(|b| b.found.values()) {
            let _ = browse.send(BrowseEvent::Resolved(instance.clone()));
        }
        let identity =
            SenderIdentity { source_id: source_id.clone(), name: name.clone(), output_device_name: Some(capture.label.clone()) };
        let mut config = SenderServiceConfig::new(identity);
        config.quality = request.quality;
        config.volume = request.volume;
        config.stored_receiver = request.receiver.clone();
        config.stored_host = request.host;
        if request.stats_log {
            if let Some(dir) = config_dir().map(|dir| dir.join("logs")) {
                config.stats_path = Some(dir.join("sender-stats.jsonl"));
                config.events_path = Some(dir.join("sender-events.jsonl"));
            }
        }
        config.internet_quality = request.internet_quality;
        config.tailnet_book = request.tailnet_book.clone();
        // Internet mode, as `suite send`: own tailnet addresses and direct /
        // relayed paths (read-only `tailscale status`).
        config.tailscale_probe = Some(Arc::new(CliTailscaleProbe::new()));
        // "Talk through iPhone": the driver's iPhone Mic (macOS).
        config.mic = platform_mic_system();
        // Without a media system (turned off, or none here) the phone's
        // play / pause mutes instead.
        let (media, media_error) = match request.media_control.then(platform_media_system) {
            Some(Ok(system)) => (Some(system), None),
            Some(Err(error)) => (None, Some(sentence(&error))),
            None => (None, None),
        };
        let source = capture.source.take().expect("a fresh capture has its source");
        let service = SenderService::start_with_hooks(config, source, browse_rx, Arc::clone(&self.clock), media, hooks)
            .map_err(|e| format!("sender: {e}"))?;
        let advertisement = discovery
            .advertise(Advertisement {
                service_type: SOURCE_SERVICE_TYPE.to_owned(),
                instance_name: name.clone(),
                port: service.control_port(),
                txt: vec![
                    (ControlProtocol::VERSION_KEY.to_owned(), ControlProtocol::TXT_VERSION.to_owned()),
                    (ControlProtocol::ID_KEY.to_owned(), source_id),
                ],
            })
            .map_err(|e| format!("advertise: {e}"))?;
        let registered = advertisement.instance_name().to_owned();
        if registered != name {
            service.set_name(registered);
        }
        self.sender = Some(SenderSession { service, capture, advertisement, browse, media_error, request });
        Ok(())
    }

    fn stop_sender(&mut self) -> Option<SenderSelection> {
        self.sender.take().map(SenderSession::stop)
    }

    /// The run hook's job: opens the automatic-mode capture when a run
    /// started, closes it when it stopped (idempotent: the flag says what
    /// is wanted now). A capture that cannot come back as it was (the
    /// device's rate changed, the ring was lost) restarts the sender.
    fn sync_capture(&mut self) {
        let Some(session) = self.sender.as_mut() else { return };
        let rebuild = match session.capture.sync() {
            Ok(()) => {
                session.service.set_problem(None);
                false
            }
            Err(CaptureTrouble::Failed(error)) => {
                session.service.set_problem(Some(error));
                false
            }
            Err(CaptureTrouble::Rebuild) => true,
        };
        if rebuild {
            let mut request = session.request.clone();
            let output = session.service.status().output;
            if let Some(selection) = self.stop_sender() {
                request.receiver = selection.receiver;
            }
            if let Some(remembered) = output.and_then(|o| o.remembered) {
                request.remembered_output = Some(remembered);
            }
            let _ = self.start_sender(request);
        }
    }

    fn sender_snapshot(&self) -> Option<SenderSnapshot> {
        let session = self.sender.as_ref()?;
        Some(SenderSnapshot {
            status: session.service.status(),
            device_label: session.capture.label.clone(),
            receivers: self.receivers.iter().flat_map(|b| b.found.keys().cloned()).collect(),
            other_sender: session.service.control_port() != ControlProtocol::PREFERRED_PORT,
            capture_failed: session
                .capture
                .device
                .as_ref()
                .is_some_and(|(_, counters)| counters.errors.load(Ordering::Relaxed) > 0),
            media_error: session.media_error.clone(),
            selection: session.service.selection(),
            at: self.clock.now(),
            mic: session.service.mic(),
        })
    }

    // MARK: Receiver

    fn start_receiver(&mut self, request: ReceiverRequest) -> Result<(), String> {
        self.stop_receiver();
        self.ensure_discovery().ok_or("Bonjour (mDNS) is not available")?;
        let discovery = self.discovery.as_ref().expect("ensured above");
        let mut session = ReceiverSession::start(discovery, &request, Arc::clone(&self.clock))?;
        for instance in self.macs.iter().flat_map(|b| b.found.values()) {
            session.mac_seen(instance);
        }
        self.receiver = Some(session);
        Ok(())
    }

    fn stop_receiver(&mut self) {
        if let Some(session) = self.receiver.take() {
            session.stop();
        }
    }
}

fn apply(found: &mut BTreeMap<String, ServiceInstance>, event: &BrowseEvent) {
    match event {
        BrowseEvent::Resolved(instance) => {
            found.insert(instance.instance_name.clone(), instance.clone());
        }
        BrowseEvent::Removed { instance_name, .. } => {
            found.remove(instance_name);
        }
    }
}

// MARK: - Sender session

struct Capture {
    source: Option<Box<dyn SenderSource>>,
    /// The device (a trait object, so the lazy capture is testable) and
    /// the counters of its current stream.
    device: Option<(Box<dyn AudioSource>, Arc<StreamCounters>)>,
    label: String,
    /// Automatic mode: the device opens only while a run is on.
    lazy: Option<LazyCapture>,
}

/// As `suite send --device`: an input, or an output captured as a loopback.
fn open_capture(name: Option<&str>) -> Result<Capture, String> {
    let checked = name.map(str::to_owned).or_else(audio_io::default_input_device_name);
    if let Some(refusal) = checked.and_then(|device| audio_io::capture_refusal(&device, name.is_none())) {
        return Err(refusal);
    }
    let mut device = match name {
        Some(name) => CpalSource::named(name.to_owned()),
        None => CpalSource::default_input(),
    };
    let what = name.unwrap_or("the default input");
    device.is_loopback().map_err(|e| format!("capture device \"{what}\": {e}"))?;
    let config = device.config().map_err(|e| format!("capture device \"{what}\": {e}"))?;
    // One second of stereo at the device rate.
    let (producer, consumer) = spsc_ring(config.sample_rate as usize * 2);
    let counters = Arc::new(StreamCounters::default());
    let started = device.start(producer, Arc::clone(&counters)).map_err(|e| format!("capture \"{what}\": {e}"))?;
    Ok(Capture {
        source: Some(Box::new(RingSource::new(consumer, f64::from(started.sample_rate)))),
        device: Some((Box::new(device), counters)),
        label: started.name,
        lazy: None,
    })
}

struct SenderSession {
    service: SenderService,
    capture: Capture,
    advertisement: Box<dyn AdvertisementHandle>,
    browse: Sender<BrowseEvent>,
    /// Why the media system asked for did not start.
    media_error: Option<String>,
    /// What it was started with (a rebuild starts it again).
    request: SenderRequest,
}

impl SenderSession {
    fn stop(mut self) -> SenderSelection {
        drop(self.advertisement);
        let selection = self.service.stop();
        if let Some((mut device, _)) = self.capture.device.take() {
            device.stop();
        }
        selection
    }
}

// MARK: - Receiver session

struct ReceiverSession {
    wanted: Option<String>,
    hello: PhoneHello,
    receiver: UdpReceiver,
    playout: ReceiverPlayout,
    advertisement: Box<dyn AdvertisementHandle>,
    control: Option<(ControlClient, Receiver<ControlEvent>)>,
    mac: Option<String>,
    connected: bool,
    status: Option<SourceStatus>,
    sent_connect: bool,
    note: Option<String>,
    buffer: Arc<JitterBuffer>,
}

impl ReceiverSession {
    /// As `suite receive --source <Mac>`: the default output (followed),
    /// advertised as a receiver; the control connection opens once the Mac
    /// is seen.
    fn start(discovery: &MdnsDiscovery, request: &ReceiverRequest, clock: Arc<dyn Clock>) -> Result<Self, String> {
        let identity = Identity::load_or_create().map_err(|e| format!("identity file: {e}"))?;
        let service_name = ReceiverService::service_name(&device_name(), &identity.suffix);
        let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(request.latency)));
        let receiver = UdpReceiver::start(
            Arc::clone(&buffer),
            Arc::clone(&clock),
            UdpReceiverConfig { latency_mode: request.latency, ..Default::default() },
        )
        .map_err(|e| format!("UDP receiver: {e}"))?;
        let playout = ReceiverPlayout::start(
            Arc::clone(&buffer),
            Box::new(OpusPlayoutDecoder::boxed),
            CpalSink::default_output,
            Some(Box::new(audio_io::default_output_device_name) as bridge_engine::DefaultDeviceProbe),
            clock,
            PlayoutOptions::default(),
        )
        .map_err(|e| format!("audio output: {e}"))?;
        playout.set_gain(request.volume);
        let advertisement = discovery
            .advertise(Advertisement {
                service_type: RECEIVER_SERVICE_TYPE.to_owned(),
                instance_name: service_name,
                port: receiver.port(),
                txt: vec![(ReceiverService::VERSION_KEY.to_owned(), ReceiverService::PROTOCOL_VERSION.to_owned())],
            })
            .map_err(|e| format!("advertise: {e}"))?;
        let registered = advertisement.instance_name().to_owned();
        let hello = receiver_hello(&identity.receiver_id, &registered, "other", false, Vec::new());
        Ok(Self {
            wanted: request.mac.clone(),
            hello,
            receiver,
            playout,
            advertisement,
            control: None,
            mac: request.mac.clone(),
            connected: false,
            status: None,
            sent_connect: false,
            note: None,
            buffer,
        })
    }

    /// Opens the control connection to the wanted Mac (any Mac without a
    /// pick) when it shows up.
    fn mac_seen(&mut self, instance: &ServiceInstance) {
        if self.control.is_some() {
            return;
        }
        let wanted = match self.wanted.as_deref() {
            Some(name) => instance.instance_name.eq_ignore_ascii_case(name),
            None => true,
        };
        if !wanted {
            return;
        }
        match ControlClient::start(ControlClientConfig::new(ControlTarget::Service(instance.clone()), self.hello.clone())) {
            Ok(control) => {
                self.mac = Some(instance.instance_name.clone());
                self.control = Some(control);
            }
            Err(e) => self.note = Some(format!("control client: {e}")),
        }
    }

    fn pump(&mut self) {
        let Some((client, events)) = &self.control else { return };
        while let Ok(event) = events.try_recv() {
            match event {
                ControlEvent::Connected { .. } => self.connected = true,
                ControlEvent::Message(ControlMessage::Status(status)) => {
                    self.mac = Some(status.name.clone());
                    self.status = Some(status);
                    self.note = None;
                    // "Play here" = connect, once the Mac has seen the hello.
                    if self.wanted.is_some() && !self.sent_connect {
                        match client.connect() {
                            Ok(()) => self.sent_connect = true,
                            Err(e) => self.note = Some(format!("connect not sent: {e}")),
                        }
                    }
                }
                ControlEvent::Message(_) => {}
                ControlEvent::Incompatible(version) => {
                    self.note = Some(format!("the Mac speaks control version {version}; update one side"))
                }
                ControlEvent::Refused(_) => self.note = Some("the Mac is not on the LAN, tailnet or loopback".into()),
                ControlEvent::Disconnected => self.connected = false,
            }
        }
    }

    fn snapshot(&self) -> ReceiverSnapshot {
        let depth = self.buffer.stats().depth_frames;
        let status = self.playout.status();
        let note = self.note.clone().or_else(|| match (&self.control, &self.wanted) {
            (None, Some(name)) => Some(format!("Looking for \"{name}\" on the network")),
            (None, None) => Some("Looking for a Mac on the network".into()),
            _ => status.last_error.clone(),
        });
        ReceiverSnapshot {
            mac: self.mac.clone(),
            connected: self.connected,
            streaming_here: self.status.as_ref().is_some_and(|s| s.streaming_to_you),
            mac_playing: self.status.as_ref().is_some_and(|s| s.audio_playing),
            receiving: self.receiver.seconds_since_last_audio().is_some_and(|s| s < 1.0),
            output_device: status.device.as_ref().map(|d| d.name.clone()),
            latency_ms: status.device.as_ref().map(|_| self.playout.latency(depth).total_ms()),
            note,
        }
    }

    fn stop(mut self) {
        if let Some((client, _)) = self.control.take() {
            if self.sent_connect && client.is_connected() {
                let _ = client.disconnect();
            }
            client.stop();
        }
        drop(self.advertisement);
        self.playout.stop();
        self.receiver.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::{capture_device_list, sentence};
    use crate::model::{CaptureDevice, DeviceKind};

    #[test]
    fn the_capture_list_leaves_out_per_app_audio_aggregates_and_the_phone_mic() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let devices = capture_device_list(
            names(&["MacBook Pro Microphone", "Audio Suite app audio 0", "iPhone Mic (Mac Audio Bridge)"]),
            names(&["MacBook Pro Speakers", "iPhone (Mac Audio Bridge)", "Audio Suite app audio 0", "Audio Suite app audio 1"]),
        );
        let device = |name: &str, kind, bridge| CaptureDevice { name: name.into(), kind, bridge };
        assert_eq!(
            devices,
            [
                device("MacBook Pro Microphone", DeviceKind::Input, false),
                device("MacBook Pro Speakers", DeviceKind::Output, false),
                device("iPhone (Mac Audio Bridge)", DeviceKind::Output, true),
            ]
        );
    }

    #[test]
    fn a_two_way_device_is_listed_as_an_input_and_as_an_output_pick() {
        let names = |list: &[&str]| list.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let devices = capture_device_list(names(&["Background Music", "USB Mic"]), names(&["Background Music", "Speakers"]));
        let device = |name: &str, kind| CaptureDevice { name: name.into(), kind, bridge: false };
        assert_eq!(
            devices,
            [
                device("Background Music", DeviceKind::Input),
                device("USB Mic", DeviceKind::Input),
                device("Background Music (output)", DeviceKind::Output),
                device("Speakers", DeviceKind::Output),
            ]
        );
        assert_eq!(audio_io::output_pick_device(&devices[2].name), Some("Background Music"));
    }

    #[test]
    fn an_engine_error_reads_as_a_sentence() {
        assert_eq!(
            sentence("media control unavailable: mediaremote-adapter not found"),
            "Media control unavailable: mediaremote-adapter not found."
        );
        assert_eq!(sentence("Already a sentence."), "Already a sentence.");
        assert_eq!(sentence("  "), "");
    }
}
