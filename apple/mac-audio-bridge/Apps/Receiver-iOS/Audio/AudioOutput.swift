import AVFoundation
import BridgeCore
import Foundation

/// Plays a `PlaybackEngine` through an `AVAudioSourceNode` (48 kHz stereo,
/// deinterleaved Float32 render format). The engine supplies the render
/// block and the playout state (the Swift engine: the jitter buffer read
/// through a `PCMFrameReader`, with smooth concealment — fades and
/// crossfades, never a hard step); this class owns the session and the
/// `AVAudioEngine` for every engine.
///
/// Lifecycle is driven by `PlaybackController`: `start()` is idempotent in
/// effect and safe to call again whenever the engine may have stopped (it
/// always stops, re-wires against the current hardware format and starts),
/// and `rebuildEngine()` replaces every AV object after a media-services
/// reset. Main-actor confined; only the render block runs elsewhere.
///
/// Capture ("Talk through iPhone"): with `captureEnabled` the session is
/// `.playAndRecord` with `.allowBluetoothA2DP` (no HFP option, so AirPods
/// stay on high-quality A2DP output and the iPhone's built-in mic records)
/// and `.defaultToSpeaker` (without headphones the speaker, not the
/// earpiece, plays). The input node feeds an `AVAudioSinkNode` whose
/// realtime block writes into `MicCaptureContext`. Voice processing (echo
/// cancellation against our own playback, which runs in the same engine)
/// is on only while the output is the iPhone's speaker or earpiece; with
/// headphones there is no echo to cancel and the plain path keeps full
/// quality. Switching any of this needs a stopped engine, so the
/// controller fades out, rebuilds and starts again.
@MainActor
final class AudioOutput {
    enum StartError: Error, LocalizedError {
        case noOutputHardware
        case noInputHardware

        var errorDescription: String? {
            switch self {
            case .noOutputHardware: "The audio session reports no output hardware format"
            case .noInputHardware: "The audio session reports no microphone input"
            }
        }
    }

    /// What a successful `start()` ended up with, for logging and stats.
    struct StartReport: Sendable {
        var sessionSampleRate: Double
        var ioBufferDuration: TimeInterval
        var outputLatency: TimeInterval
        var hardwareSampleRate: Double
        var hardwareChannels: UInt32
        /// True when the source node feeds the output node directly (hardware
        /// at 48 kHz stereo: no mixer, no sample-rate converter).
        var direct: Bool
        /// Capture ran too: input rate and voice processing.
        var captureSampleRate: Double?
        var voiceProcessing: Bool
    }

    private let playbackEngine: any PlaybackEngine
    private var engine = AVAudioEngine()
    private var sourceNode: AVAudioSourceNode?
    private var sinkNode: AVAudioSinkNode?
    /// Capture state for the mic sender (ring + realtime converter).
    let captureContext = MicCaptureContext()
    /// The next `start()` records too (takes effect after `rebuildEngine`).
    private(set) var captureEnabled = false
    /// Voice processing is on in the running engine.
    private(set) var voiceProcessingActive = false
    /// Successful `setActive(true)` calls so far: a caller compares it
    /// before and after a start to know whether that start activated the
    /// session (and so may have interrupted another app).
    private(set) var sessionActivations = 0

    /// The render format: the stream's native 48 kHz stereo, deinterleaved.
    private let renderFormat = AVAudioFormat(
        commonFormat: .pcmFormatFloat32,
        sampleRate: AudioFormat.sampleRate,
        channels: AVAudioChannelCount(AudioFormat.channelCount),
        interleaved: false)!

    init(playbackEngine: any PlaybackEngine) {
        self.playbackEngine = playbackEngine
    }

    /// Fraction (in frames, 0..<1) of the playout frame currently being
    /// rendered — the "partially played frame" part of the latency readout.
    var partiallyPlayedFrames: Double {
        playbackEngine.partiallyPlayedFrames
    }

    /// Whether the engine's IO is running (false after an interruption, a
    /// configuration change or a failed start).
    var isRunning: Bool { engine.isRunning }

    /// Render callbacks since launch (relaxed atomic written by the render
    /// thread).
    var renderCallCount: Int {
        playbackEngine.renderCallCount
    }

    /// Jitter-buffer counters of the engine (the watchdog's input).
    var jitterStats: JitterBufferStats {
        playbackEngine.jitterStats
    }

    /// See `PlaybackEngine.withStatsSnapshot`.
    func withStatsSnapshot<T>(maxAge: Duration = .zero, _ body: () throws -> T) rethrows -> T {
        try playbackEngine.withStatsSnapshot(maxAge: maxAge, body)
    }

    /// The engine whose configuration-change notifications matter; compared
    /// by identity to ignore stale notifications after a rebuild.
    var engineIdentifier: ObjectIdentifier { ObjectIdentifier(engine) }

    /// Sets the playback category and the low-latency preferences, then
    /// activates the session. Safe to call repeatedly: the category is only
    /// set when it differs (setting it triggers a route change).
    func activateSession() throws {
        let session = AVAudioSession.sharedInstance()
        if captureEnabled {
            let options: AVAudioSession.CategoryOptions = [.allowBluetoothA2DP, .defaultToSpeaker]
            if session.category != .playAndRecord || session.mode != .default || session.categoryOptions != options {
                try session.setCategory(.playAndRecord, mode: .default, options: options)
            }
        } else if session.category != .playback || session.mode != .default
            || !session.categoryOptions.isEmpty
        {
            try session.setCategory(.playback, mode: .default, options: [])
        }
        // 48 kHz is the stream's rate: when the hardware honours it the whole
        // path runs without a sample-rate converter.
        try session.setPreferredSampleRate(AudioFormat.sampleRate)
        // 5 ms IO buffer (0.005 s). Bluetooth routes may grant more.
        try session.setPreferredIOBufferDuration(0.005)
        try session.setActive(true)
        sessionActivations += 1
    }

    /// (Re)starts playback: activates the session, stops the engine, wires
    /// the source node against the current hardware format, drops stale
    /// buffered audio and starts the engine. The render thread is stopped
    /// while the jitter buffer and the reader are reset, so that is
    /// race-free.
    @discardableResult
    func start() throws -> StartReport {
        try activateSession()
        engine.stop()

        // Capture first: voice processing changes the IO formats, which the
        // playback wiring below reads.
        var captureRate: Double?
        if captureEnabled {
            captureRate = try wireCapture()
        } else {
            voiceProcessingActive = false
        }

        let node: AVAudioSourceNode
        if let sourceNode {
            node = sourceNode
            engine.disconnectNodeOutput(node)
        } else {
            node = AVAudioSourceNode(
                format: renderFormat,
                renderBlock: playbackEngine.makeRenderBlock())
            engine.attach(node)
            sourceNode = node
        }

        // The output node's output side is the hardware format. At 48 kHz
        // stereo, feed it directly: no mixer stage and no converter. Any other
        // hardware format goes through the main mixer, which converts.
        let hardware = engine.outputNode.outputFormat(forBus: 0)
        guard hardware.sampleRate > 0, hardware.channelCount > 0,
            let hardwareFormat = AVAudioFormat(
                standardFormatWithSampleRate: hardware.sampleRate,
                channels: hardware.channelCount)
        else { throw StartError.noOutputHardware }
        let direct = hardware.sampleRate == AudioFormat.sampleRate
            && hardware.channelCount == AVAudioChannelCount(AudioFormat.channelCount)
        if direct {
            engine.connect(node, to: engine.outputNode, format: renderFormat)
        } else {
            engine.connect(node, to: engine.mainMixerNode, format: renderFormat)
            engine.connect(engine.mainMixerNode, to: engine.outputNode, format: hardwareFormat)
        }

        // Fresh run: anything buffered while the engine was down is stale.
        playbackEngine.restart()
        captureContext.ring.reset()

        engine.prepare()
        try engine.start()

        let session = AVAudioSession.sharedInstance()
        return StartReport(
            sessionSampleRate: session.sampleRate,
            ioBufferDuration: session.ioBufferDuration,
            outputLatency: session.outputLatency,
            hardwareSampleRate: hardware.sampleRate,
            hardwareChannels: hardware.channelCount,
            direct: direct,
            captureSampleRate: captureRate,
            voiceProcessing: voiceProcessingActive)
    }

    /// Input node → sink node, voice processing per route. Returns the
    /// input sample rate.
    private func wireCapture() throws -> Double {
        let input = engine.inputNode
        let wantVoiceProcessing = Self.outputIsBuiltIn()
        if input.isVoiceProcessingEnabled != wantVoiceProcessing {
            try input.setVoiceProcessingEnabled(wantVoiceProcessing)
        }
        if wantVoiceProcessing {
            // Our playback is the far end it cancels; do not duck other apps.
            input.voiceProcessingOtherAudioDuckingConfiguration = AVAudioVoiceProcessingOtherAudioDuckingConfiguration(
                enableAdvancedDucking: false, duckingLevel: .min)
        }
        voiceProcessingActive = wantVoiceProcessing
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { throw StartError.noInputHardware }
        captureContext.configure(inputRate: format.sampleRate)
        let sink: AVAudioSinkNode
        if let sinkNode {
            sink = sinkNode
            engine.disconnectNodeInput(sink)
        } else {
            sink = AVAudioSinkNode(receiverBlock: Self.makeSinkBlock(context: captureContext))
            engine.attach(sink)
            sinkNode = sink
        }
        engine.connect(input, to: sink, format: format)
        return format.sampleRate
    }

    /// Whether the current output is the phone itself (speaker or
    /// earpiece): the case that needs echo cancellation.
    static func outputIsBuiltIn() -> Bool {
        let outputs = AVAudioSession.sharedInstance().currentRoute.outputs
        guard !outputs.isEmpty else { return true }
        return outputs.allSatisfy { $0.portType == .builtInSpeaker || $0.portType == .builtInReceiver }
    }

    /// Records from the next `start()` on (after `rebuildEngine`).
    func setCaptureEnabled(_ enabled: Bool) {
        captureEnabled = enabled
    }

    /// The route changed so that voice processing should flip.
    var needsVoiceProcessingChange: Bool {
        captureEnabled && voiceProcessingActive != Self.outputIsBuiltIn()
    }

    /// Ramps the output to silence within 10 ms (before a rebuild).
    func beginFadeOut() {
        playbackEngine.beginFadeOut()
    }

    /// Discards the engine and its node and creates fresh ones — required
    /// after a media-services reset, which invalidates every AV object. The
    /// render context (our own state) survives.
    func rebuildEngine() {
        engine.stop()
        if let sourceNode {
            engine.detach(sourceNode)
        }
        if let sinkNode {
            engine.detach(sinkNode)
        }
        sourceNode = nil
        sinkNode = nil
        voiceProcessingActive = false
        engine = AVAudioEngine()
    }

    func stop() {
        engine.stop()
    }

    /// Concealment counters of the playout reader (relaxed snapshot).
    var concealmentStats: ConcealmentStats {
        playbackEngine.concealmentStats
    }

    /// Codec and frame size of the stream being played (nil before the
    /// first frame).
    var playoutStream: PlayoutStream? {
        playbackEngine.playoutStream
    }

    // MARK: - Realtime callback

    /// The capture sink's block, built nonisolated (it runs on the render
    /// thread): only the preallocated capture context is touched.
    nonisolated private static func makeSinkBlock(context: MicCaptureContext) -> AVAudioSinkNodeReceiverBlock {
        { _, frameCount, audioBufferList in
            context.capture(audioBufferList, frameCount: Int(frameCount))
            return noErr
        }
    }
}
