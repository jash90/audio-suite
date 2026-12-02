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
///   screen, in Control Center or on AirPods);
/// - the app came to the foreground while no other app is playing.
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

    public private(set) var state: State = .owned

    public init() {}

    /// Whether automatic recovery (watchdog, route / configuration change,
    /// media-services reset, a capture rebuild) may start the engine, which
    /// activates the session.
    public var allowsAutomaticStart: Bool { state == .owned }

    /// An interruption began. `appWasSuspended` marks the late notification
    /// iOS posts about the app having been suspended: it does not mean that
    /// another app took the audio now (it can arrive right after the app was
    /// resumed in the foreground), so it does not yield.
    public mutating func interruptionBegan(appWasSuspended: Bool) {
        guard !appWasSuspended else { return }
        state = .yielded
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
    public mutating func appBecameActive(otherAudioPlaying: Bool) -> Bool {
        guard state == .yielded else { return true }
        guard !otherAudioPlaying else { return false }
        state = .owned
        return true
    }

    /// The user explicitly asked for local playback (e.g. armed the
    /// microphone from the app): take the audio back.
    public mutating func userRequestedPlayback() {
        state = .owned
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
