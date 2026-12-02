import Foundation

/// The user's microphone choice, as the toggle shows it and as in-flight arm
/// attempts must honour it.
///
/// While a re-arm is pending (the arm was refused because another app holds
/// the audio, or a resume dropped the capture) the microphone is "armed,
/// waiting for the audio": the toggle shows on, so a tap turns it off. A
/// disarm also invalidates every arm attempt still in flight (an automatic
/// re-arm that already left `AudioFocusPolicy.takeCaptureRearm`), so the
/// capture never starts by itself after the user said off.
///
/// Pure value type so the rules are unit-testable; `MicrophoneModel` applies
/// the answers.
public struct MicArmIntent: Sendable, Equatable {
    /// Identifies one arm attempt (`beginArm`).
    public struct Attempt: Sendable, Equatable {
        fileprivate let generation: Int
    }

    private var generation = 0

    public init() {}

    /// What the toggle shows. On while capture is armed, starting, or waiting
    /// for the audio to return (a pending re-arm); off otherwise, including
    /// a failure that does not re-arm (permission denied, start failed).
    public static func toggleIsOn(armed: Bool, arming: Bool, rearmPending: Bool) -> Bool {
        armed || arming || rearmPending
    }

    /// An arm attempt starts (the toggle, launch, a foreground return or a
    /// re-arm). The token says whether a disarm happened since.
    public mutating func beginArm() -> Attempt {
        Attempt(generation: generation)
    }

    /// The user (or any caller) turned the microphone off: every attempt
    /// begun before is stale.
    public mutating func disarm() {
        generation += 1
    }

    /// Whether `attempt` may still change state (no disarm since it began).
    public func isCurrent(_ attempt: Attempt) -> Bool {
        attempt.generation == generation
    }
}
