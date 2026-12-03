import AVFoundation
import BridgeCore
import Foundation

/// What `AudioOutput` plays: the realtime render block plus the playout
/// state around it (jitter buffer, playout reader, fade). `AudioOutput` and
/// `PlaybackController` own the session, the `AVAudioEngine`, the
/// interruption, route and audio focus handling and the watchdog.
///
/// The app's engine is `RustPlaybackEngine` (SuiteCore, see
/// docs/rust-engine.md). The protocol keeps `AudioOutput` and
/// `PlaybackController` free of SuiteCore types: SuiteCore is imported in
/// one file only, because it shares type names with BridgeCore.
///
/// Conforming types are not actor-isolated: `makeRenderBlock` must return a
/// block that carries no actor isolation, because CoreAudio calls it on the
/// render thread. The other members are called from the main actor.
protocol PlaybackEngine: AnyObject, Sendable {
    /// The `AVAudioSourceNode` render block (48 kHz stereo Float32,
    /// deinterleaved). It touches preallocated state only.
    func makeRenderBlock() -> AVAudioSourceNodeRenderBlock

    /// A fresh run, called while the audio engine is stopped (so the render
    /// thread is not running): drops buffered audio, re-arms the reader
    /// and clears the fade-out.
    func restart()

    /// Ramps the output to silence within 10 ms and keeps it there until
    /// `restart` (before a rebuild).
    func beginFadeOut()

    /// Render callbacks served since creation (the watchdog's input).
    var renderCallCount: Int { get }

    /// Fraction (in frames, 0..<1) of the playout frame being rendered.
    var partiallyPlayedFrames: Double { get }

    /// Jitter-buffer counters (the watchdog reads `received` / `played`).
    var jitterStats: JitterBufferStats { get }

    /// Concealment counters of the playout reader.
    var concealmentStats: ConcealmentStats { get }

    /// Codec and frame size of the stream being played (nil before the
    /// first frame).
    var playoutStream: PlayoutStream? { get }

    /// The session's `ioBufferDuration` and `outputLatency`, for the
    /// engine's latency readout (the stats loop calls it).
    func setOutputLatency(ioBuffer: TimeInterval, output: TimeInterval)

    /// Runs `body` with every stats read inside it (`jitterStats`,
    /// `concealmentStats`, `playoutStream`) served from one snapshot, where
    /// a read is a full, locking call. A snapshot taken at most `maxAge` ago
    /// may be reused.
    func withStatsSnapshot<T>(maxAge: Duration, _ body: () throws -> T) rethrows -> T
}
