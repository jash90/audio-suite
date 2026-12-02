import Foundation

/// Finite background time from the system: on iOS
/// `UIApplication.beginBackgroundTask` / `endBackgroundTask`. Injected so
/// `BackgroundTimeHolder` is testable without UIKit.
@MainActor
public protocol BackgroundTimeProviding: AnyObject {
    /// Asks for background time; returns the task's identifier, or nil when
    /// none was granted. `expiration` runs on the main actor when the time
    /// is about to run out; the task must then be ended.
    func beginBackgroundTime(name: String, expiration: @escaping @MainActor @Sendable () -> Void) -> Int?
    /// Ends a task `beginBackgroundTime` returned.
    func endBackgroundTime(_ identifier: Int)
}

/// Holds at most one background task while it is wanted (`hold(true)`) and
/// ends it exactly once: when it is no longer wanted (`hold(false)`), or
/// when the system says the time is running out (then `onExpired` is
/// called, after the task has ended). An expiry of a task that was already
/// ended is ignored. A task the system did not grant is not retried until
/// the next `hold(true)` after a `hold(false)`.
@MainActor
public final class BackgroundTimeHolder {
    private let provider: any BackgroundTimeProviding
    private let name: String
    /// The task being held.
    private var current: Int?
    /// Tells an expiry of the current task from a stale one.
    private var generation = 0

    /// Called after the held task expired and was ended.
    public var onExpired: (() -> Void)?

    /// Whether a task is held now.
    public var isHolding: Bool { current != nil }

    public init(provider: any BackgroundTimeProviding, name: String) {
        self.provider = provider
        self.name = name
    }

    /// Begins a task when `wanted` and none is held; ends the held one when
    /// not `wanted`.
    public func hold(_ wanted: Bool) {
        if wanted {
            guard current == nil else { return }
            generation += 1
            let expected = generation
            current = provider.beginBackgroundTime(name: name) { [weak self] in
                self?.expire(generation: expected)
            }
        } else if let identifier = current {
            current = nil
            generation += 1
            provider.endBackgroundTime(identifier)
        }
    }

    private func expire(generation expected: Int) {
        guard expected == generation, let identifier = current else { return }
        current = nil
        generation += 1
        provider.endBackgroundTime(identifier)
        onExpired?()
    }
}
