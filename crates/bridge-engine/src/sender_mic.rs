//! "Talk through iPhone", Mac side: port of the Swift sender's
//! `SenderController+Mic.swift` and the control half of `MicFeeder`.
//!
//! The driver publishes "iPhone Mic (Mac Audio Bridge)". When an app opens
//! it (`DeviceIsRunningSomewhere` 0 → 1) the feeder starts and the phone
//! being streamed to is sent `micStart`, if it reported an armed mic
//! (`micState`, protocol version 4; older phones never get mic messages,
//! because their messages cannot carry a `micState`). When the app closes
//! it, `micStop` follows after a 2 s grace ([`MicDemand`]). Mic datagrams
//! arrive on the stream's UDP flow ([`crate::udp_sender`] →
//! [`MicEngine::ingest`]) and the feeder plays them into the hidden feed
//! device.
//!
//! - [`MicLink`]: the pure state machine (demand, each phone's reported
//!   state, which phone was asked, the menu status).
//! - [`MicSystem`]: the OS side (the mic device's state, the feeder), a
//!   trait so tests run with a fake; [`platform_mic_system`] is CoreAudio
//!   on macOS and nothing elsewhere.
//! - [`MicRunner`]: both, driven by the sender's control thread.
//!
//! Differences from the Mac app:
//! - The status is evaluated on every control pass (20 ms), not ≈ 1 Hz.
//! - A phone that re-arms is sent `micStart` once, not twice when the
//!   re-arm also makes it the target (Swift sends it from both paths).
//! - Sessions that went away without a close (a phone that reconnected)
//!   drop out of the mic state on the next pass.
//! - "Needs the updated driver" names no script (Swift: `(./scripts/
//!   install-driver.sh)`): the tray installs the driver itself and says
//!   so in a note.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use bridge_proto::control::{ControlMessage, MicState};
use bridge_proto::mic::{MicDemand, MicDemandAction};

use crate::mic_engine::{MicCounts, MicEngine, MicReader, OpusMicDecoder};
use crate::sender_control::{SenderCommand, SenderController, SessionId};

/// "Phone sending" = a mic datagram within this window (seconds).
pub const MIC_LIVE_WINDOW: f64 = 1.0;
/// The feeder stops this long after the reader started fading out (its
/// fade is 5 ms; Swift waits 40 ms).
pub const FEEDER_STOP_DELAY: f64 = 0.040;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the menu says about the phone microphone (Swift `MicMenuStatus`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MicStatus {
    /// The installed driver has no "iPhone Mic" device yet.
    DriverMissing,
    /// No app has the mic open.
    #[default]
    Off,
    /// An app (a call) has the mic open; the phone is not sending (why).
    InUse { waiting_for: String },
    /// Mic audio arrives from the phone.
    Live { phone: String, muted: bool },
}

impl MicStatus {
    pub fn text(&self) -> String {
        match self {
            Self::DriverMissing => "Mic: needs the updated driver".into(),
            Self::Off => "Mic: off".into(),
            Self::InUse { waiting_for } => format!("Mic: in use by a call — {waiting_for}"),
            Self::Live { phone, muted: true } => format!("Mic: {phone} is muted"),
            Self::Live { phone, muted: false } => format!("Mic: {phone} sending"),
        }
    }
}

/// One phone as the mic logic needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct MicPhone {
    pub id: SessionId,
    pub name: String,
    /// The stream goes to this phone's receiver.
    pub streaming_to: bool,
}

/// The sender's state the mic logic reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MicContext {
    /// Sessions that said hello, in session order.
    pub phones: Vec<MicPhone>,
    /// The sender is streaming (to anyone).
    pub streaming: bool,
}

impl MicContext {
    pub fn of(controller: &SenderController) -> Self {
        Self {
            phones: controller
                .hellos()
                .into_iter()
                .map(|(id, hello)| MicPhone {
                    id,
                    name: hello.phone_name.clone(),
                    streaming_to: controller.is_streaming_to(hello),
                })
                .collect(),
            streaming: controller.stream_target().is_some(),
        }
    }

    fn phone(&self, id: SessionId) -> Option<&MicPhone> {
        self.phones.iter().find(|p| p.id == id)
    }
}

/// What the audio side says about the mic stream.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MicLive {
    /// Seconds since the last mic datagram (`None`: none this run).
    pub packet_age: Option<f64>,
    pub muted: bool,
}

/// The result of a refresh: messages for the phones, and whether the
/// feeder starts or stops.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MicStep {
    pub commands: Vec<SenderCommand>,
    pub action: Option<MicDemandAction>,
}

/// The mic's control logic (pure; time passed in, seconds).
#[derive(Debug, Default)]
pub struct MicLink {
    demand: MicDemand,
    /// Each phone's last reported mic.
    states: BTreeMap<SessionId, MicState>,
    /// The phone that was sent `micStart`.
    requested: Option<SessionId>,
    driver_has_mic: bool,
    status: MicStatus,
}

impl MicLink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> &MicStatus {
        &self.status
    }

    /// The phone was asked to send (between start and stop).
    pub fn active(&self) -> bool {
        self.demand.active()
    }

    pub fn requested(&self) -> Option<SessionId> {
        self.requested
    }

    /// Swift `refreshMic`: `device` is the mic device's "running
    /// somewhere" (`None`: the driver has no mic device).
    pub fn refresh(&mut self, device: Option<bool>, now: f64, context: &MicContext, live: MicLive) -> MicStep {
        // Sessions that are gone (closed, or replaced by a reconnect).
        self.states.retain(|id, _| context.phone(*id).is_some());
        if self.requested.is_some_and(|id| context.phone(id).is_none()) {
            self.requested = None;
        }
        self.driver_has_mic = device.is_some();
        let mut step = MicStep { commands: Vec::new(), action: self.demand.update(device == Some(true), now) };
        if step.action == Some(MicDemandAction::Stop) {
            if let Some(id) = self.requested.take() {
                step.commands.push(SenderCommand::Send(id, ControlMessage::MicStop));
            }
        }
        if self.demand.active() {
            step.commands.extend(self.request(context));
        }
        self.publish(context, live);
        step
    }

    /// A phone reported its mic (protocol version 4). Only for sessions
    /// that said hello.
    pub fn mic_state(&mut self, id: SessionId, state: MicState, context: &MicContext, live: MicLive) -> Vec<SenderCommand> {
        if context.phone(id).is_none() {
            return Vec::new();
        }
        let (armed, sending) = (state.armed, state.sending);
        self.states.insert(id, state);
        if !armed && self.requested == Some(id) {
            self.requested = None;
        }
        let mut commands = Vec::new();
        if self.demand.active() {
            commands = self.request(context);
            // A phone that re-armed (app relaunch) needs the request again.
            if armed && !sending && self.requested == Some(id) && commands.is_empty() {
                commands.push(SenderCommand::Send(id, ControlMessage::MicStart));
            }
        }
        self.publish(context, live);
        commands
    }

    pub fn session_closed(&mut self, id: SessionId) {
        self.states.remove(&id);
        if self.requested == Some(id) {
            self.requested = None;
        }
    }

    /// Stop: `micStop` to the phone asked (the sender is going away).
    pub fn shutdown(&mut self) -> Vec<SenderCommand> {
        self.requested.take().map(|id| SenderCommand::Send(id, ControlMessage::MicStop)).into_iter().collect()
    }

    /// Swift `requestMicFromStreamingPhone`: `micStart` to the phone being
    /// streamed to when its mic is armed (and `micStop` to the phone asked
    /// before, after a switch).
    fn request(&mut self, context: &MicContext) -> Vec<SenderCommand> {
        let target = context
            .phones
            .iter()
            .find(|p| p.streaming_to && self.states.get(&p.id).is_some_and(|s| s.armed))
            .map(|p| p.id);
        if target == self.requested {
            return Vec::new();
        }
        let mut commands = Vec::new();
        if let Some(previous) = self.requested {
            commands.push(SenderCommand::Send(previous, ControlMessage::MicStop));
        }
        self.requested = target;
        if let Some(target) = target {
            commands.push(SenderCommand::Send(target, ControlMessage::MicStart));
        }
        commands
    }

    /// Swift `publishMicStatus`.
    fn publish(&mut self, context: &MicContext, live: MicLive) {
        let requested = self.requested.and_then(|id| context.phone(id));
        self.status = if !self.driver_has_mic {
            MicStatus::DriverMissing
        } else if !self.demand.active() {
            MicStatus::Off
        } else if let Some(phone) = requested.filter(|_| live.packet_age.is_some_and(|age| age < MIC_LIVE_WINDOW)) {
            MicStatus::Live { phone: phone.name.clone(), muted: live.muted }
        } else if let Some(problem) = requested.and_then(|p| self.states.get(&p.id)).and_then(|s| s.problem.clone()) {
            MicStatus::InUse { waiting_for: problem }
        } else if requested.is_some() {
            MicStatus::InUse { waiting_for: "waiting for the iPhone".into() }
        } else if !context.streaming {
            MicStatus::InUse { waiting_for: "stream to an iPhone to use its mic".into() }
        } else {
            MicStatus::InUse { waiting_for: "turn on Talk through iPhone on the phone".into() }
        };
    }
}

/// The OS side of the mic: the driver's devices.
pub trait MicSystem: Send {
    /// The mic device's "running somewhere" (`None`: no mic device, an
    /// older driver). Called on every control pass: an implementation
    /// re-reads the device on its change events or once a second.
    fn device(&mut self) -> Option<bool>;
    /// Starts playing `reader` into the feed device (the reader is pulled
    /// in the device's realtime callback).
    fn start_feeder(&mut self, reader: MicReader) -> Result<(), String>;
    /// Stops the feeder (nothing when it does not run).
    fn stop_feeder(&mut self);
}

/// Makes the sender's [`MicSystem`] when it starts (the config carries
/// this, the control thread owns the system).
#[derive(Clone)]
pub struct MicSystemSource(Arc<dyn Fn() -> Box<dyn MicSystem> + Send + Sync>);

impl MicSystemSource {
    pub fn new(make: impl Fn() -> Box<dyn MicSystem> + Send + Sync + 'static) -> Self {
        Self(Arc::new(make))
    }

    pub fn make(&self) -> Box<dyn MicSystem> {
        (self.0)()
    }
}

impl fmt::Debug for MicSystemSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MicSystemSource")
    }
}

/// The platform's mic system (`None`: no phone mic on this platform).
pub fn platform_mic_system() -> Option<MicSystemSource> {
    #[cfg(target_os = "macos")]
    {
        Some(MicSystemSource::new(|| Box::new(crate::mic_macos::MacMicSystem::new()) as Box<dyn MicSystem>))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// What a tray or the CLI shows (published on change).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MicReport {
    pub status: MicStatus,
    /// Why the feeder did not start (`None`: it runs, or is not needed).
    pub feeder_error: Option<String>,
    pub counts: MicCounts,
}

/// The mic on the sender's control thread: [`MicLink`] plus the engine and
/// the OS side.
pub struct MicRunner {
    link: MicLink,
    engine: Arc<MicEngine>,
    system: Box<dyn MicSystem>,
    feeder_running: bool,
    /// The feeder stops at this time (after the reader's fade).
    stop_feeder_at: Option<f64>,
    feeder_error: Option<String>,
    report: Arc<Mutex<MicReport>>,
}

impl MicRunner {
    pub fn new(system: Box<dyn MicSystem>, engine: Arc<MicEngine>) -> Self {
        Self {
            link: MicLink::new(),
            engine,
            system,
            feeder_running: false,
            stop_feeder_at: None,
            feeder_error: None,
            report: Arc::default(),
        }
    }

    pub fn report(&self) -> Arc<Mutex<MicReport>> {
        Arc::clone(&self.report)
    }

    pub fn engine(&self) -> Arc<MicEngine> {
        Arc::clone(&self.engine)
    }

    fn live(&self, now: f64) -> MicLive {
        MicLive { packet_age: self.engine.packet_age(now), muted: self.engine.phone_muted() }
    }

    /// A message from a session that said hello (only `micState` matters).
    pub fn message(&mut self, id: SessionId, message: &ControlMessage, controller: &SenderController, now: f64) -> Vec<SenderCommand> {
        let ControlMessage::MicState(state) = message else { return Vec::new() };
        if !controller.has_hello(id) {
            return Vec::new();
        }
        let context = MicContext::of(controller);
        let commands = self.link.mic_state(id, state.clone(), &context, self.live(now));
        self.publish();
        commands
    }

    pub fn session_closed(&mut self, id: SessionId) {
        self.link.session_closed(id);
    }

    /// One control pass.
    pub fn poll(&mut self, controller: &SenderController, now: f64) -> Vec<SenderCommand> {
        let device = self.system.device();
        let context = MicContext::of(controller);
        let step = self.link.refresh(device, now, &context, self.live(now));
        match step.action {
            Some(MicDemandAction::Start) => {
                self.engine.begin();
                self.stop_feeder_at = None;
                if !self.feeder_running {
                    let reader = self.engine.make_reader(OpusMicDecoder::boxed());
                    match self.system.start_feeder(reader) {
                        Ok(()) => {
                            self.feeder_running = true;
                            self.feeder_error = None;
                        }
                        Err(error) => {
                            self.engine.reader_stopped();
                            self.feeder_error = Some(error);
                        }
                    }
                }
            }
            Some(MicDemandAction::Stop) => {
                self.engine.end();
                self.feeder_error = None;
                if self.feeder_running {
                    self.stop_feeder_at = Some(now + FEEDER_STOP_DELAY);
                }
            }
            None => {}
        }
        if self.stop_feeder_at.is_some_and(|at| now >= at) {
            self.stop_feeder_now();
        }
        self.publish();
        step.commands
    }

    fn stop_feeder_now(&mut self) {
        self.stop_feeder_at = None;
        if self.feeder_running {
            self.system.stop_feeder();
            self.engine.reader_stopped();
            self.feeder_running = false;
        }
    }

    /// The sender stops: `micStop` to the phone asked, the feeder off.
    pub fn shutdown(&mut self) -> Vec<SenderCommand> {
        self.engine.end();
        self.stop_feeder_now();
        let commands = self.link.shutdown();
        self.publish();
        commands
    }

    fn publish(&self) {
        let report = MicReport {
            status: self.link.status().clone(),
            feeder_error: self.feeder_error.clone(),
            counts: self.engine.counts(),
        };
        let mut published = lock(&self.report);
        if *published != report {
            *published = report;
        }
    }
}

#[cfg(test)]
mod tests;
