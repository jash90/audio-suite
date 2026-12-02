import Foundation

/// Who owns the phone's audio right now: the receiver, or another app that
/// interrupted it (a video, another player, a call, Siri).
///
/// The receiver uses a non-mixable `.playback` session, so every
/// `setActive(true)` takes the audio away from whichever app holds it and
/// pauses that app. After an interruption begins the receiver therefore
/// *yields*: no automatic restart (watchdog, route or configuration change,
/// media-services reset, microphone re-arm) may activate the session. It
/// takes the audio back only when that is clearly wanted:
/// - the interruption ended with `.shouldResume` (the call or Siri ended, or
///   the other app deactivated and asked others to resume);
/// - the user asked for playback (play / toggle in the app, on the lock
///   screen, in Control Center or on AirPods, or the in-app Resume);
/// - the app came to the foreground while no other app is playing, or,
///   while it is in the foreground, the other app's audio stopped (the
///   system's secondary-audio hint ended, or nothing else played for
///   `foregroundQuietPeriod`).
///
/// A resume the system asked for (`.shouldResume`) that fails — the other
/// app kept the session — is retried while the app is in the background
/// (within the background time described below), paced like the playback watchdog (1, 2, 4 … 30 s), until a start
/// succeeds, the user acts, a new interruption begins, or another app is
/// seen playing (`backgroundRetryCheck`). In the foreground the quiet-period
/// re-check (`foregroundCheck`) takes over.
///
/// A yielded receiver plays and records nothing, so iOS suspends it soon
/// after it goes to the background (`UIBackgroundModes` audio keeps an app
/// running only while it plays or records). The retry series therefore runs
/// only for the finite background time the app asks for while it is pending
/// (`needsBackgroundTime`). When that time runs out the series pauses
/// (`backgroundTimeExpired`) and continues at the next wake-up the app gets:
/// an interruption ending with `.shouldResume`, a foreground return or a
/// route change (`retryWakeUp`). Until then nothing is retried, and the
/// network session is suspended with the app.
///
/// A failed resume that had to drop the microphone (the capture start failed
/// first), or a microphone arm refused because another app holds the audio
/// (`captureArmRequested`), leaves a re-arm pending; it is handed back once
/// the audio is owned again, in the foreground and with no call up
/// (`takeCaptureRearm`). Only the user's own microphone toggle clears it.
///
/// While yielded, the lock screen shows the receiver as paused
/// (`isPlayingForNowPlaying(macIsPlaying:yielded:)`), so the first tap there is Play, which resumes
/// here.
///
/// The Mac follows the phone: yielding to another app pauses the Mac's
/// media when the Mac takes playback commands and reports it is playing
/// (`interruptionBegan(mac:)` returns `pause`), so the user misses nothing
/// while the other app plays. The receiver remembers it paused that Mac and
/// plays it again once a resume — of any kind — has started the engine
/// (`macPlaybackObserved`), exactly once. The user's own play / pause on the
/// Mac or from the phone in the meantime hands the Mac back to them: it is
/// not played again.
///
/// Pure value type, so the policy is unit-testable; `PlaybackController`
/// feeds it the system events and acts on the answers.
public struct AudioFocusPolicy: Sendable, Equatable {
    public enum State: Sendable, Equatable {
        /// The receiver plays (or may restart on its own).
        case owned
        /// Another session took the audio; wait for a resume trigger.
        case yielded
    }

    /// What to do with a playback command while the policy sees it.
    public struct MediaDecision: Sendable, Equatable {
        /// Start local playback (take the audio back) first.
        public var resumeLocally: Bool
        /// The command to pass on to the Mac (nil: consumed here).
        public var forward: MediaCommand?

        public init(resumeLocally: Bool, forward: MediaCommand?) {
            self.resumeLocally = resumeLocally
            self.forward = forward
        }
    }

    /// What to do with a microphone arm (`captureArmRequested`).
    public enum CaptureArmDecision: Sendable, Equatable {
        /// The audio is owned: arm.
        case arm
        /// Yielded, but the app is in the foreground with nothing else
        /// playing and no call up: take the audio back, then arm.
        case resumeAndArm
        /// Another app holds the audio: do not arm (starting the capture
        /// would take the audio from it). A re-arm stays pending.
        case refuse
    }

    /// The play state of the Mac whose audio plays here, when that Mac takes
    /// playback commands (otherwise the caller passes nil).
    public struct MacPlayback: Sendable, Equatable {
        /// The Mac's source id.
        public var id: String
        /// The Mac reports its Now Playing app is playing.
        public var isPlaying: Bool

        public init(id: String, isPlaying: Bool) {
            self.id = id
            self.isPlaying = isPlaying
        }
    }

    /// The Mac the receiver paused when it yielded.
    private struct MacPause: Sendable, Equatable {
        var id: String
        /// The Mac has reported paused since the pause was sent (until then
        /// a `playing` report may be one already in flight).
        var confirmed = false
        /// The receiver plays again (a resume started the engine): play the
        /// Mac as soon as it reports paused.
        var playPending = false
        /// Give up playing it after this (`macPlayWait`), when the Mac does
        /// not report in time (set on the first observation that cannot play).
        var playDeadline: TimeInterval?
    }

    /// What moved the receiver from yielded to owned, for the retry rule.
    private enum ResumeTrigger: Sendable, Equatable {
        /// `.shouldResume`, or a background retry of one.
        case system
        /// Foreground return, the secondary-audio hint, the quiet period.
        case automatic
        /// Play / toggle, the in-app Resume, arming the microphone.
        case user
    }

    public private(set) var state: State = .owned {
        didSet {
            guard state != oldValue else { return }
            otherAudioQuietSince = nil
            // Every yielded → owned move takes the audio back; it counts only
            // once the engine has started (`startSucceeded` / `startFailed`).
            resumeUnconfirmed = state == .owned
        }
    }
    private var resumeTrigger: ResumeTrigger = .automatic
    /// The policy took the audio back (yielded → owned) and the engine start
    /// that should follow has not succeeded yet.
    public private(set) var resumeUnconfirmed = false
    /// While yielded and in the foreground: since when no other app plays.
    private var otherAudioQuietSince: TimeInterval?
    /// Failed resumes in the background retry series (0: no retry pending).
    public private(set) var failedResumeRetries = 0
    /// When the next background retry is due (set on the first check after
    /// a failure, so the policy needs no clock in `startFailed`).
    private var retryAt: TimeInterval?
    /// The retry series ran out of background time (the app is about to be
    /// suspended): no attempt until the next wake-up (`retryWakeUp`).
    public private(set) var retryPaused = false
    /// A failed resume dropped the microphone, or an arm was refused while
    /// another app held the audio: re-arm it once owned again.
    public private(set) var captureRearmPending = false
    /// The Mac paused on yield, nil: none (or the user took it over).
    private var macPause: MacPause?

    /// The id of the Mac the receiver paused when it yielded and will play
    /// again on resume (nil: none).
    public var pausedMacID: String? { macPause?.id }
    /// A resume has started the engine and the paused Mac is still to be
    /// played (it has not reported paused since, e.g. its control connection
    /// is reconnecting after the app was suspended).
    public var macPlayPending: Bool { macPause?.playPending ?? false }

    /// How long a pending Mac play waits for the paused Mac to report (it
    /// reconnects after a foreground return): 15 s. After that the Mac is
    /// left as it is.
    public static let macPlayWait: TimeInterval = 15

    /// How long no other app must play, while the receiver is yielded and in
    /// the foreground, before it takes the audio back on its own: 2 s, so a
    /// video's brief gap (buffering, the switch to the next item) does not
    /// pause it.
    public static let foregroundQuietPeriod: TimeInterval = 2

    /// Delay before background retry `attempt` (1-based): 1, 2, 4, 8, 16,
    /// then 30 s — the playback watchdog's restart backoff.
    public static func retryDelay(attempt: Int) -> TimeInterval {
        min(pow(2, Double(max(attempt, 1) - 1)), 30)
    }

    /// Whether a background retry is pending.
    public var retryPending: Bool { failedResumeRetries > 0 }

    /// Whether the app should hold finite background time
    /// (`UIApplication.beginBackgroundTask`) so the retry series can run: a
    /// series is pending and has not run out of that time. Also true during
    /// an attempt (the start is not settled yet).
    public var needsBackgroundTime: Bool { retryPending && !retryPaused }

    public init() {}

    /// Whether automatic recovery (watchdog, route / configuration change,
    /// media-services reset, a capture rebuild) may start the engine, which
    /// activates the session.
    public var allowsAutomaticStart: Bool { state == .owned }

    /// What the UI and the lock screen should show: yielded, also while a
    /// resume is still unconfirmed — so a resume that fails does not flash
    /// Resume away and the lock screen to playing for a moment.
    public var showsYielded: Bool { state == .yielded || resumeUnconfirmed }

    /// The engine started: a pending resume is confirmed and any background
    /// retry series ends. A Mac paused on yield is now to be played
    /// (`macPlaybackObserved` hands out the `play`).
    public mutating func startSucceeded() {
        resumeUnconfirmed = false
        cancelRetry()
        if state == .owned, macPause != nil { macPause?.playPending = true }
    }

    /// The paused Mac's latest report (`mac`: the active Mac's play state
    /// while it takes playback commands, nil otherwise; `now`: a monotonic
    /// clock in seconds). Call it on every Now Playing report, after a start
    /// succeeded and periodically. Returns `play` once — to send to `mac` —
    /// when a resume started the engine and the Mac still reports paused.
    ///
    /// A `playing` report after the Mac confirmed the pause means the user
    /// started it themselves: it is theirs again, nothing is sent (a pause
    /// that follows stays). One before that confirmation may be in flight
    /// and is ignored. A pending play that the Mac does not answer within
    /// `macPlayWait` (it stays unreachable or is no longer the active,
    /// controllable Mac) is dropped.
    public mutating func macPlaybackObserved(_ mac: MacPlayback?, now: TimeInterval) -> MediaCommand? {
        guard var pause = macPause else { return nil }
        defer { if macPause != nil { macPause = pause } }
        if let mac, mac.id == pause.id {
            if !mac.isPlaying {
                pause.confirmed = true
                if pause.playPending {
                    macPause = nil
                    return .play
                }
                return nil
            }
            if pause.confirmed {
                macPause = nil
                return nil
            }
        }
        guard pause.playPending else { return nil }
        guard let deadline = pause.playDeadline else {
            pause.playDeadline = now + Self.macPlayWait
            return nil
        }
        if now >= deadline { macPause = nil }
        return nil
    }

    /// The engine start failed. After a resume (unconfirmed) the receiver
    /// goes back to yielded — the other app still holds the audio, e.g.
    /// `setActive(true)` was refused — so the Resume control and a paused
    /// lock screen come back, and the polling re-check needs a whole new
    /// `foregroundQuietPeriod` before it tries again (no retry burst).
    /// Returns whether it reverted to yielded. A failed start while the
    /// audio was already confirmed as owned changes nothing (the watchdog
    /// retries it).
    ///
    /// A failed system resume (`.shouldResume`, or a retry of one) starts or
    /// continues the background retry series. `captureDropped`: the start
    /// had to give up the microphone, so a re-arm is left pending.
    @discardableResult
    public mutating func startFailed(captureDropped: Bool = false) -> Bool {
        guard resumeUnconfirmed else { return false }
        if resumeTrigger == .system || retryPending {
            failedResumeRetries += 1
            retryAt = nil
            // The app is running now: the series goes on.
            retryPaused = false
        }
        if captureDropped { captureRearmPending = true }
        state = .yielded
        return true
    }

    /// Background retry of a failed system resume (`now`: a monotonic clock
    /// in seconds, ticked about once a second). Returns whether to restart
    /// playback now. Only in the background (`appActive` false; the
    /// foreground has `foregroundCheck`). The first check after a failure
    /// schedules the attempt `retryDelay` later; another app seen playing
    /// ends the series (it keeps the session), a call postpones it.
    public mutating func backgroundRetryCheck(
        now: TimeInterval, appActive: Bool, otherAudioPlaying: Bool, callInProgress: Bool = false
    ) -> Bool {
        guard state == .yielded, retryPending, !retryPaused, !appActive else { return false }
        guard !otherAudioPlaying else {
            cancelRetry()
            return false
        }
        guard let due = retryAt else {
            retryAt = now + Self.retryDelay(attempt: failedResumeRetries)
            return false
        }
        guard now >= due, !callInProgress else { return false }
        retryAt = nil
        take(.system)
        return true
    }

    /// The background time held for the retry series ran out (the app is
    /// about to be suspended): the series pauses — it is not dropped — and
    /// `needsBackgroundTime` turns false, so no new time is asked for until
    /// the next wake-up.
    public mutating func backgroundTimeExpired() {
        guard retryPending else { return }
        retryPaused = true
        retryAt = nil
    }

    /// A wake-up point while a retry series may be paused: a foreground
    /// return or a route change (an interruption ending with `.shouldResume`
    /// resumes on its own, `interruptionEnded`). A paused series continues,
    /// its next background attempt due at once (`now`: the same monotonic
    /// clock as `backgroundRetryCheck`); `needsBackgroundTime` turns true
    /// again. A running series keeps its schedule.
    public mutating func retryWakeUp(now: TimeInterval) {
        guard retryPending, retryPaused else { return }
        retryPaused = false
        retryAt = now
    }

    /// The pending microphone re-arm, handed out once: the audio is owned
    /// and confirmed, the app is in the foreground (recording cannot start
    /// in the background) and no call is up.
    public mutating func takeCaptureRearm(appActive: Bool, callInProgress: Bool) -> Bool {
        guard captureRearmPending, state == .owned, !resumeUnconfirmed, appActive, !callInProgress
        else { return false }
        captureRearmPending = false
        return true
    }

    /// The user turned the microphone off (or on themselves): no re-arm.
    /// Only the user's own toggle calls this — an automatic arm (restored at
    /// launch or on a foreground return, or a re-arm) must not drop a
    /// pending re-arm.
    public mutating func captureSettingChangedByUser() {
        captureRearmPending = false
    }

    /// A microphone arm (`byUser`: the user's toggle; otherwise restored at
    /// launch, on a foreground return, or a re-arm). While owned it arms.
    /// While yielded it resumes first when the app is in the foreground
    /// with nothing else playing and no call up; otherwise it is refused and
    /// a re-arm stays pending, so the microphone starts once the audio is
    /// owned again (`takeCaptureRearm`).
    public mutating func captureArmRequested(
        byUser: Bool, appActive: Bool, otherAudioPlaying: Bool, callInProgress: Bool = false
    ) -> CaptureArmDecision {
        if byUser { captureSettingChangedByUser() }
        guard state == .yielded else { return .arm }
        guard appActive, !otherAudioPlaying, !callInProgress else {
            captureArmRefused()
            return .refuse
        }
        cancelRetry()
        take(.user)
        return .resumeAndArm
    }

    /// An arm was refused after `captureArmRequested` allowed it (an
    /// interruption began meanwhile): the re-arm stays pending.
    public mutating func captureArmRefused() {
        captureRearmPending = true
    }

    /// The capture runs: nothing left to re-arm.
    public mutating func captureStarted() {
        captureRearmPending = false
    }

    private mutating func cancelRetry() {
        failedResumeRetries = 0
        retryAt = nil
        retryPaused = false
    }

    private mutating func take(_ trigger: ResumeTrigger) {
        resumeTrigger = trigger
        state = .owned
    }

    /// An interruption began: another session took the audio. (The
    /// `appWasSuspended` reason is not posted since iOS 16, below the
    /// deployment target, so every interruption yields.)
    ///
    /// `mac`: the active Mac's play state when it takes playback commands
    /// (nil: it does not, or nothing is known). Returns `pause` — to send to
    /// that Mac — when it reports playing, so the user misses nothing while
    /// the other app plays; the receiver remembers it paused it. A Mac
    /// already paused on an earlier yield stays remembered (a play still
    /// pending for it waits for the next resume).
    @discardableResult
    public mutating func interruptionBegan(mac: MacPlayback? = nil) -> MediaCommand? {
        state = .yielded
        otherAudioQuietSince = nil
        cancelRetry()
        if macPause != nil {
            macPause?.playPending = false
            macPause?.playDeadline = nil
            return nil
        }
        guard let mac, mac.isPlaying else { return nil }
        macPause = MacPause(id: mac.id)
        return .pause
    }

    /// An interruption ended; returns whether to restart playback now. Only
    /// `.shouldResume` resumes: without it the other app keeps the audio
    /// (or just stopped without inviting others back), and taking the
    /// session would pause it.
    /// It is also a wake-up point: a retry series paused for lack of
    /// background time continues (the resume below is its next attempt).
    public mutating func interruptionEnded(shouldResume: Bool) -> Bool {
        guard shouldResume else { return false }
        retryPaused = false
        take(.system)
        return true
    }

    /// The app became active; returns whether playback may be (re)started.
    /// While yielded it resumes only when no other app is playing — the user
    /// opened the receiver, and nothing would be paused by it.
    /// `callInProgress`: a phone / FaceTime / CallKit call is up (it owns the
    /// audio even when `isOtherAudioPlaying` does not say so) — stay yielded.
    public mutating func appBecameActive(otherAudioPlaying: Bool, callInProgress: Bool = false) -> Bool {
        guard state == .yielded else { return true }
        guard !otherAudioPlaying, !callInProgress else { return false }
        take(.automatic)
        return true
    }

    /// The system's secondary-audio hint ended (another app's primary
    /// audio stopped). iOS posts it only to a foreground app with an active
    /// session, so it may never arrive while yielded; when it does and the
    /// app is active with nothing else playing, take the audio back now.
    /// Returns whether to restart playback.
    /// Never during a call (`callInProgress`).
    public mutating func otherAudioHintEnded(
        appActive: Bool, otherAudioPlaying: Bool, callInProgress: Bool = false
    ) -> Bool {
        guard state == .yielded, appActive, !otherAudioPlaying, !callInProgress else { return false }
        take(.automatic)
        return true
    }

    /// Periodic re-check while the app is in the foreground (`now`: a
    /// monotonic clock in seconds). While yielded it takes the audio back
    /// once no other app has played for `foregroundQuietPeriod` — a PiP
    /// video or another player that stopped after the app became active.
    /// Returns whether to restart playback. In the background nothing
    /// changes here: the lock screen's Play resumes. A call in progress
    /// (`callInProgress`) counts as other audio: the quiet period restarts
    /// only once it has ended, so a ringing or held call is never overridden.
    public mutating func foregroundCheck(
        now: TimeInterval, appActive: Bool, otherAudioPlaying: Bool, callInProgress: Bool = false
    ) -> Bool {
        guard state == .yielded, appActive, !otherAudioPlaying, !callInProgress else {
            otherAudioQuietSince = nil
            return false
        }
        guard let since = otherAudioQuietSince else {
            otherAudioQuietSince = now
            return false
        }
        guard now - since >= Self.foregroundQuietPeriod else { return false }
        take(.automatic)
        return true
    }

    /// The user explicitly asked for local playback (the in-app Resume, or
    /// armed the microphone from the app): take the audio back. Returns
    /// whether it was yielded (whether playback has to restart).
    @discardableResult
    public mutating func userRequestedPlayback() -> Bool {
        guard state == .yielded else { return false }
        cancelRetry()
        take(.user)
        return true
    }

    /// The play state the lock screen, Control Center and AirPods should
    /// see for the receiver: the Mac's (`macIsPlaying`) while owned, paused
    /// while yielded (`yielded`: `showsYielded`, which the publisher gets —
    /// also while a resume is unconfirmed), so the first tap there is Play
    /// and resumes locally (`media(.play)` / `media(.togglePlayPause)`)
    /// instead of sending Pause to a Mac the phone is not playing.
    public static func isPlayingForNowPlaying(macIsPlaying: Bool, yielded: Bool) -> Bool {
        !yielded && macIsPlaying
    }

    /// A playback command from the app, the lock screen, Control Center or
    /// AirPods. While owned it goes to the Mac unchanged. While yielded,
    /// play / toggle are the user asking to hear the Mac again: resume
    /// locally; `play` still goes to the Mac (idempotent). A toggle is
    /// consumed while the Mac plays or its state is unknown — forwarding it
    /// would pause a Mac that never stopped — and becomes `play` when the
    /// Mac reports it is paused (`macIsPlaying` false), so one tap both
    /// resumes here and starts the Mac. Pause, next and previous change
    /// nothing locally. Any command while yielded ends a background retry
    /// series (the user is now in charge).
    ///
    /// When the receiver paused the Mac on yield, play / toggle while
    /// yielded forward nothing: the Mac is played once the resume has
    /// started the engine (`macPlaybackObserved`), so it plays exactly once
    /// and only if the phone plays again. Otherwise a play, pause or toggle
    /// that goes to the Mac hands it back to the user: it is not played
    /// again on resume.
    public mutating func media(_ command: MediaCommand, macIsPlaying: Bool? = nil) -> MediaDecision {
        guard state == .yielded else {
            if command.changesPlayState { macPause = nil }
            return MediaDecision(resumeLocally: false, forward: command)
        }
        // The user acted: any background retry series ends.
        cancelRetry()
        if macPause != nil, command == .play || command == .togglePlayPause {
            take(.user)
            return MediaDecision(resumeLocally: true, forward: nil)
        }
        if command.changesPlayState { macPause = nil }
        switch command {
        case .play:
            take(.user)
            return MediaDecision(resumeLocally: true, forward: .play)
        case .togglePlayPause:
            take(.user)
            return MediaDecision(resumeLocally: true, forward: macIsPlaying == false ? .play : nil)
        case .pause, .nextTrack, .previousTrack:
            return MediaDecision(resumeLocally: false, forward: command)
        }
    }
}

extension MediaCommand {
    /// Play, pause or toggle (not next / previous).
    fileprivate var changesPlayState: Bool {
        switch self {
        case .play, .pause, .togglePlayPause: true
        case .nextTrack, .previousTrack: false
        }
    }
}
