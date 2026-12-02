import AVFoundation
import BridgeCore
import CallKit
import Foundation
import os
import UIKit

/// One system audio event, parsed into Sendable values on the posting
/// thread before it hops to the main actor.
enum AudioSystemEvent: Sendable {
    case interruptionBegan(reason: UInt?)
    case interruptionEnded(shouldResume: Bool)
    /// `silenceSecondaryAudioHintNotification` with `.end`: another app's
    /// primary audio stopped (`.begin` is not delivered as an event).
    case otherAudioHintEnded
    case routeChanged(reason: UInt)
    case mediaServicesLost
    case mediaServicesReset
    case engineConfigurationChanged(engine: ObjectIdentifier?)
    case appBecameActive
}

/// Keeps audio playing no matter what the system does to the session.
///
/// The audio engine can be stopped behind the app's back at any time: an
/// interruption (call, Siri, another app, a launch while locked), a route
/// change (AirPods in or out) that changes the hardware format — the engine
/// then posts `AVAudioEngineConfigurationChange` and stays stopped — or a
/// media-services reset that invalidates every AV object. The network side
/// keeps filling the jitter buffer regardless, so a stopped engine shows up
/// as packets received and nothing played. This controller:
/// - activates the session at launch and whenever the app becomes active;
/// - restarts the engine after route and configuration changes, and
///   rebuilds it after a media-services reset;
/// - runs a watchdog (`PlaybackWatchdog`, 4 Hz) that restarts the engine when
///   packets arrived but nothing was played for 1 s, whatever the cause.
///
/// Interruptions: the session is non-mixable, so starting the engine
/// (`setActive(true)`) pauses whichever app holds the audio. Once an
/// interruption begins (a video, another player, a call, Siri) the
/// controller yields (`AudioFocusPolicy`): none of the automatic paths above
/// starts the engine. The network session keeps running only while the app
/// does: in the foreground, or in the background for as long as iOS keeps a
/// yielded app (which plays and records nothing) running — usually only
/// briefly. Playback comes back on `.shouldResume`, on the user's play /
/// toggle (`handleMediaCommand`) or in-app Resume (`resumeLocalPlayback`),
/// when the app becomes active while no other app is playing, or — while
/// the app stays in the foreground — when the other app's audio stops (the
/// secondary-audio hint, best effort; a 1 Hz `isOtherAudioPlaying`
/// re-check). A `.shouldResume` resume that fails is retried in the
/// background, paced 1 … 30 s, until it works, the user acts or another app
/// is seen playing — within the finite background time held for the series
/// (`BackgroundTimeHolder`, `UIApplication.beginBackgroundTask`); when that
/// runs out the series pauses and continues at the next wake-up (an
/// interruption ending with `.shouldResume`, a foreground return, a route
/// change). `onYieldedChanged` reports the state so the UI offers Resume and
/// the lock screen shows the receiver paused.
///
/// The Mac follows: yielding pauses the active Mac's media when it takes
/// playback commands and reports playing, and the first resume that starts
/// the engine plays it again — only if this controller paused it and the
/// user has not played or paused it since (`AudioFocusPolicy`). The commands
/// go out through `onMacCommand`; `macPlayback` reads the Mac's state.
///
/// Capture ("Talk through iPhone"): `setCaptureEnabled` fades the output
/// out, rebuilds the engine with or without the input (the category switch
/// `.playback` ↔ `.playAndRecord` needs it) and starts it again. A route
/// change that flips the need for echo cancellation (AirPods in / out)
/// rebuilds too. iOS refuses to start recording from the background, so a
/// restart there that fails with the input falls back to playback only and
/// reports the capture as suspended (`onCaptureSuspended`); the phone's mic
/// model re-arms when the app is in the foreground again.
///
/// Framework callbacks are created in `nonisolated` factories, capture only
/// Sendable state and hop to the main actor, where all state lives. The
/// supervision loop is owned here, not by any view.
@MainActor
final class PlaybackController {
    /// Telemetry for the stats line and the UI.
    struct Snapshot: Sendable {
        var engineRunning: Bool
        var renderCallsPerSecond: Int
        var engineRestarts: Int
        var sessionSampleRate: Double
        var ioBufferMilliseconds: Double
        var routeChanges: Int
        var interruptions: Int
        var concealment: ConcealmentStats
        /// Codec / frame size of the stream being played.
        var stream: PlayoutStream?
    }

    private let output: AudioOutput
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "playback")
    private let observerTokens = ObserverTokens()
    private let clockStart = ContinuousClock.now
    private var watchdog = PlaybackWatchdog()
    private var focus = AudioFocusPolicy() {
        didSet {
            if focus.showsYielded != oldValue.showsYielded { onYieldedChanged?(focus.showsYielded) }
            if focus.needsBackgroundTime != oldValue.needsBackgroundTime {
                backgroundTime.hold(focus.needsBackgroundTime)
            }
        }
    }
    /// Finite background time for the retry of a failed system resume: a
    /// yielded app plays and records nothing, so without it iOS suspends the
    /// app soon after the resume failed. Held while the series is pending
    /// (also in the foreground, where it costs nothing and the time does not
    /// run); ended when the series ends or the time expires.
    private let backgroundTime: BackgroundTimeHolder
    /// Called on the main actor whenever the yielded state the UI and the
    /// lock screen show flips (it stays yielded until a resume has started
    /// the engine, so a failed resume does not flicker).
    var onYieldedChanged: ((Bool) -> Void)?
    /// A resume the user asked for (in-app Resume, play / toggle) failed:
    /// the message to show (nil clears it — a resume started or another
    /// one is under way).
    var onResumeError: ((String?) -> Void)?
    /// The play state of a Mac that takes playback commands (nil: none),
    /// for pausing it on yield and playing it on resume: the Mac with the
    /// given id (the one paused on yield) when it may still be played,
    /// otherwise the active Mac.
    var macPlayback: ((String?) -> AudioFocusPolicy.MacPlayback?)?
    /// Sends a playback command to the Mac with that source id (the pause on
    /// yield, the play on resume).
    var onMacCommand: ((MediaCommand, String) -> Void)?
    /// The pending resume was requested by the user (its failure is shown).
    private var userResumePending = false
    /// When the foreground re-check of other apps' audio last ran.
    private var lastOtherAudioCheck: TimeInterval = -.infinity
    /// Calls in progress (phone, FaceTime, CallKit VoIP): they own the audio
    /// whatever `isOtherAudioPlaying` says, so no automatic resume runs
    /// while one is up. One instance for the controller's lifetime.
    private let callObserver = CXCallObserver()
    private var callInProgress: Bool { callObserver.calls.contains { !$0.hasEnded } }
    private var superviseLoop: Task<Void, Never>?
    private var pendingRecovery: Task<Void, Never>?
    private var started = false
    private var hasStartedOnce = false

    private var engineRestarts = 0
    private var routeChanges = 0
    private var interruptions = 0
    private var renderCallsPerSecond = 0
    private var rateWindowStart: TimeInterval = 0
    private var rateWindowRenderCalls = 0
    /// Capture was on but had to be dropped (background restart failed).
    private(set) var captureSuspended = false
    /// Called when capture is dropped for that reason.
    var onCaptureSuspended: (() -> Void)?
    /// Called when a capture dropped by a failed resume may start again: the
    /// resume has since succeeded, the app is in the foreground and no call
    /// is up (`AudioFocusPolicy.takeCaptureRearm`).
    var onCaptureRearm: (() -> Void)?
    /// Voice processing of the running engine, and the last start's input
    /// rate (nil = no capture).
    var voiceProcessingActive: Bool { output.voiceProcessingActive }
    var captureContext: MicCaptureContext { output.captureContext }
    var captureRunning: Bool { output.captureEnabled && output.isRunning }
    /// Wait for the 10 ms output fade before tearing the engine down.
    private static let fadeOutDelay: Duration = .milliseconds(30)

    /// Supervision cadence: 250 ms.
    private static let superviseInterval: Duration = .milliseconds(250)
    /// Delay before a recovery restart, coalescing bursts of notifications
    /// (a route change is usually followed by a configuration change): 50 ms.
    private static let recoveryDelay: Duration = .milliseconds(50)

    /// What a capture change ended in (`setCaptureEnabled`).
    enum CaptureResult: Equatable {
        /// Capture runs.
        case running
        /// Capture is off (disarmed).
        case off
        /// Not armed: another app holds the audio (a video, another player,
        /// a call). A re-arm stays pending; the mic starts once the audio is
        /// this app's again, in the foreground.
        case refusedOtherAppAudio
        /// The capture did not start (playback continues without it).
        case failed
    }

    init(
        playbackEngine: any PlaybackEngine,
        backgroundTimeProvider: any BackgroundTimeProviding = ApplicationBackgroundTime()
    ) {
        output = AudioOutput(playbackEngine: playbackEngine)
        backgroundTime = BackgroundTimeHolder(
            provider: backgroundTimeProvider, name: "Retry the audio resume")
        backgroundTime.onExpired = { [weak self] in
            guard let self else { return }
            self.logger.notice(
                "background time for the resume retry ran out: paused until the next wake-up (attempts so far \(self.focus.failedResumeRetries))")
            self.focus.backgroundTimeExpired()
        }
    }

    deinit {
        superviseLoop?.cancel()
        pendingRecovery?.cancel()
    }

    var isEngineRunning: Bool { output.isRunning }

    /// Another app has the audio; the receiver waits for a resume trigger.
    var isYielded: Bool { !focus.allowsAutomaticStart }

    /// A playback command (app, lock screen, Control Center, AirPods):
    /// resumes local playback when the command asks for it while yielded,
    /// and returns what is left to send to the Mac (nil: consumed).
    /// `macIsPlaying`: the controllable Mac's reported play state (nil:
    /// unknown) — a toggle while yielded becomes Play for a paused Mac.
    func handleMediaCommand(_ command: MediaCommand, macIsPlaying: Bool?) -> MediaCommand? {
        let decision = focus.media(command, macIsPlaying: macIsPlaying)
        if decision.resumeLocally {
            logger.notice("resuming after interruption: user command \(command.rawValue, privacy: .public)")
            resume(reason: "user \(command.rawValue)", byUser: true)
        }
        return decision.forward
    }

    /// The in-app Resume: takes the audio back from the app that has it and
    /// restarts local playback. The Mac is played again once the engine
    /// runs, if it was paused on yield (`observeMac`). No-op while owned.
    func resumeLocalPlayback() {
        guard focus.userRequestedPlayback() else { return }
        logger.notice("resuming after interruption: in-app Resume")
        resume(reason: "user resume", byUser: true)
    }

    var partiallyPlayedFrames: Double { output.partiallyPlayedFrames }

    var snapshot: Snapshot {
        let session = AVAudioSession.sharedInstance()
        return Snapshot(
            engineRunning: output.isRunning,
            renderCallsPerSecond: renderCallsPerSecond,
            engineRestarts: engineRestarts,
            sessionSampleRate: session.sampleRate,
            ioBufferMilliseconds: session.ioBufferDuration * 1000,
            routeChanges: routeChanges,
            interruptions: interruptions,
            concealment: output.concealmentStats,
            stream: output.playoutStream)
    }

    /// Installs the observers and the supervision loop (once) and starts the
    /// engine. Never throws: a failed start is logged and retried by the
    /// watchdog, the next foreground activation or the next system event.
    func start() {
        guard !started else { return }
        started = true
        observerTokens.tokens = Self.installObservers(
            appDidBecomeActive: UIApplication.didBecomeActiveNotification,
            deliver: Self.makeDeliver(to: self))
        startEngine(reason: "launch")
        startSuperviseLoop()
    }

    // MARK: - Capture

    /// Arms (true) or disarms the microphone: fade out, rebuild with the new
    /// session category, start. `byUser`: the user's own toggle — only that
    /// clears a pending re-arm; an automatic arm (restored at launch, on a
    /// foreground return, a re-arm) leaves it pending. Returns what it ended
    /// in: an arm refused because another app holds the audio is reported
    /// apart from one that failed (playback continues without the mic in
    /// both cases), and leaves a re-arm pending.
    @discardableResult
    func setCaptureEnabled(_ enabled: Bool, reason: String, byUser: Bool) async -> CaptureResult {
        if !enabled, byUser { focus.captureSettingChangedByUser() }
        if enabled == output.captureEnabled, !captureSuspended, output.isRunning {
            if enabled { focus.captureStarted() }
            return enabled ? .running : .off
        }
        captureSuspended = false
        if enabled {
            switch focus.captureArmRequested(
                byUser: byUser, appActive: UIApplication.shared.applicationState == .active,
                otherAudioPlaying: isYielded && AVAudioSession.sharedInstance().isOtherAudioPlaying,
                callInProgress: isYielded && callInProgress)
            {
            case .arm:
                break
            case .resumeAndArm:
                // Armed in the foreground (by the user, or restored on
                // launch / foreground) with nothing else playing and no call up.
                watchdog.reset()
            case .refuse:
                // Another app plays: refuse without arming, so a later resume
                // does not start a mic the UI reported as off. The re-arm
                // stays pending.
                logger.notice("capture refused (\(reason, privacy: .public)): yielded to another app's audio")
                return .refusedOtherAppAudio
            }
        }
        if output.isRunning {
            output.beginFadeOut()
            try? await Task.sleep(for: Self.fadeOutDelay)
        }
        if enabled, isYielded {
            // An interruption began during the fade: refuse the same way.
            focus.captureArmRefused()
            logger.notice("capture refused (\(reason, privacy: .public)): interrupted while fading out")
            return .refusedOtherAppAudio
        }
        output.setCaptureEnabled(enabled)
        output.rebuildEngine()
        // While yielded (disarming only) this just records the setting:
        // starting would take the audio from the app that has it.
        startEngine(reason: reason)
        guard enabled else { return .off }
        if isYielded {
            // The resume this arm made failed (another app still holds the
            // audio): a refusal, not a mic failure — the re-arm stays pending.
            focus.captureArmRefused()
            logger.notice("capture refused (\(reason, privacy: .public)): the resume for it failed")
            return .refusedOtherAppAudio
        }
        guard output.captureEnabled, output.isRunning else { return .failed }
        focus.captureStarted()
        return .running
    }

    /// Fade, rebuild and start with the current settings (voice processing
    /// follows the new route).
    private func rebuildForRoute() {
        guard pendingRecovery == nil else { return }
        pendingRecovery = Task { [weak self] in
            guard let self else { return }
            self.output.beginFadeOut()
            try? await Task.sleep(for: Self.fadeOutDelay)
            self.pendingRecovery = nil
            guard self.output.needsVoiceProcessingChange else {
                if self.needsStart { self.startEngine(reason: "route change") }
                return
            }
            self.output.rebuildEngine()
            self.startEngine(reason: "route change: echo cancellation \(AudioOutput.outputIsBuiltIn() ? "on" : "off")")
        }
    }

    // MARK: - Events (main actor)

    private func handle(_ event: AudioSystemEvent) {
        switch event {
        case .interruptionBegan(let reason):
            interruptions += 1
            userResumePending = false
            let mac = macPlayback?(focus.pausedMacID)
            if let command = focus.interruptionBegan(mac: mac), let mac {
                logger.notice("yielded while the Mac plays: \(command.rawValue, privacy: .public) the Mac")
                onMacCommand?(command, mac.id)
            }
            logger.notice(
                "interruption began (reason \(reason.map(String.init) ?? "-", privacy: .public)); engine running: \(self.output.isRunning), yielded: \(self.isYielded)"
            )
        case .interruptionEnded(let shouldResume):
            // Without `.shouldResume` the other app keeps the audio: wait for
            // the user (play / toggle, opening the app). Packets still
            // arriving from the Mac are no reason to take it back.
            let restart = focus.interruptionEnded(shouldResume: shouldResume)
            logger.notice("interruption ended (shouldResume \(shouldResume)); yielded: \(self.isYielded)")
            if restart {
                resume(reason: "interruption ended")
            }
        case .otherAudioHintEnded:
            // Delivered only to a foreground app with an active session, so
            // usually not while yielded; the 1 Hz re-check in `supervise`
            // covers the rest.
            let appActive = UIApplication.shared.applicationState == .active
            let otherAudioPlaying = AVAudioSession.sharedInstance().isOtherAudioPlaying
            if focus.otherAudioHintEnded(
                appActive: appActive, otherAudioPlaying: otherAudioPlaying, callInProgress: callInProgress)
            {
                logger.notice("other app's audio stopped (secondary-audio hint): resuming after interruption")
                resume(reason: "other audio stopped")
            }
        case .routeChanged(let reason):
            routeChanges += 1
            // A wake-up: a retry series paused for lack of background time
            // continues (with new background time).
            focus.retryWakeUp(now: elapsedSeconds())
            logger.notice(
                "route change: \(Self.describeRouteChange(reason), privacy: .public) → \(Self.describeCurrentRoute(), privacy: .public)"
            )
            // Keep playing on whatever the new route is (restart if the
            // change stopped the engine; a format change also posts a
            // configuration change, handled below).
            if output.needsVoiceProcessingChange {
                rebuildForRoute()
            } else {
                scheduleRecovery(reason: "route change")
            }
        case .mediaServicesLost:
            logger.error("media services were lost")
        case .mediaServicesReset:
            logger.error("media services were reset: rebuilding session and engine")
            output.rebuildEngine()
            scheduleRecovery(reason: "media services reset")
        case .engineConfigurationChanged(let engine):
            // Stale notifications from an engine replaced by a rebuild are
            // ignored; ours has stopped and uninitialized itself.
            guard engine == nil || engine == output.engineIdentifier else { return }
            logger.notice("engine configuration change → \(Self.describeCurrentRoute(), privacy: .public)")
            scheduleRecovery(reason: "engine configuration change")
        case .appBecameActive:
            // A wake-up: a paused retry series continues once the app is in
            // the background again (the foreground check has it until then).
            focus.retryWakeUp(now: elapsedSeconds())
            let wasYielded = isYielded
            let otherAudioPlaying = AVAudioSession.sharedInstance().isOtherAudioPlaying
            guard focus.appBecameActive(otherAudioPlaying: otherAudioPlaying, callInProgress: callInProgress) else {
                logger.notice("app became active: another app is playing or a call is up, staying yielded")
                return
            }
            if wasYielded {
                logger.notice("app became active, nothing else playing: resuming after interruption")
                resume(reason: "app became active")
                return
            }
            if output.isRunning {
                do {
                    try output.activateSession()
                } catch {
                    logger.error("session activation on foreground failed: \(error.localizedDescription, privacy: .public)")
                }
            } else {
                scheduleRecovery(reason: "app became active")
            }
        }
    }

    /// Takes the audio back after an interruption (the policy already moved
    /// to owned): a fresh stall clock, then the usual coalesced restart.
    /// While the resume is unconfirmed every recovery path starts the engine
    /// even if it reports running (another app holds the session), and that
    /// start settles it (`startEngine`): on failure the receiver goes back
    /// to yielded.
    private func resume(reason: String, byUser: Bool = false) {
        if byUser {
            userResumePending = true
            onResumeError?(nil)
        }
        watchdog.reset()
        scheduleRecovery(reason: reason)
    }

    /// Whether a recovery has to (re)start the engine: it stopped, or a
    /// resume is unconfirmed — the session is another app's then, even if
    /// the engine still reports running.
    private var needsStart: Bool { !output.isRunning || focus.resumeUnconfirmed }

    /// A resume's engine start failed (the other app still holds the audio,
    /// e.g. `setActive(true)` was refused, or the engine did not start after
    /// the session did): back to yielded — Resume shown, lock screen paused,
    /// the polling re-check waits a whole new quiet period. The engine is
    /// stopped instead of being left half started. When the attempt did
    /// activate the session (`activatedSession`: either the capture attempt
    /// or the one without the mic), the session is released with
    /// `notifyOthersOnDeactivation`, so the app it paused can continue.
    private func revertFailedResume(reason: String, error: any Error, activatedSession: Bool) {
        output.stop()
        if activatedSession {
            do {
                try AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            } catch {
                logger.notice(
                    "session deactivation after a failed resume: \(error.localizedDescription, privacy: .public)")
            }
        }
        logger.error(
            "resume failed (\(reason, privacy: .public)): \(error.localizedDescription, privacy: .public); yielded again")
        if userResumePending {
            userResumePending = false
            onResumeError?("Couldn't resume on this iPhone: another app is still using the audio. Try again when it stops.")
        }
    }

    /// Restarts the engine shortly if it is not running by then (or a resume
    /// is unconfirmed, `needsStart`), coalescing
    /// notification bursts (route change + configuration change, or an
    /// interruption end + foreground activation). Every case where the
    /// system stops the IO leaves `isRunning` false — interruption,
    /// configuration change, a fresh engine after a media-services reset; a
    /// stopped IO that still reports running is caught by the watchdog.
    private func scheduleRecovery(reason: String) {
        guard pendingRecovery == nil else { return }
        pendingRecovery = Task { [weak self] in
            try? await Task.sleep(for: Self.recoveryDelay)
            guard let self else { return }
            self.pendingRecovery = nil
            if self.needsStart {
                self.startEngine(reason: reason)
            }
        }
    }

    /// (Re)starts the engine. On failure it logs; while the audio is owned
    /// the retry is left to the watchdog and the next system event, while a
    /// resume is unconfirmed the receiver goes back to yielded
    /// (`revertFailedResume`) and waits for the next resume trigger. A start
    /// that fails with capture on (recording cannot start in the background)
    /// retries without it, so playback never dies for the mic.
    @discardableResult
    private func startEngine(reason: String) -> Bool {
        guard focus.allowsAutomaticStart else {
            logger.notice("engine start skipped (\(reason, privacy: .public)): yielded to another app's audio")
            return false
        }
        // Settled once, on the final result (a capture start that fails
        // retries without the mic first).
        let activationsBefore = output.sessionActivations
        let captureBefore = output.captureEnabled
        if let error = attemptStart(reason: reason) {
            if focus.startFailed(captureDropped: captureBefore && !output.captureEnabled) {
                revertFailedResume(
                    reason: reason, error: error,
                    activatedSession: output.sessionActivations != activationsBefore)
            }
            return false
        }
        focus.startSucceeded()
        userResumePending = false
        observeMac()
        return true
    }

    /// The active Mac reported its play state (or its control connection
    /// went away): a pause sent on yield is confirmed, or the user took the
    /// Mac over, or a play pending since the resume can go out.
    func macPlaybackChanged() {
        observeMac()
    }

    /// Hands the Mac paused on yield its `play` once a resume has started
    /// the engine (`AudioFocusPolicy.macPlaybackObserved`). Cheap when
    /// nothing was paused; runs on every supervision tick too, so a play
    /// waiting for a reconnect is sent or given up on time.
    private func observeMac() {
        guard focus.pausedMacID != nil else { return }
        let mac = macPlayback?(focus.pausedMacID)
        guard let command = focus.macPlaybackObserved(mac, now: elapsedSeconds()), let mac else { return }
        logger.notice("resumed: \(command.rawValue, privacy: .public) the Mac paused on yield")
        onMacCommand?(command, mac.id)
    }

    /// One engine start; returns the error it failed with (nil: running).
    private func attemptStart(reason: String) -> (any Error)? {
        if output.captureEnabled {
            do {
                try output.start()
            } catch {
                logger.error(
                    "engine start with capture failed (\(reason, privacy: .public)): \(error.localizedDescription, privacy: .public); playback only")
                output.setCaptureEnabled(false)
                output.rebuildEngine()
                captureSuspended = true
                onCaptureSuspended?()
                return attemptStart(reason: reason + " (without mic)")
            }
            if hasStartedOnce { engineRestarts += 1 }
            hasStartedOnce = true
            logger.notice(
                "engine started with capture (\(reason, privacy: .public)); voice processing \(self.output.voiceProcessingActive), route \(Self.describeCurrentRoute(), privacy: .public)")
            return nil
        }
        do {
            let report = try output.start()
            if hasStartedOnce {
                engineRestarts += 1
            }
            hasStartedOnce = true
            logger.notice(
                """
                engine started (\(reason, privacy: .public)): session \(report.sessionSampleRate) Hz, \
                IO buffer \(report.ioBufferDuration * 1000, format: .fixed(precision: 2)) ms, \
                output latency \(report.outputLatency * 1000, format: .fixed(precision: 1)) ms, \
                hardware \(report.hardwareSampleRate) Hz × \(report.hardwareChannels), \
                \(report.direct ? "direct to output (no SRC)" : "via main mixer (sample-rate conversion)", privacy: .public); \
                restarts \(self.engineRestarts), route \(Self.describeCurrentRoute(), privacy: .public)
                """)
            return nil
        } catch {
            logger.error(
                "engine start failed (\(reason, privacy: .public)): \(error.localizedDescription, privacy: .public)")
            return error
        }
    }

    // MARK: - Supervision loop

    private func startSuperviseLoop() {
        guard superviseLoop == nil else { return }
        rateWindowStart = elapsedSeconds()
        rateWindowRenderCalls = output.renderCallCount
        superviseLoop = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                self.supervise()
                try? await Task.sleep(for: Self.superviseInterval)
            }
        }
    }

    /// One supervision tick: render-rate telemetry and the watchdog.
    private func supervise() {
        let now = elapsedSeconds()
        // Reuses the 2 Hz stats tick's snapshot when it is fresh (Rust engine:
        // one full `stats()` call less on the render thread's lock).
        let stats = output.withStatsSnapshot(maxAge: Self.superviseInterval) { output.jitterStats }
        let renderCalls = output.renderCallCount

        let rateWindow = now - rateWindowStart
        if rateWindow >= 1.0 {
            renderCallsPerSecond = Int(
                (Double(renderCalls - rateWindowRenderCalls) / rateWindow).rounded())
            rateWindowStart = now
            rateWindowRenderCalls = renderCalls
        }
        // A route change whose rebuild was coalesced away: flip echo
        // cancellation now.
        if output.needsVoiceProcessingChange, output.isRunning, pendingRecovery == nil {
            rebuildForRoute()
        }
        observeMac()
        // Yielded: silence is expected, not a stall. The watchdog is not fed
        // (a stall clock kept running would restart at once on resume).
        guard focus.allowsAutomaticStart else {
            checkOtherAudio(now: now)
            return
        }
        if focus.captureRearmPending, pendingRecovery == nil,
            focus.takeCaptureRearm(
                appActive: UIApplication.shared.applicationState == .active, callInProgress: callInProgress)
        {
            logger.notice("resumed after a failed resume that dropped the microphone: re-arming it")
            onCaptureRearm?()
        }

        let verdict = watchdog.evaluate(
            now: now, received: stats.received, played: stats.played, renderCalls: renderCalls)
        guard case .restart(let cause) = verdict else { return }
        let causeText = cause == .renderStopped
            ? "render callback stopped" : "rendering but nothing playable"
        logger.warning(
            "watchdog: packets arriving, nothing played for 1 s (\(causeText, privacy: .public)); engine running: \(self.output.isRunning)"
        )
        watchdog.recordRestart(now: now)
        startEngine(reason: "watchdog: \(causeText)")
    }

    /// Yielded: once a second, while the app is in the foreground, whether
    /// the other app's audio stopped (a PiP video closed or paused after the
    /// app became active) — resumes after the policy's quiet period. In the
    /// background, the paced retry of a failed system resume — only while
    /// the app still runs there, within the background time held for it.
    private func checkOtherAudio(now: TimeInterval) {
        guard now - lastOtherAudioCheck >= 1 else { return }
        lastOtherAudioCheck = now
        let appActive = UIApplication.shared.applicationState == .active
        if !appActive, focus.retryPending,
            focus.backgroundRetryCheck(
                now: now, appActive: false,
                otherAudioPlaying: AVAudioSession.sharedInstance().isOtherAudioPlaying,
                callInProgress: callInProgress)
        {
            logger.notice(
                "retrying a failed resume in the background (attempt \(self.focus.failedResumeRetries + 1))")
            resume(reason: "retry after failed resume")
            return
        }
        // Queried only in the foreground: the background answer is unused.
        let otherAudioPlaying = appActive && AVAudioSession.sharedInstance().isOtherAudioPlaying
        let callUp = appActive && callInProgress
        if focus.foregroundCheck(
            now: now, appActive: appActive, otherAudioPlaying: otherAudioPlaying, callInProgress: callUp)
        {
            logger.notice("no other app playing for a while in the foreground: resuming after interruption")
            resume(reason: "other audio stopped")
        }
    }

    private func elapsedSeconds() -> TimeInterval {
        let elapsed = ContinuousClock.now - clockStart
        return Double(elapsed.components.seconds) + Double(elapsed.components.attoseconds) * 1e-18
    }

    // MARK: - Nonisolated callback factories

    /// Registers the system observers. The closures are formed here, in a
    /// nonisolated context, so they carry no main-actor isolation (a
    /// main-actor closure invoked on a framework queue traps); they parse
    /// the notification into a Sendable event and hand it to `deliver`.
    nonisolated private static func installObservers(
        appDidBecomeActive: Notification.Name,
        deliver: @escaping @Sendable (AudioSystemEvent) -> Void
    ) -> [any NSObjectProtocol] {
        let names: [Notification.Name] = [
            AVAudioSession.interruptionNotification,
            AVAudioSession.routeChangeNotification,
            AVAudioSession.mediaServicesWereLostNotification,
            AVAudioSession.mediaServicesWereResetNotification,
            .AVAudioEngineConfigurationChange,
            AVAudioSession.silenceSecondaryAudioHintNotification,
            appDidBecomeActive,
        ]
        let center = NotificationCenter.default
        return names.map { name in
            center.addObserver(forName: name, object: nil, queue: nil) { notification in
                guard let event = parse(notification, appDidBecomeActive: appDidBecomeActive)
                else { return }
                deliver(event)
            }
        }
    }

    /// Hops each event to the main queue (FIFO, so events keep their order)
    /// and into the controller's main-actor state.
    nonisolated private static func makeDeliver(
        to controller: PlaybackController
    ) -> @Sendable (AudioSystemEvent) -> Void {
        { [weak controller] event in
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    controller?.handle(event)
                }
            }
        }
    }

    nonisolated private static func parse(
        _ notification: Notification,
        appDidBecomeActive: Notification.Name
    ) -> AudioSystemEvent? {
        let info = notification.userInfo
        switch notification.name {
        case AVAudioSession.interruptionNotification:
            guard let rawType = info?[AVAudioSessionInterruptionTypeKey] as? UInt,
                let type = AVAudioSession.InterruptionType(rawValue: rawType)
            else { return nil }
            switch type {
            case .began:
                // No `appWasSuspended` special case: iOS has not posted that
                // reason since 16, below the deployment target (18).
                return .interruptionBegan(reason: info?[AVAudioSessionInterruptionReasonKey] as? UInt)
            case .ended:
                let rawOptions = info?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0
                let options = AVAudioSession.InterruptionOptions(rawValue: rawOptions)
                return .interruptionEnded(shouldResume: options.contains(.shouldResume))
            @unknown default:
                return nil
            }
        case AVAudioSession.routeChangeNotification:
            return .routeChanged(reason: info?[AVAudioSessionRouteChangeReasonKey] as? UInt ?? 0)
        case AVAudioSession.mediaServicesWereLostNotification:
            return .mediaServicesLost
        case AVAudioSession.mediaServicesWereResetNotification:
            return .mediaServicesReset
        case AVAudioSession.silenceSecondaryAudioHintNotification:
            let rawType = info?[AVAudioSessionSilenceSecondaryAudioHintTypeKey] as? UInt
            guard let rawType, AVAudioSession.SilenceSecondaryAudioHintType(rawValue: rawType) == .end
            else { return nil }
            return .otherAudioHintEnded
        case .AVAudioEngineConfigurationChange:
            return .engineConfigurationChanged(
                engine: (notification.object as AnyObject?).map { ObjectIdentifier($0) })
        case appDidBecomeActive:
            return .appBecameActive
        default:
            return nil
        }
    }

    // MARK: - Log helpers

    private static func describeRouteChange(_ rawReason: UInt) -> String {
        switch AVAudioSession.RouteChangeReason(rawValue: rawReason) {
        case .newDeviceAvailable: "new device available"
        case .oldDeviceUnavailable: "old device unavailable"
        case .categoryChange: "category change"
        case .override: "override"
        case .wakeFromSleep: "wake from sleep"
        case .noSuitableRouteForCategory: "no suitable route"
        case .routeConfigurationChange: "route configuration change"
        default: "reason \(rawReason)"
        }
    }

    private static func describeCurrentRoute() -> String {
        let outputs = AVAudioSession.sharedInstance().currentRoute.outputs
        guard !outputs.isEmpty else { return "no output" }
        return outputs.map { "\($0.portName) [\($0.portType.rawValue)]" }.joined(separator: ", ")
    }
}

/// `UIApplication`'s background tasks, for `BackgroundTimeHolder`.
@MainActor
final class ApplicationBackgroundTime: BackgroundTimeProviding {
    func beginBackgroundTime(name: String, expiration: @escaping @MainActor @Sendable () -> Void) -> Int? {
        let identifier = UIApplication.shared.beginBackgroundTask(withName: name) {
            MainActor.assumeIsolated { expiration() }
        }
        return identifier == .invalid ? nil : identifier.rawValue
    }

    func endBackgroundTime(_ identifier: Int) {
        UIApplication.shared.endBackgroundTask(UIBackgroundTaskIdentifier(rawValue: identifier))
    }
}

/// Owns the block-observer tokens and unregisters them on deallocation. Only
/// touched from the main actor (assignment) and `deinit`.
private final class ObserverTokens: @unchecked Sendable {
    var tokens: [any NSObjectProtocol] = []

    deinit {
        for token in tokens {
            NotificationCenter.default.removeObserver(token)
        }
    }
}
