import BridgeCore
import Foundation

// MARK: - JSON model (shared with crates/bridge-core/tests/swift_compat.rs)

struct EntryJSON: Codable {
    var offset: Int
    var payload: String
    var frameSlots: Int
    var lowRate: Bool
}

struct DatagramJSON: Codable {
    var name: String
    var codec: Int
    var flags: Int
    var sequence: UInt32
    var sampleTime: UInt64
    var source: UInt32
    var primaryCount: Int
    var profile: Int
    var entries: [EntryJSON]
    var hex: String
}

struct FrameJSON: Codable {
    var codec: Int
    var flags: Int
    var sequence: UInt32
    var sampleTime: UInt64
    var payload: String
    var frameSlots: Int
    var copyPayload: String?
    /// Switch the packer to this profile (0 LAN, 1 WAN) before packing.
    var setProfile: Int?
}

struct PackerStepJSON: Codable {
    var frame: FrameJSON
    /// Datagrams from `setProfile` (if any) followed by those from `pack`.
    var output: [String]
}

struct PackerTraceJSON: Codable {
    var name: String
    var sourceTag: UInt32
    var steps: [PackerStepJSON]
}

/// Every `JitterBufferConfig` field; Doubles as bit patterns so presets are
/// compared exactly.
struct ConfigJSON: Codable {
    var frameDurationBits: UInt64
    var minTargetFrames: Int
    var maxTargetFrames: Int
    var jitterMultiplierBits: UInt64
    var overflowFrames: Int
    var targetEstimator: String
    var delayQuantileBits: UInt64
    var safetyMarginBits: UInt64
    var delayWindowSecondsBits: UInt64
    var targetFallHoldSecondsBits: UInt64
    var targetFallStepSecondsBits: UInt64
    var outageThresholdSecondsBits: UInt64
    var outageSettleSecondsBits: UInt64
    var latencyTrimSlackFrames: Int?
    var latencyTrimWindowSecondsBits: UInt64
    var lossHorizonFrames: Int?
}

struct JitterEventJSON: Codable {
    /// "insert" or "pop".
    var op: String
    // insert
    var sequence: UInt32?
    var sampleTime: UInt64?
    var arrivalBits: UInt64?
    var redundant: Bool?
    var flags: Int?
    var frameSlots: Int?
    var lowRate: Bool?
    var payload: String?
    // pop result
    var kind: String?
    var resultSequence: UInt32?
    var resultSampleTime: UInt64?
    var resultPayload: String?
    var recovered: Bool?
    var part: Int?
    var resultFrameSlots: Int?
    var hasSkipped: Bool?
    var skippedPayload: String?
    var lowRateCopy: Bool?
    var resultFlags: Int?
}

struct StatsJSON: Codable {
    var received, redundantReceived, played, recovered, lowRateRecovered, lost, late: Int
    var redundantLate, duplicates, overflowDropped, trimmed, underruns, underrunFrames: Int
    var waitFrames, rebuffers, bufferingPops, depthFrames, targetFrames: Int
}

struct JitterTraceJSON: Codable {
    var name: String
    var config: ConfigJSON
    var events: [JitterEventJSON]
    var finalStats: StatsJSON
}

struct OpusJSON: Codable {
    var bitrate: Int
    var frames: Int
    /// Interleaved stereo input, Float bit patterns, `frames` × 5 ms.
    var pcmBits: [UInt32]
    /// One encoded packet per 5 ms frame.
    var packets: [String]
    /// Swift decoder output for the packets, Float bit patterns.
    var decodedBits: [UInt32]
}

struct SourceTagJSON: Codable {
    var id: String
    var tag: UInt32
}

struct Golden: Codable {
    var generator: String
    var datagrams: [DatagramJSON]
    var packerTraces: [PackerTraceJSON]
    var jitterTraces: [JitterTraceJSON]
    var opus: OpusJSON
    var sourceTags: [SourceTagJSON]
    /// bridge-proto data (Proto.swift).
    var proto: ProtoGolden
    var playout: [PlayoutScenarioJSON]
}

/// What `cargo run --example dump_rust_datagrams` writes: datagrams encoded
/// by Rust, with the fields they must decode to.
struct RustDump: Codable {
    var datagrams: [DatagramJSON]
}

// MARK: - Helpers

func hex(_ data: Data) -> String { data.map { String(format: "%02x", $0) }.joined() }
func hex(_ bytes: [UInt8]) -> String { hex(Data(bytes)) }
func unhex(_ s: String) -> Data {
    var data = Data(capacity: s.count / 2)
    var index = s.startIndex
    while index < s.endIndex {
        let next = s.index(index, offsetBy: 2)
        data.append(UInt8(s[index..<next], radix: 16)!)
        index = next
    }
    return data
}

func json(_ d: AudioDatagram, name: String) -> DatagramJSON {
    DatagramJSON(
        name: name, codec: Int(d.codec.rawValue), flags: Int(d.flags.rawValue), sequence: d.sequence,
        sampleTime: d.sampleTime, source: d.source, primaryCount: d.primaryCount,
        profile: Int(d.profile.rawValue),
        entries: d.entries.map {
            EntryJSON(offset: Int($0.offset), payload: hex($0.payload), frameSlots: $0.frameSlots, lowRate: $0.lowRate)
        },
        hex: hex(d.encoded()))
}

/// Deterministic generator (same constants as Numerical Recipes' LCG).
struct LCG {
    var state: UInt64
    mutating func next() -> UInt64 {
        state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
        return state >> 33
    }
    mutating func unit() -> Double { Double(next() % 1_000_000) / 1_000_000 }
}

let spf = UInt64(AudioFormat.samplesPerFrame)

// MARK: - Datagram cases

func datagramCases() -> [DatagramJSON] {
    var out: [DatagramJSON] = []
    let reference = AudioPacket(
        codec: .opus, flags: [.discontinuity], sequence: 0xDEAD_BEEF, sampleTime: 0x1122_3344_5566_7788,
        payload: Data([0xAA, 0xBB]))
    out.append(json(AudioDatagram(primary: reference, redundant: []), name: "reference"))
    out.append(
        json(
            AudioDatagram(primary: AudioPacket(codec: .pcm16, sequence: .max, sampleTime: .max, payload: Data()), redundant: []),
            name: "extremes-empty-payload"))
    // Explicit types: the single-expression form exceeds the type checker's time budget on newer Xcode.
    let frames: [AudioPacket] = (0..<5).map { (i: Int) -> AudioPacket in
        let bytes: [UInt8] = (0..<120).map { (k: Int) -> UInt8 in UInt8(truncatingIfNeeded: k &* 7 &+ i) }
        let sequence: UInt32 = 1000 + UInt32(i)
        let sampleTime: UInt64 = UInt64(1000 + i) * spf
        return AudioPacket(codec: .opus, sequence: sequence, sampleTime: sampleTime, payload: Data(bytes))
    }
    out.append(
        json(
            AudioDatagram(primary: frames[4], redundant: [frames[3], frames[2], frames[1], frames[0]], source: 0x1234_5678),
            name: "lan-opus-4-copies-tagged"))
    out.append(
        json(
            AudioDatagram(
                codec: .pcm16, flags: [], sequence: 10, sampleTime: 10 * spf, source: 7,
                entries: [.init(offset: 3, payload: Data(repeating: 0x11, count: 960))]),
            name: "pcm-redundancy-only"))
    // WAN: one 20 ms frame (4 slots) with two low-rate copies at offsets 4 and 8.
    var wan = AudioPacket(
        codec: .opus, sequence: 4_000, sampleTime: 4_000 * spf, payload: Data(repeating: 0x42, count: 240),
        frameSlots: 4)
    wan.flags = []
    var c1 = AudioPacket(codec: .opus, sequence: 3_996, sampleTime: 3_996 * spf, payload: Data(repeating: 1, count: 240), frameSlots: 4)
    c1.copyPayload = Data(repeating: 0xC1, count: 60)
    var c2 = AudioPacket(codec: .opus, sequence: 3_992, sampleTime: 3_992 * spf, payload: Data(repeating: 2, count: 240), frameSlots: 4)
    c2.copyPayload = Data(repeating: 0xC2, count: 60)
    out.append(
        json(AudioDatagram(primaries: [wan], redundant: [c1, c2], source: 0xFFFF_FFFF, profile: .wan), name: "wan-20ms-lowrate-copies"))
    // Grouped primaries (3 per datagram) plus copies, flags from the oldest.
    var group: [AudioPacket] = []
    for i in 0..<3 {
        let flags: AudioPacketFlags = i == 0 ? [.discontinuity] : []
        let slots = i == 2 ? 2 : 1
        let payload = Data([UInt8(i), 0xEE])
        group.append(AudioPacket(
            codec: .opus, flags: flags, sequence: UInt32(i), sampleTime: UInt64(i) * spf, payload: payload,
            frameSlots: slots))
    }
    out.append(json(AudioDatagram(primaries: group, redundant: [], source: 1, profile: .lan), name: "grouped-3-primaries-wrap"))
    // Wrap-around reference with a copy across the wrap.
    let w0 = AudioPacket(codec: .opus, sequence: UInt32.max, sampleTime: 5, payload: Data([9]))
    let w1 = AudioPacket(codec: .opus, sequence: 2, sampleTime: 5 + 3 * spf, payload: Data([10, 11]))
    out.append(json(AudioDatagram(primary: w1, redundant: [w0]), name: "copy-across-sequence-wrap"))
    return out
}

// MARK: - Packer traces

func frameJSON(_ p: AudioPacket, setProfile: StreamProfile? = nil) -> FrameJSON {
    FrameJSON(
        codec: Int(p.codec.rawValue), flags: Int(p.flags.rawValue), sequence: p.sequence, sampleTime: p.sampleTime,
        payload: hex(p.payload), frameSlots: p.frameSlots, copyPayload: p.copyPayload.map(hex),
        setProfile: setProfile.map { Int($0.rawValue) })
}

func packerTraces() -> [PackerTraceJSON] {
    var traces: [PackerTraceJSON] = []
    // 1. LAN Opus, a PCM switch in the middle, a discontinuity, then LAN → WAN
    //    with 20 ms frames and low-rate copies.
    var packer = RedundancyPacker()
    packer.sourceTag = SourceTag.make(sourceID: "8F1E2D3C-0000-4000-8000-ABCDEFABCDEF")
    var steps: [PackerStepJSON] = []
    var seq: UInt32 = 0xFFFF_FFF0  // wraps during the trace
    var sample: UInt64 = 1_000_000
    func step(_ frame: AudioPacket, profile: StreamProfile? = nil) {
        var output: [Data] = []
        if let profile { output += packer.setProfile(profile) }
        output += packer.pack(frame)
        steps.append(PackerStepJSON(frame: frameJSON(frame, setProfile: profile), output: output.map(hex)))
    }
    for i in 0..<12 {
        step(AudioPacket(codec: .opus, sequence: seq, sampleTime: sample, payload: Data(repeating: UInt8(i), count: 120)))
        seq &+= 1
        sample += spf
    }
    for i in 0..<5 {
        step(AudioPacket(codec: .pcm16, sequence: seq, sampleTime: sample, payload: Data(repeating: UInt8(0x80 + i), count: 960)))
        seq &+= 1
        sample += spf
    }
    for i in 0..<3 {
        step(AudioPacket(codec: .opus, flags: i == 0 ? [.discontinuity] : [], sequence: seq, sampleTime: sample,
                         payload: Data(repeating: UInt8(0x40 + i), count: 80)))
        seq &+= 1
        sample += spf
    }
    for i in 0..<6 {
        var f = AudioPacket(codec: .opus, sequence: seq, sampleTime: sample, payload: Data(repeating: UInt8(0x20 + i), count: 240), frameSlots: 4)
        f.copyPayload = Data(repeating: UInt8(0xA0 + i), count: 60)
        step(f, profile: i == 0 ? .wan : nil)
        seq &+= 4
        sample += 4 * spf
    }
    for i in 0..<6 {
        step(AudioPacket(codec: .opus, sequence: seq, sampleTime: sample, payload: Data(repeating: UInt8(0x60 + i), count: 120)),
             profile: i == 0 ? .lan : nil)
        seq &+= 1
        sample += spf
    }
    traces.append(PackerTraceJSON(name: "lan-pcm-discontinuity-wan-lan", sourceTag: packer.sourceTag, steps: steps))
    return traces
}

// MARK: - Jitter traces

func configJSON(_ c: JitterBufferConfig) -> ConfigJSON {
    ConfigJSON(
        frameDurationBits: c.frameDuration.bitPattern, minTargetFrames: c.minTargetFrames,
        maxTargetFrames: c.maxTargetFrames, jitterMultiplierBits: c.jitterMultiplier.bitPattern,
        overflowFrames: c.overflowFrames, targetEstimator: c.targetEstimator == .rfc3550 ? "rfc3550" : "delayPercentile",
        delayQuantileBits: c.delayQuantile.bitPattern, safetyMarginBits: c.safetyMargin.bitPattern,
        delayWindowSecondsBits: c.delayWindowSeconds.bitPattern,
        targetFallHoldSecondsBits: c.targetFallHoldSeconds.bitPattern,
        targetFallStepSecondsBits: c.targetFallStepSeconds.bitPattern,
        outageThresholdSecondsBits: c.outageThresholdSeconds.bitPattern,
        outageSettleSecondsBits: c.outageSettleSeconds.bitPattern,
        latencyTrimSlackFrames: c.latencyTrimSlackFrames,
        latencyTrimWindowSecondsBits: c.latencyTrimWindowSeconds.bitPattern,
        lossHorizonFrames: c.lossHorizonFrames)
}

func statsJSON(_ s: JitterBufferStats) -> StatsJSON {
    StatsJSON(
        received: s.received, redundantReceived: s.redundantReceived, played: s.played, recovered: s.recovered,
        lowRateRecovered: s.lowRateRecovered, lost: s.lost, late: s.late, redundantLate: s.redundantLate,
        duplicates: s.duplicates, overflowDropped: s.overflowDropped, trimmed: s.trimmed, underruns: s.underruns,
        underrunFrames: s.underrunFrames, waitFrames: s.waitFrames, rebuffers: s.rebuffers,
        bufferingPops: s.bufferingPops, depthFrames: s.depthFrames, targetFrames: s.targetFrames)
}

/// A lossy, bursty, reordering network in front of a jitter buffer, driven by
/// a seeded generator; every insert and every pop result is recorded.
func jitterTrace(
    name: String, config: JitterBufferConfig, seed: UInt64, seconds: Double, frameSlots: Int,
    lossRate: Double = 0.04, redundancy: Bool = true
) -> JitterTraceJSON {
    var rng = LCG(state: seed)
    let buffer = JitterBuffer(config: config)
    struct Pending { var arrival: Double; var order: Int; var packet: AudioPacket }
    var inFlight: [Pending] = []
    var events: [JitterEventJSON] = []
    var order = 0
    let frame = AudioFormat.frameDuration
    let totalSlots = Int(seconds / frame)
    var burstUntil = -1.0
    var history: [AudioPacket] = []
    let payloadBuffer = UnsafeMutableRawBufferPointer.allocate(byteCount: JitterBuffer.maxFramePayloadBytes, alignment: 16)
    let skippedBuffer = UnsafeMutableRawBufferPointer.allocate(byteCount: JitterBuffer.maxFramePayloadBytes, alignment: 16)
    defer { payloadBuffer.deallocate(); skippedBuffer.deallocate() }

    var slot = 0
    var nextSendSlot = 0
    while slot < totalSlots + 200 {
        let now = Double(slot) * frame
        // Sender: one frame every `frameSlots` slots.
        if slot == nextSendSlot && slot < totalSlots {
            let seq = UInt32(truncatingIfNeeded: 0xFFFF_FF00 &+ UInt32(slot))
            var flags: AudioPacketFlags = []
            if slot == totalSlots / 2 { flags = [.discontinuity]; history.removeAll() }
            let packet = AudioPacket(
                codec: .opus, flags: flags, sequence: seq, sampleTime: UInt64(slot) * spf,
                payload: Data([UInt8(truncatingIfNeeded: slot), UInt8(truncatingIfNeeded: slot >> 8), 0x01]),
                frameSlots: frameSlots)
            // Network: base delay 2 ms, jitter up to 8 ms, occasional 60–150 ms
            // holds (Wi-Fi power save), 4 % loss, 1 % duplicates.
            if rng.unit() < 0.01 { burstUntil = now + 0.06 + rng.unit() * 0.09 }
            func deliver(_ p: AudioPacket) {
                guard rng.unit() >= lossRate else { return }
                var arrival = now + 0.002 + rng.unit() * 0.008
                if now < burstUntil { arrival = max(arrival, burstUntil) }
                inFlight.append(Pending(arrival: arrival, order: order, packet: p))
                order += 1
                if rng.unit() < 0.01 {
                    inFlight.append(Pending(arrival: arrival + rng.unit() * 0.02, order: order, packet: p))
                    order += 1
                }
            }
            deliver(packet)
            // Redundant copies of earlier frames (offsets 1×, 2× frameSlots),
            // low-rate on 20 ms frames.
            for back in redundancy ? [1, 2] : [] {
                let distance = back * frameSlots
                guard history.count >= back else { continue }
                var copy = history[history.count - back]
                guard seq &- copy.sequence == UInt32(distance) else { continue }
                copy.isRedundant = true
                copy.isLowRateCopy = frameSlots > 1
                copy.flags = []
                if frameSlots > 1 { copy.payload = Data([0xC0, UInt8(truncatingIfNeeded: copy.sequence)]) }
                deliver(copy)
            }
            history.append(packet)
            if history.count > 4 { history.removeFirst() }
            nextSendSlot += frameSlots
        }
        // Arrivals due before this slot's pop, in arrival order.
        let due = inFlight.filter { $0.arrival <= now }.sorted { ($0.arrival, $0.order) < ($1.arrival, $1.order) }
        inFlight.removeAll { $0.arrival <= now }
        for item in due {
            let p = item.packet
            buffer.insert(p, arrivalTime: item.arrival)
            events.append(JitterEventJSON(
                op: "insert", sequence: p.sequence, sampleTime: p.sampleTime, arrivalBits: item.arrival.bitPattern,
                redundant: p.isRedundant, flags: Int(p.flags.rawValue), frameSlots: p.frameSlots, lowRate: p.isLowRateCopy,
                payload: hex(p.payload)))
        }
        // Render clock: one pop per slot, starting 10 ms in.
        if slot >= 2 {
            var event = JitterEventJSON(op: "pop")
            switch buffer.pop(payload: payloadBuffer, skippedPayload: skippedBuffer) {
            case .frame(let f):
                event.kind = "frame"
                event.resultSequence = f.sequence
                event.resultSampleTime = f.sampleTime
                event.resultPayload = hex(Data(bytes: payloadBuffer.baseAddress!, count: f.byteCount))
                event.recovered = f.recovered
                event.part = f.part
                event.resultFrameSlots = f.frameSlots
                event.hasSkipped = f.hasSkipped
                event.skippedPayload = hex(Data(bytes: skippedBuffer.baseAddress!, count: f.skippedByteCount))
                event.lowRateCopy = f.lowRateCopy
                event.resultFlags = Int(f.flags.rawValue)
            case .lost(let s):
                event.kind = "lost"
                event.resultSequence = s
            case .underrun:
                event.kind = "underrun"
            case .buffering:
                event.kind = "buffering"
            }
            events.append(event)
        }
        slot += 1
    }
    return JitterTraceJSON(name: name, config: configJSON(config), events: events, finalStats: statsJSON(buffer.stats))
}

// MARK: - Opus

func opusCase() throws -> OpusJSON {
    let frames = 8
    let n = AudioFormat.samplesPerFrame
    var pcm = [Float](repeating: 0, count: frames * n * 2)
    for i in 0..<(frames * n) {
        let t = Double(i) / AudioFormat.sampleRate
        pcm[2 * i] = Float(0.4 * sin(2 * .pi * 440 * t) + 0.1 * sin(2 * .pi * 3_000 * t))
        pcm[2 * i + 1] = Float(0.3 * sin(2 * .pi * 660 * t))
    }
    let encoder = try OpusEncoderBox(bitrate: 192_000)
    let decoder = try OpusDecoderBox()
    var packets: [String] = []
    var decoded = [Float](repeating: 0, count: frames * n * 2)
    for f in 0..<frames {
        let bytes: [UInt8] = try pcm.withUnsafeBufferPointer { buffer in
            Array(try encoder.encode(buffer.baseAddress! + f * n * 2))
        }
        packets.append(hex(bytes))
        let count = bytes.withUnsafeBytes { raw in
            decoded.withUnsafeMutableBufferPointer { out in
                decoder.decode(raw.baseAddress!, count: raw.count, into: out.baseAddress! + f * n * 2)
            }
        }
        precondition(count == n, "decode returned \(count)")
    }
    return OpusJSON(
        bitrate: 192_000, frames: frames, pcmBits: pcm.map(\.bitPattern), packets: packets,
        decodedBits: decoded.map(\.bitPattern))
}

// MARK: - Main

func generate(to path: String) throws {
    var frameCount = JitterBufferConfig()
    frameCount.minTargetFrames = 4
    frameCount.maxTargetFrames = 8
    frameCount.overflowFrames = 16
    frameCount.latencyTrimSlackFrames = 2
    let golden = Golden(
        generator: "tools/swift-golden, Swift BridgeCore at apple/mac-audio-bridge "
            + (ProcessInfo.processInfo.environment["BRIDGECORE_COMMIT"] ?? "unknown commit"),
        datagrams: datagramCases(),
        packerTraces: packerTraces(),
        jitterTraces: [
            jitterTrace(name: "lan-5ms-default", config: JitterBufferConfig(), seed: 1, seconds: 8, frameSlots: 1),
            jitterTrace(name: "lan-5ms-frame-count", config: frameCount, seed: 2, seconds: 6, frameSlots: 1),
            jitterTrace(name: "balanced-5ms", config: .latency(.balanced), seed: 3, seconds: 12, frameSlots: 1),
            jitterTrace(name: "low-20ms-wan", config: .latency(.low), seed: 4, seconds: 10, frameSlots: 4),
            // No redundancy and heavy loss: gaps sit at the head of the queue
            // with few frames behind them, so the loss horizon decides.
            jitterTrace(
                name: "lossy-no-redundancy", config: JitterBufferConfig(), seed: 5, seconds: 8, frameSlots: 1,
                lossRate: 0.3, redundancy: false),
        ],
        opus: try opusCase(),
        sourceTags: ["8F1E2D3C-0000-4000-8000-ABCDEFABCDEF", "a", "", "MacBook-Pro"].map {
            SourceTagJSON(id: $0, tag: SourceTag.make(sourceID: $0))
        },
        proto: protoGolden(),
        playout: playoutGolden())
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    try encoder.encode(golden).write(to: URL(fileURLWithPath: path))
    print("wrote \(path): \(golden.datagrams.count) datagrams, \(golden.packerTraces.count) packer traces, "
        + "\(golden.jitterTraces.map(\.events.count).reduce(0, +)) jitter events")
}

/// Decodes every Rust-encoded datagram with Swift and checks the fields.
func verify(from path: String) throws -> Bool {
    let dump = try JSONDecoder().decode(RustDump.self, from: Data(contentsOf: URL(fileURLWithPath: path)))
    var ok = true
    for expected in dump.datagrams {
        do {
            let decoded = try AudioDatagram.decode(unhex(expected.hex))
            var actual = json(decoded, name: expected.name)
            actual.hex = expected.hex
            let sorted = JSONEncoder()
            sorted.outputFormatting = [.sortedKeys]
            let a = try sorted.encode(actual)
            let e = try sorted.encode(expected)
            if a != e || hex(decoded.encoded()) != expected.hex {
                ok = false
                print("MISMATCH \(expected.name)")
            } else {
                print("ok \(expected.name)")
            }
        } catch {
            ok = false
            print("DECODE FAILED \(expected.name): \(error)")
        }
    }
    print(ok ? "all \(dump.datagrams.count) Rust datagrams decode identically in Swift" : "FAILED")
    return ok
}

let args = CommandLine.arguments
switch args.count >= 3 ? args[1] : "" {
case "generate":
    try generate(to: args[2])
case "verify":
    exit(try verify(from: args[2]) ? 0 : 1)
case "verify-proto":
    exit(try verifyProto(from: args[2]) ? 0 : 1)
case "generate-sender":
    try generateSender(to: args[2])
default:
    print(
        "usage: SwiftGolden generate <out.json> | verify <rust-dump.json> | verify-proto <rust-proto-dump.json>"
            + " | generate-sender <out.json>")
    exit(2)
}
