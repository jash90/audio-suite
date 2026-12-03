import BridgeCore
import Foundation

// MARK: - Sender golden (M3)
//
// The datagrams the Swift Mac sender sent for a scripted input: Swift
// `StreamFrameEncoder` + `RedundancyPacker` (BridgeCore), driven by a copy of
// the app's framing loop. `FrameConverter.emitCompleteFrames` and
// `RedundancyPackerBox.pack` lived in Apps/Sender-macOS (the Swift Sender app,
// retired in M5; see git history before its removal), which was never a
// package target, so `FramingLoop` below re-creates them line for line:
// staging buffer, whole 5 ms frames, sequence / sample time that never reset,
// `.discontinuity` + encoder reset on a run's first frame, a fresh packer per
// run, `setProfile` before every `pack`. Input is 48 kHz (the virtual device's
// rate), so AVAudioConverter is not involved.
//
// Replayed by crates/bridge-engine/tests/sender_golden.rs.

struct SenderGoldenJSON: Codable {
    var generator: String
    var sourceID: String
    var sourceTag: UInt32
    var startSequence: UInt32
    var startSampleTime: UInt64
    var steps: [SenderStepJSON]
}

struct SenderStepJSON: Codable {
    /// "run" (start a streaming run) or "push" (one drain pass).
    var op: String
    /// Sample frames (per channel) in this pass; 0 for "run".
    var frames: Int
    /// The pass is all zeros (the generator does not advance).
    var silent: Bool
    var gain: Float
    var quality: String
    var frameSlots: Int
    var copyBitrate: Int?
    var profile: Int
    var datagrams: [String]
}

/// The test input: integer arithmetic only, so Rust can rebuild it exactly.
/// A 2-channel triangle wave (different periods) plus LCG noise, as Int16
/// values divided by 32768.
struct SenderInput {
    var lcg = LCG(state: 0x5EED_0003)
    var index: Int64 = 0

    mutating func next(frames: Int) -> [Float] {
        var out = [Float]()
        out.reserveCapacity(frames * 2)
        for _ in 0..<frames {
            for (channel, period) in [(0, Int64(109)), (1, Int64(173))] {
                let phase = (index + Int64(channel) * 31) % period
                let triangle = (phase < period / 2 ? phase : period - phase) * 24_000 / (period / 2) - 12_000
                let noise = Int64(lcg.next() % 4_001) - 2_000
                out.append(Float(Int16(triangle + noise)) / 32_768)
            }
            index += 1
        }
        return out
    }
}

/// Copy of the Swift sender's framing loop (see the header comment).
final class FramingLoop {
    private var staging: [Float] = []
    private let encoder = StreamFrameEncoder()
    private var packer = RedundancyPacker()
    private let sourceTag: UInt32
    private var nextSequence: UInt32
    private var nextSampleTime: UInt64
    private var pendingDiscontinuity = true
    private static let samplesPerFrame = AudioFormat.samplesPerFrame * AudioFormat.channelCount

    init(sourceTag: UInt32, sequence: UInt32, sampleTime: UInt64) {
        self.sourceTag = sourceTag
        nextSequence = sequence
        nextSampleTime = sampleTime
    }

    /// `FrameConverter.start` + a fresh `RedundancyPackerBox`.
    func startRun() {
        staging.removeAll(keepingCapacity: true)
        pendingDiscontinuity = true
        encoder.reset()
        packer = RedundancyPacker()
        packer.sourceTag = sourceTag
    }

    /// One drain pass: `FrameConverter.emitCompleteFrames`.
    func push(_ samples: [Float], gain: Float, encoding: StreamEncoding, profile: StreamProfile) -> [Data] {
        staging.append(contentsOf: samples)
        var out: [Data] = []
        var frameStart = 0
        while staging.count - frameStart >= Self.samplesPerFrame {
            let flags: AudioPacketFlags = pendingDiscontinuity ? [.discontinuity] : []
            staging.withUnsafeBufferPointer { buffer in
                encoder.encode(
                    buffer.baseAddress! + frameStart, gain: gain, encoding: encoding, flags: flags,
                    sequence: nextSequence, sampleTime: nextSampleTime
                ) { packet in
                    // RedundancyPackerBox.pack
                    let flushed = packer.setProfile(profile)
                    let packed = packer.pack(packet)
                    out += flushed.isEmpty ? packed : flushed + packed
                }
            }
            nextSequence = nextSequence &+ 1
            nextSampleTime &+= UInt64(AudioFormat.samplesPerFrame)
            pendingDiscontinuity = false
            frameStart += Self.samplesPerFrame
        }
        if frameStart > 0 {
            staging.removeFirst(frameStart)
        }
        return out
    }
}

func senderGolden() -> SenderGoldenJSON {
    let sourceID = "6B1D3A90-5C2E-4F7A-9E11-0D2C4B6A8F31"
    let tag = SourceTag.make(sourceID: sourceID)
    let startSequence: UInt32 = 0xFFFF_FF80  // wraps during the trace
    let startSampleTime: UInt64 = 5_000_000
    let loop = FramingLoop(sourceTag: tag, sequence: startSequence, sampleTime: startSampleTime)
    var input = SenderInput()
    var steps: [SenderStepJSON] = []
    // Callback sizes in sample frames, cycled: not multiples of 240, so
    // frames straddle passes.
    let chunkSizes = [512, 441, 960, 128, 300, 1]
    var chunk = 0

    func run() {
        loop.startRun()
        steps.append(SenderStepJSON(
            op: "run", frames: 0, silent: false, gain: 1, quality: "", frameSlots: 1, copyBitrate: nil,
            profile: 0, datagrams: []))
    }

    func push(_ passes: Int, gain: Float, encoding: StreamEncoding, profile: StreamProfile = .lan,
              silent: Bool = false) {
        for _ in 0..<passes {
            let frames = chunkSizes[chunk % chunkSizes.count]
            chunk += 1
            let samples = silent ? [Float](repeating: 0, count: frames * 2) : input.next(frames: frames)
            let datagrams = loop.push(samples, gain: gain, encoding: encoding, profile: profile)
            steps.append(SenderStepJSON(
                op: "push", frames: frames, silent: silent, gain: gain, quality: encoding.quality.rawValue,
                frameSlots: encoding.frameSlots, copyBitrate: encoding.copyBitrate, profile: Int(profile.rawValue),
                datagrams: datagrams.map(hex)))
        }
    }

    run()
    push(30, gain: 1, encoding: .lan(.opus192))
    push(12, gain: 0.5, encoding: .lan(.opus128))  // bitrate change, gain < 1
    push(10, gain: 0.5, encoding: .lan(.pcm))  // Opus -> PCM
    push(12, gain: 2.6, encoding: .lan(.opus96))  // PCM -> Opus (fresh stream), gain that clips
    push(10, gain: 1, encoding: .lan(.opus96), silent: true)  // all-zero stretch
    push(4, gain: 0, encoding: .lan(.opus96))  // muted
    run()  // a new run mid-stream: discontinuity, fresh packer
    push(12, gain: 1, encoding: .lan(.opus192))
    push(16, gain: 1, encoding: .wan(.standard), profile: .wan)  // 20 ms frames + low-rate copies
    push(3, gain: 1, encoding: .wan(.saver), profile: .wan)
    run()  // a run that starts with a 20 ms group half collected: the group is dropped
    push(6, gain: 1, encoding: .wan(.saver), profile: .wan)
    push(8, gain: 1, encoding: .lan(.opus192), profile: .lan)  // group cut short, profile back
    push(6, gain: 1, encoding: .lan(.pcm), silent: true)
    return SenderGoldenJSON(
        generator: "tools/swift-golden, Swift BridgeCore at apple/mac-audio-bridge "
            + (ProcessInfo.processInfo.environment["BRIDGECORE_COMMIT"] ?? "unknown commit"),
        sourceID: sourceID, sourceTag: tag, startSequence: startSequence, startSampleTime: startSampleTime,
        steps: steps)
}

func generateSender(to path: String) throws {
    let golden = senderGolden()
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys, .prettyPrinted]
    try encoder.encode(golden).write(to: URL(fileURLWithPath: path))
    let datagrams = golden.steps.map(\.datagrams.count).reduce(0, +)
    print("wrote \(path): \(golden.steps.count) steps, \(datagrams) datagrams")
}
