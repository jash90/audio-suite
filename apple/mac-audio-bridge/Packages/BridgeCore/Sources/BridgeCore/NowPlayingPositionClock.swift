import Foundation

/// Where the Mac's track is now, for a Now Playing republish that happens
/// later than the track info arrived (a yield / resume flips only the
/// play state shown, not the track).
///
/// The track's `elapsed` is the position when the info arrived. The clock
/// keeps that moment as its anchor while the same track is republished and
/// moves the anchor only when the track info changes. Pure value type with
/// an injected clock (`now`, seconds), so it is unit-testable.
public struct NowPlayingPositionClock: Sendable, Equatable {
    public private(set) var track: NowPlayingInfo?
    /// When `track` arrived.
    public private(set) var anchor: TimeInterval = 0

    public init() {}

    /// Records the track about to be published at `now`: a different track
    /// (or a new update of it) moves the anchor; the same one keeps it.
    public mutating func observe(_ track: NowPlayingInfo?, now: TimeInterval) {
        guard track != self.track else { return }
        self.track = track
        anchor = now
    }

    /// The position to publish at `now`; nil when there is no track or it
    /// reports no position.
    public func position(now: TimeInterval) -> TimeInterval? {
        guard let track, let elapsed = track.elapsed else { return nil }
        return Self.position(
            elapsed: elapsed, isPlaying: track.isPlaying, duration: track.duration,
            sinceTrack: now - anchor)
    }

    /// `elapsed` advanced by the time since it was reported while the Mac
    /// plays (a paused Mac stays put), clamped to `0...duration`. A negative
    /// `sinceTrack` (the clock went back) counts as none.
    public static func position(
        elapsed: TimeInterval, isPlaying: Bool, duration: TimeInterval?, sinceTrack: TimeInterval
    ) -> TimeInterval {
        var position = elapsed + (isPlaying ? max(0, sinceTrack) : 0)
        if let duration { position = min(position, duration) }
        return max(0, position)
    }
}
