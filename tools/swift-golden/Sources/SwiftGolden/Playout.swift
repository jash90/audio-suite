import BridgeCore
import Foundation

// MARK: - Playout reader (PCMFrameReader) reference data
//
// Each scenario sends a signal through the production sender path
// (StreamFrameEncoder → RedundancyPacker), over a seeded lossy, jittery,
// reordering network, into a JitterBuffer read by a PCMFrameReader in render
// quanta that are not slot multiples. Every insert and every read is recorded
// in order, so the Rust replay needs no timing of its own: it inserts the
// same datagrams and reads the same sizes, and must produce the same samples
// (bit-exact where libopus is, see crates/bridge-core/tests/swift_playout.rs).

struct PlayoutEventJSON: Codable {
    /// "insert" (a datagram arrives) or "read" (the render callback pulls).
    var op: String
    /// Base64 of the datagram bytes.
    var datagram: String?
    var arrivalBits: UInt64?
    /// Interleaved samples pulled by a read.
    var count: Int?
}

struct ConcealmentJSON: Codable {
    var concealedFrames, concealments, fadeOuts, fadeIns, crossfades, opusPlcFrames, decodeErrors: Int
}

struct PlayoutStreamJSON: Codable {
    var codec: Int
    var payloadBytes: Int
    var frameSlots: Int
}

struct PlayoutScenarioJSON: Codable {
    var name: String
    var config: ConfigJSON
    var events: [PlayoutEventJSON]
    /// Base64 of every sample read, little-endian Float32.
    var output: String
    var outputSamples: Int
    var finalStats: StatsJSON
    var concealment: ConcealmentJSON
    var stream: PlayoutStreamJSON?
    var partiallyPlayedBits: UInt64
}

/// Render quanta cycled through by the reads (interleaved samples).
let playoutQuanta = [128, 682, 512, 2_048, 98, 480]

/// One datagram on the simulated wire.
struct PlayoutWire {
    var frame: Int
    var bytes: Data
    var sendTime: Double
}

/// Interleaved stereo test signal for 5 ms frame `frame`: two partials and a
/// little noise, so the loop search and Opus PLC have real work to do.
func playoutSignal(frame: Int, random: inout LCG) -> [Float] {
    let n = AudioFormat.samplesPerFrame
    var samples = [Float](repeating: 0, count: n * 2)
    for i in 0..<n {
        let t = Double(frame * n + i) / AudioFormat.sampleRate
        let envelope = 0.7 + 0.3 * sin(2 * Double.pi * 2 * t)
        let tone = 0.3 * sin(2 * Double.pi * 330 * t) + 0.12 * sin(2 * Double.pi * 1_250 * t + 1)
        let noise = (random.unit() - 0.5) * 0.02
        samples[2 * i] = Float(envelope * tone + noise)
        samples[2 * i + 1] = Float(envelope * tone * 0.8 - noise)
    }
    return samples
}

/// Encodes `frames` frames the way the sender does: the encoding per frame,
/// the packer following `profile`.
func playoutSend(
    frames: Int, profile: StreamProfile, encoding: (Int) -> StreamEncoding, discontinuities: Set<Int>
) -> [PlayoutWire] {
    let encoder = StreamFrameEncoder()
    var packer = RedundancyPacker()
    var random = LCG(state: 0x0051_6E41)
    var wire: [PlayoutWire] = []
    for frame in 0..<frames {
        let samples = playoutSignal(frame: frame, random: &random)
        let sendTime = Double(frame) * AudioFormat.frameDuration
        samples.withUnsafeBufferPointer { buffer in
            encoder.encode(
                buffer.baseAddress!, gain: 1, encoding: encoding(frame),
                flags: frame == 0 || discontinuities.contains(frame) ? [.discontinuity] : [],
                sequence: UInt32(frame), sampleTime: UInt64(frame) * spf
            ) { packet in
                for bytes in packer.setProfile(profile) + packer.pack(packet) {
                    wire.append(PlayoutWire(frame: frame, bytes: bytes, sendTime: sendTime))
                }
            }
        }
    }
    return wire
}

/// Runs the recorded pipeline. `arrival(index, datagram, random)` returns the
/// arrival time of datagram `index`, or nil when the network drops it.
func playoutScenario(
    name: String, config: JitterBufferConfig, ticks: Int, wire: [PlayoutWire], seed: UInt64,
    arrival: (Int, PlayoutWire, inout LCG) -> Double?
) -> PlayoutScenarioJSON {
    var random = LCG(state: seed)
    var arrivals: [(bytes: Data, time: Double)] = []
    for (index, datagram) in wire.enumerated() {
        if let time = arrival(index, datagram, &random) {
            arrivals.append((datagram.bytes, time))
        }
    }
    // Stable by construction: ties keep send order.
    let ordered = arrivals.enumerated().sorted { ($0.element.time, $0.offset) < ($1.element.time, $1.offset) }
        .map(\.element)

    let buffer = JitterBuffer(config: config)
    let reader = PCMFrameReader(source: { payload, skipped in
        buffer.pop(payload: payload, skippedPayload: skipped)
    })
    var events: [PlayoutEventJSON] = []
    var output: [Float] = []
    var next = 0
    var owed = 0
    var quantum = 0
    for tick in 0..<ticks {
        let now = Double(tick) * AudioFormat.frameDuration
        while next < ordered.count, ordered[next].time <= now {
            let datagram = try! AudioDatagram.decode(ordered[next].bytes)
            for packet in datagram.packets() {
                buffer.insert(packet, arrivalTime: ordered[next].time)
            }
            events.append(
                PlayoutEventJSON(
                    op: "insert", datagram: ordered[next].bytes.base64EncodedString(),
                    arrivalBits: ordered[next].time.bitPattern))
            next += 1
        }
        owed += AudioFormat.samplesPerFrame * AudioFormat.channelCount
        while owed >= playoutQuanta[quantum] {
            let count = playoutQuanta[quantum]
            var chunk = [Float](repeating: .nan, count: count)
            chunk.withUnsafeMutableBufferPointer { reader.read(into: $0.baseAddress!, sampleCount: count) }
            output += chunk
            events.append(PlayoutEventJSON(op: "read", count: count))
            owed -= count
            quantum = (quantum + 1) % playoutQuanta.count
        }
    }
    var bytes = Data(capacity: output.count * 4)
    for value in output {
        let bits = value.bitPattern.littleEndian
        withUnsafeBytes(of: bits) { bytes.append(contentsOf: $0) }
    }
    let s = reader.stats
    return PlayoutScenarioJSON(
        name: name, config: configJSON(config), events: events, output: bytes.base64EncodedString(),
        outputSamples: output.count, finalStats: statsJSON(buffer.stats),
        concealment: ConcealmentJSON(
            concealedFrames: s.concealedFrames, concealments: s.concealments, fadeOuts: s.fadeOuts,
            fadeIns: s.fadeIns, crossfades: s.crossfades, opusPlcFrames: s.opusPlcFrames,
            decodeErrors: s.decodeErrors),
        stream: reader.stream.map {
            PlayoutStreamJSON(codec: Int($0.codec.rawValue), payloadBytes: $0.payloadBytes, frameSlots: $0.frameSlots)
        },
        partiallyPlayedBits: reader.partiallyPlayedFrames.bitPattern)
}

/// The datagram indices that carry `frame` (its primary and its copies).
func datagramIndices(of frames: Set<Int>, in wire: [PlayoutWire]) -> Set<Int> {
    var indices = Set<Int>()
    for (index, datagram) in wire.enumerated() {
        guard let decoded = try? AudioDatagram.decode(datagram.bytes) else { continue }
        for packet in decoded.packets() where frames.contains(Int(packet.sequence)) {
            indices.insert(index)
        }
    }
    return indices
}

func playoutGolden() -> [PlayoutScenarioJSON] {
    var scenarios: [PlayoutScenarioJSON] = []

    // 1. PCM16 on the LAN (primary + delayed copy): random loss, two frames
    //    lost with both copies (loop concealment), a 100 ms stall (fades to
    //    silence and back), and a 250 ms delay spike that the short delay
    //    window later trims back (crossfaded splices).
    do {
        let ticks = 330
        let wire = playoutSend(frames: ticks + 20, profile: .lan, encoding: { _ in .lan(.pcm) }, discontinuities: [])
        let doubleLost = datagramIndices(of: [60, 61, 130], in: wire)
        var config = JitterBufferConfig.latency(.low)
        config.delayWindowSeconds = 0.5
        config.targetFallHoldSeconds = 0.2
        let scenario = playoutScenario(name: "pcm-lan-5ms", config: config, ticks: ticks, wire: wire, seed: 11) {
            index, datagram, random in
            let delay = 0.001 + Double(random.unit()) * 0.004
            if random.unit() < 0.02 || doubleLost.contains(index) { return nil }
            let t = datagram.sendTime
            if t >= 0.5 && t < 0.6 { return 0.6 + delay }
            if t >= 0.9 && t < 1.15 { return 1.15 + delay }
            return t + delay
        }
        let c = scenario.concealment
        precondition(c.concealments > 0 && c.fadeOuts > 0 && c.crossfades > 0 && c.opusPlcFrames == 0, "pcm: \(c)")
        precondition(scenario.finalStats.lost > 0 && scenario.finalStats.recovered > 0, "pcm: \(scenario.finalStats)")
        precondition(scenario.finalStats.trimmed > 0, "pcm: no trim \(scenario.finalStats)")
        scenarios.append(scenario)
    }

    // 2. Opus 5 ms on the LAN (frame + three predecessors per datagram):
    //    PCM16 first, then Opus 192 (codec switch), Opus 96 (bitrate change in
    //    the same stream), a sender restart (fresh Opus stream), a frame lost
    //    for good (Opus PLC) and a 120 ms stall (PLC fades to silence).
    do {
        let ticks = 330
        let wire = playoutSend(
            frames: ticks + 20, profile: .lan,
            encoding: { $0 < 50 ? .lan(.pcm) : ($0 < 150 ? .lan(.opus192) : .lan(.opus96)) },
            discontinuities: [230])
        let lostForGood = datagramIndices(of: [100], in: wire)
        let scenario = playoutScenario(
            name: "opus-lan-5ms", config: .latency(.low), ticks: ticks, wire: wire, seed: 22
        ) { index, datagram, random in
            let delay = 0.001 + random.unit() * 0.006
            if random.unit() < 0.03 || lostForGood.contains(index) { return nil }
            let t = datagram.sendTime
            if t >= 1.2 && t < 1.32 { return 1.32 + delay }
            return t + delay
        }
        let c = scenario.concealment
        precondition(
            c.opusPlcFrames > 0 && c.fadeOuts > 0 && c.crossfades > 0 && c.decodeErrors == 0, "opus-lan: \(c)")
        precondition(scenario.finalStats.lost > 0, "opus-lan: \(scenario.finalStats)")
        scenarios.append(scenario)
    }

    // 3. Opus 20 ms over the Internet (WAN Standard: Opus 96 + two 24 kbit/s
    //    copies): single lost datagrams (recovered from low-rate copies), a
    //    3-datagram run (a 20 ms frame lost for good: four PLC slots), 30–40 ms
    //    of delay with jitter.
    do {
        let ticks = 400
        let wire = playoutSend(frames: ticks + 20, profile: .wan, encoding: { _ in .wan(.standard) }, discontinuities: [])
        let dropped: Set<Int> = [20, 31, 45, 46, 47, 60]
        let scenario = playoutScenario(
            name: "opus-wan-20ms", config: StreamProfile.wan.jitterConfig(.balanced), ticks: ticks, wire: wire,
            seed: 33
        ) { index, datagram, random in
            let delay = 0.030 + random.unit() * 0.010
            if dropped.contains(index) { return nil }
            return datagram.sendTime + delay
        }
        let c = scenario.concealment
        precondition(c.opusPlcFrames >= 4 && c.decodeErrors == 0, "opus-wan: \(c)")
        precondition(scenario.finalStats.lowRateRecovered > 0, "opus-wan: \(scenario.finalStats)")
        precondition(scenario.stream?.frameSlots == 4, "opus-wan: \(String(describing: scenario.stream))")
        scenarios.append(scenario)
    }
    return scenarios
}
