import AVFoundation
import BridgeCore
import Foundation
import Synchronization

/// What `AudioOutput` plays: the realtime render block plus the playout
/// state around it (jitter buffer, playout reader, fade). `AudioOutput` and
/// `PlaybackController` own the session, the `AVAudioEngine`, the
/// interruption and route handling and the watchdog for every engine.
///
/// - `SwiftPlaybackEngine`: `UDPReceiver` → `JitterBuffer` → `PCMFrameReader`
///   (BridgeCore). The only engine of release builds.
/// - `RustPlaybackEngine` (Debug builds of the `ReceiverRust` target only):
///   SuiteCore's `Receiver` owns the UDP socket and the jitter buffer, and
///   the render block calls `suite_ffi_render`.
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

    /// The session's `ioBufferDuration` and `outputLatency`, for engines
    /// whose latency readout needs them (the stats loop calls it).
    func setOutputLatency(ioBuffer: TimeInterval, output: TimeInterval)

    /// Runs `body` with every stats read inside it (`jitterStats`,
    /// `concealmentStats`, `playoutStream`) served from one snapshot, for
    /// engines where a read is a full, locking call. A snapshot taken at
    /// most `maxAge` ago may be reused. The default reads live: the Swift
    /// engine's readings are relaxed atomics.
    func withStatsSnapshot<T>(maxAge: Duration, _ body: () throws -> T) rethrows -> T
}

extension PlaybackEngine {
    func withStatsSnapshot<T>(maxAge: Duration, _ body: () throws -> T) rethrows -> T {
        try body()
    }
}

/// Which engine plays. The Rust engine exists only in Debug builds of the
/// `ReceiverRust` target (compilation condition `SUITECORE`); everywhere
/// else, including every release build, the answer is `.swift`.
enum PlaybackEngineKind: String, Sendable {
    case swift
    case rust

    /// UserDefaults key of the debug toggle. Also settable as a launch
    /// argument: `-debugRustPlaybackEngine YES`.
    static let userDefaultsKey = "debugRustPlaybackEngine"

    /// Whether this build can play through the Rust engine at all.
    static var rustAvailable: Bool {
        #if SUITECORE && DEBUG
        true
        #else
        false
        #endif
    }

    /// The engine requested for this launch (read once, at model creation;
    /// a change applies on the next launch).
    static var requested: PlaybackEngineKind {
        guard rustAvailable else { return .swift }
        return UserDefaults.standard.bool(forKey: userDefaultsKey) ? .rust : .swift
    }
}

/// The Swift engine: the jitter buffer `UDPReceiver` fills, read through a
/// `PCMFrameReader`. The render block only touches preallocated state — no
/// allocation, no Swift concurrency; the jitter buffer's short unfair lock
/// is the only synchronization it meets, plus relaxed atomics.
final class SwiftPlaybackEngine: PlaybackEngine, @unchecked Sendable {
    private let jitterBuffer: JitterBuffer
    private let context: RenderContext

    init(jitterBuffer: JitterBuffer) {
        self.jitterBuffer = jitterBuffer
        context = RenderContext(
            frameReader: PCMFrameReader(source: Self.makeFrameSource(jitterBuffer: jitterBuffer)))
    }

    func makeRenderBlock() -> AVAudioSourceNodeRenderBlock {
        let context = context
        return { _, _, frameCount, audioBufferList in
            context.render(into: audioBufferList, frameCount: Int(frameCount))
            return noErr
        }
    }

    func restart() {
        jitterBuffer.reset()
        context.restart()
    }

    func beginFadeOut() {
        context.fadeOut.store(true, ordering: .relaxed)
    }

    var renderCallCount: Int { context.renderCalls.load(ordering: .relaxed) }

    var partiallyPlayedFrames: Double { context.frameReader.partiallyPlayedFrames }

    var jitterStats: JitterBufferStats { jitterBuffer.stats }

    var concealmentStats: ConcealmentStats { context.frameReader.stats }

    var playoutStream: PlayoutStream? { context.frameReader.stream }

    /// The Swift readout reads the session directly.
    func setOutputLatency(ioBuffer: TimeInterval, output: TimeInterval) {}

    /// The reader's playout source: runs on the render thread and only
    /// calls the jitter buffer's realtime pop, which copies the payload into
    /// the reader's preallocated buffers (no `Data` reaches the render
    /// thread, so none is freed there).
    private static func makeFrameSource(jitterBuffer: JitterBuffer) -> PCMFrameReader.Source {
        { payload, skippedPayload in
            jitterBuffer.pop(payload: payload, skippedPayload: skippedPayload)
        }
    }
}

/// Realtime state captured by the Swift engine's render block: the playout
/// reader, a preallocated interleaved scratch frame and the render-call
/// counter.
private final class RenderContext: @unchecked Sendable {
    let frameReader: PCMFrameReader
    /// Render callbacks served; read by the watchdog and the stats.
    let renderCalls = Atomic<Int>(0)
    /// Set before a rebuild: the output ramps to silence (10 ms) and stays
    /// there; cleared by `restart`.
    let fadeOut = Atomic<Bool>(false)
    private var outputGain: Float = 1
    private static let fadeStep: Float = 1 / 480
    private let scratch: UnsafeMutablePointer<Float>
    private static let scratchSamples = 8_192

    init(frameReader: PCMFrameReader) {
        self.frameReader = frameReader
        self.scratch = UnsafeMutablePointer<Float>.allocate(capacity: Self.scratchSamples)
        self.scratch.initialize(repeating: 0, count: Self.scratchSamples)
    }

    deinit {
        scratch.deallocate()
    }

    /// Called from the render thread. Fills `list` with audio or silence; the
    /// reader's concealment and buffering rules produce the silence cases.
    func render(into list: UnsafeMutablePointer<AudioBufferList>, frameCount: Int) {
        renderCalls.add(1, ordering: .relaxed)

        // Index the variable-length list in place via its dedicated pointer view —
        // copying the struct out would leave only one AudioBuffer of storage.
        let buffers = UnsafeMutableAudioBufferListPointer(list)

        // Default to silence; decoded samples overwrite the prefix below.
        for buffer in buffers {
            if let data = buffer.mData {
                memset(data, 0, Int(buffer.mDataByteSize))
            }
        }

        // The reader serves any request size (render quanta are not
        // necessarily a multiple of one 5 ms frame) and never runs dry.
        let samplesNeeded = min(frameCount * AudioFormat.channelCount, Self.scratchSamples)
        frameReader.read(into: scratch, sampleCount: samplesNeeded)
        let frames = samplesNeeded / AudioFormat.channelCount
        if fadeOut.load(ordering: .relaxed) || outputGain < 1 {
            let goal: Float = fadeOut.load(ordering: .relaxed) ? 0 : 1
            var gain = outputGain
            for frame in 0..<frames {
                gain = goal < gain ? max(goal, gain - Self.fadeStep) : min(goal, gain + Self.fadeStep)
                for channel in 0..<AudioFormat.channelCount {
                    scratch[frame * AudioFormat.channelCount + channel] *= gain
                }
            }
            outputGain = gain
        }

        if buffers.count == 2 {
            // Deinterleaved: one mono buffer per channel.
            for channel in 0..<2 {
                guard let data = buffers[channel].mData else { continue }
                let destination = data.assumingMemoryBound(to: Float.self)
                for frame in 0..<frames {
                    destination[frame] = scratch[frame * 2 + channel]
                }
            }
        } else if buffers.count == 1, let data = buffers[0].mData {
            // Interleaved fallback.
            let destination = data.assumingMemoryBound(to: Float.self)
            for i in 0..<samplesNeeded {
                destination[i] = scratch[i]
            }
        }
    }

    /// Re-arms the reader for a fresh run (before the engine starts).
    func restart() {
        frameReader.reset()
        fadeOut.store(false, ordering: .relaxed)
        outputGain = 1
    }
}
