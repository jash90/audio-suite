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
/// While yielded, the lock screen shows the receiver as paused
/// (`isPlayingForNowPlaying(macIsPlaying:yielded:)`), so the first tap there is Play, which resumes
/// here.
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

    public private(set) var state: State = .owned {
        didSet {
            guard state != oldValue else { return }
            otherAudioQuietSince = nil
            // Every yielded → owned move takes the audio back; it counts only
            // once the engine has started (`startSucceeded` / `startFailed`).
            resumeUnconfirmed = state == .owned
        }
    }
    /// The policy took the audio back (yielded → owned) and the engine start
    /// that should follow has not succeeded yet.
    public private(set) var resumeUnconfirmed = false
    /// While yielded and in the foreground: since when no other app plays.
    private var otherAudioQuietSince: TimeInterval?

    /// How long no other app must play, while the receiver is yielded and in
    /// the foreground, before it takes the audio back on its own: 2 s, so a
    /// video's brief gap (buffering, the switch to the next item) does not
    /// pause it.
    public static let foregroundQuietPeriod: TimeInterval = 2

    public init() {}

    /// Whether automatic recovery (watchdog, route / configuration change,
    /// media-services reset, a capture rebuild) may start the engine, which
    /// activates the session.
    public var allowsAutomaticStart: Bool { state == .owned }

    /// What the UI and the lock screen should show: yielded, also while a
    /// resume is still unconfirmed — so a resume that fails does not flash
    /// Resume away and the lock screen to playing for a moment.
    public var showsYielded: Bool { state == .yielded || resumeUnconfirmed }

    /// The engine started: a pending resume is confirmed.
    public mutating func startSucceeded() {
        resumeUnconfirmed = false
    }

    /// The engine start failed. After a resume (unconfirmed) the receiver
    /// goes back to yielded — the other app still holds the audio, e.g.
    /// `setActive(true)` was refused — so the Resume control and a paused
    /// lock screen come back, and the polling re-check needs a whole new
    /// `foregroundQuietPeriod` before it tries again (no retry burst).
    /// Returns whether it reverted to yielded. A failed start while the
    /// audio was already confirmed as owned changes nothing (the watchdog
    /// retries it).
    @discardableResult
    public mutating func startFailed() -> Bool {
        guard resumeUnconfirmed else { return false }
        state = .yielded
        return true
    }

    /// An interruption began: another session took the audio. (The
    /// `appWasSuspended` reason is not posted since iOS 16, below the
    /// deployment target, so every interruption yields.)
    public mutating func interruptionBegan() {
        state = .yielded
        otherAudioQuietSince = nil
    }

    /// An interruption ended; returns whether to restart playback now. Only
    /// `.shouldResume` resumes: without it the other app keeps the audio
    /// (or just stopped without inviting others back), and taking the
    /// session would pause it.
    public mutating func interruptionEnded(shouldResume: Bool) -> Bool {
        guard shouldResume else { return false }
        state = .owned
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
        state = .owned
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
        state = .owned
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
        state = .owned
        return true
    }

    /// The user explicitly asked for local playback (the in-app Resume, or
    /// armed the microphone from the app): take the audio back. Returns
    /// whether it was yielded (whether playback has to restart).
    @discardableResult
    public mutating func userRequestedPlayback() -> Bool {
        guard state == .yielded else { return false }
        state = .owned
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
    /// locally; `play` still goes to the Mac (idempotent), a toggle is
    /// consumed — forwarding it would pause a Mac that never stopped. Pause,
    /// next and previous change nothing locally.
    public mutating func media(_ command: MediaCommand) -> MediaDecision {
        guard state == .yielded else {
            return MediaDecision(resumeLocally: false, forward: command)
        }
        switch command {
        case .play:
            state = .owned
            return MediaDecision(resumeLocally: true, forward: .play)
        case .togglePlayPause:
            state = .owned
            return MediaDecision(resumeLocally: true, forward: nil)
        case .pause, .nextTrack, .previousTrack:
            return MediaDecision(resumeLocally: false, forward: command)
        }
    }
}
