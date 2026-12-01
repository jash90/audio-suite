import BridgeCore
import Foundation

// MARK: - bridge-proto reference data (shared with crates/bridge-proto/tests/swift_proto_compat.rs)
//
// Lives in the same fixture as the bridge-core data (`proto` key of
// swift_golden.json). Doubles and Floats travel as bit patterns.

struct KeepaliveJSON: Codable {
    var name: String
    var hex: String
    /// Decoded flags byte; nil = not a keepalive.
    var flags: Int?
}

struct MicDatagramJSON: Codable {
    var name: String
    var codec: Int
    var flags: Int
    var sequence: UInt32
    var sampleTime: UInt64
    var samplesPerFrame: Int
    var primaryCount: Int
    var profile: Int
    var entries: [EntryJSON]
    var hex: String
}

struct MicPackerStepJSON: Codable {
    var frame: FrameJSON
    var muted: Bool
    var output: [String]
}

struct MicPackerTraceJSON: Codable {
    var name: String
    var profile: Int
    var steps: [MicPackerStepJSON]
}

struct StreamQualityJSON: Codable {
    var raw: String
    var codec: Int
    var opusBitrate: Int?
    var payloadBitrate: Int
    var displayName: String
}

struct InternetQualityJSON: Codable {
    var raw: String
    var quality: String
    var displayName: String
    var expectedMegabytesPerHour: Int
    var menuName: String
}

struct EncodingJSON: Codable {
    var name: String
    var quality: String
    var frameSlots: Int
    var copyBitrate: Int?
    var displayName: String
}

struct ProfileJitterJSON: Codable {
    var mode: String
    var config: ConfigJSON
}

struct ProfileJSON: Codable {
    var profile: Int
    var displayName: String
    var statsName: String
    var keepaliveIntervalBits: UInt64
    var livenessTimeoutBits: UInt64
    var jitter: [ProfileJitterJSON]
    var micJitter: ConfigJSON
    /// (lan quality raw, internet raw) → note; nil note on LAN.
    var qualityNotes: [String?]
}

struct DataRateJSON: Codable {
    var encoding: String
    var profile: Int
    var path: String
    var datagramsPerSecondBits: UInt64
    var payloadBytesPerSecondBits: UInt64
    var wireBytesPerSecondBits: UInt64
    var largestDatagram: Int
}

struct DecisionJSON: Codable {
    var remoteKind: String?
    var targetIsHostName: Bool
    var expensive: Bool
    var profile: Int
}

struct PathClassifyJSON: Codable {
    var remoteKind: String?
    var tailscalePath: String?
    var path: String
}

struct ControlJSON: Codable {
    var name: String
    /// The UTF-8 JSON payload Swift sends (without the length prefix).
    var payload: String
    /// The message carries a Float/Double: compare after decoding only.
    var hasFloat: Bool
}

struct ControlRejectJSON: Codable {
    var name: String
    var payload: String
    /// "malformed" or "versionMismatch:<v>".
    var error: String
}

struct ProtoGolden: Codable {
    var keepalives: [KeepaliveJSON]
    var micDatagrams: [MicDatagramJSON]
    var micPackerTraces: [MicPackerTraceJSON]
    var streamQualities: [StreamQualityJSON]
    var internetQualities: [InternetQualityJSON]
    var encodings: [EncodingJSON]
    var profiles: [ProfileJSON]
    var dataRates: [DataRateJSON]
    var decisions: [DecisionJSON]
    var pathClassifications: [PathClassifyJSON]
    var control: [ControlJSON]
    var controlRejects: [ControlRejectJSON]
    /// One full frame (length prefix + payload) of the `connect` message.
    var connectFrame: String
}

/// What `cargo run -p bridge-proto --example dump_rust_proto` writes.
struct RustProtoDump: Codable {
    var keepalives: [KeepaliveJSON]
    var micDatagrams: [MicDatagramJSON]
    var control: [ControlJSON]
}

// MARK: - Catalog of control messages (the Rust side builds the same list by name)

func controlCatalog() -> [(String, ControlMessage, Bool)] {
    let fullHello = PhoneHello(
        phoneID: "8F1E2D3C-0000-4000-8000-ABCDEFABCDEF", phoneName: "Bartłomiej’s iPhone / Work",
        receiverService: "Bartłomiej’s iPhone K7QZ", tailnetAddresses: ["100.101.102.103", "fd7a:115c:a1e0::1"],
        network: "cellular", expensivePath: true)
    let minimalHello = PhoneHello(phoneID: "phone-1", phoneName: "iPhone", receiverService: "iPhone 2345")
    let v6Hello = PhoneHello(
        phoneID: "phone-1", phoneName: "iPhone", receiverService: "iPhone 2345", protocolVersion: 6)
    let fullStatus = SourceStatus(
        sourceID: "mac-1", name: "Studio Mac \"Ü\"", sourceTag: SourceTag.make(sourceID: "mac-1"),
        driverInstalled: true, outputIsOurs: true, streamingToYou: true, streamingTo: "iPhone 2345",
        audioPlaying: true, outputDeviceName: "iPhone (Mac Audio Bridge)", volume: 0.7, muted: false,
        quality: .opus128, usedBy: "Other Mac", problem: "Capture denied\nretry", protocolVersion: 5,
        tailnetAddresses: ["100.64.0.1"], path: .tailscaleDirect, profile: .wan,
        qualityNote: "Over the Internet", sessionBytes: 123_456_789, megabytesPerHour: 87.5,
        internetQuality: .saver)
    let v1Status = SourceStatus(
        sourceID: "mac-2", name: "Old Mac", sourceTag: 1, driverInstalled: false, outputIsOurs: false,
        streamingToYou: false, streamingTo: nil, audioPlaying: false, outputDeviceName: nil, volume: 1,
        muted: true, quality: .pcm, usedBy: nil, problem: nil, protocolVersion: nil)
    let fullNowPlaying = NowPlayingInfo(
        title: "Song / Title", artist: "Artist", album: "Album ł", app: "com.apple.Music", isPlaying: true,
        duration: 215.5, elapsed: 12.25, artwork: Data([0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]), canControl: true)
    let minimalNowPlaying = NowPlayingInfo(title: "", isPlaying: false, canControl: false)
    var list: [(String, ControlMessage, Bool)] = [
        ("hello-minimal", .hello(minimalHello), false),
        ("hello-full", .hello(fullHello), false),
        ("hello-v6", .hello(v6Hello), false),
        ("connect", .connect, false),
        ("disconnect", .disconnect, false),
        ("release", .release(byName: "Studio Mac / Łódź"), false),
        ("setVolume-0", .setVolume(0), true),
        ("setVolume-1", .setVolume(1), true),
        ("setVolume-0.7", .setVolume(0.7), true),
        ("setVolume-0.25", .setVolume(0.25), true),
        ("setMuted-true", .setMuted(true), false),
        ("setMuted-false", .setMuted(false), false),
        ("status-full", .status(fullStatus), true),
        ("status-v1", .status(v1Status), true),
        ("claim", .claim, false),
        ("nowPlaying-null", .nowPlaying(nil), false),
        ("nowPlaying-full", .nowPlaying(fullNowPlaying), true),
        ("nowPlaying-minimal", .nowPlaying(minimalNowPlaying), false),
        ("micState-full", .micState(MicState(armed: true, sending: false, muted: true, problem: "Needs the app")), false),
        ("micState-minimal", .micState(MicState(armed: false, sending: false, muted: false)), false),
        ("micStart", .micStart, false),
        ("micStop", .micStop, false),
    ]
    for quality in StreamQuality.allCases {
        list.append(("setQuality-\(quality.rawValue)", .setQuality(quality), false))
    }
    for quality in InternetQuality.allCases {
        list.append(("setInternetQuality-\(quality.rawValue)", .setInternetQuality(quality), false))
    }
    for command in MediaCommand.allCases {
        list.append(("media-\(command.rawValue)", .media(command), false))
    }
    return list
}

func controlRejects() -> [ControlRejectJSON] {
    let cases: [(String, String)] = [
        ("not-json", "hello"),
        ("no-version", #"{"type":"connect"}"#),
        ("version-0", #"{"type":"connect","v":0}"#),
        ("version-6", #"{"type":"connect","v":6}"#),
        ("unknown-type", #"{"type":"reboot","v":1}"#),
        ("hello-missing", #"{"type":"hello","v":1}"#),
        ("micStart-v1", #"{"type":"micStart","v":1}"#),
        ("micState-v3", #"{"mic":{"armed":true,"muted":false,"sending":false},"type":"micState","v":3}"#),
        ("internetQuality-v4", #"{"internetQuality":"high","type":"setInternetQuality","v":4}"#),
        ("quality-unknown", #"{"quality":"opus1000","type":"setQuality","v":1}"#),
        ("volume-string", #"{"type":"setVolume","v":1,"volume":"loud"}"#),
    ]
    return cases.map { name, payload in
        ControlRejectJSON(name: name, payload: payload, error: rejection(payload))
    }
}

func rejection(_ payload: String) -> String {
    do throws(ControlProtocolError) {
        _ = try ControlMessage.decode(payload: Data(payload.utf8))
        return "accepted"
    } catch {
        switch error {
        case .versionMismatch(let v): return "versionMismatch:\(v)"
        case .malformed: return "malformed"
        case .frameTooLarge(let n): return "frameTooLarge:\(n)"
        case .emptyFrame: return "emptyFrame"
        }
    }
}

// MARK: - Builders

func micJSON(_ d: MicDatagram, name: String) -> MicDatagramJSON {
    MicDatagramJSON(
        name: name, codec: Int(d.codec.rawValue), flags: Int(d.flags.rawValue), sequence: d.sequence,
        sampleTime: d.sampleTime, samplesPerFrame: d.samplesPerFrame, primaryCount: d.primaryCount,
        profile: Int(d.profile.rawValue),
        entries: d.entries.map {
            EntryJSON(offset: Int($0.offset), payload: hex($0.payload), frameSlots: $0.frameSlots, lowRate: $0.lowRate)
        },
        hex: hex(d.encoded()))
}

func keepaliveCases() -> [KeepaliveJSON] {
    var cases: [(String, Data)] = [
        ("plain", ReceiverKeepalive.encode([])),
        ("expensive", ReceiverKeepalive.encode(.expensivePath)),
    ]
    var short = ReceiverKeepalive.encode([])
    short.removeLast()
    var long = ReceiverKeepalive.encode([])
    long.append(0)
    var wrongMagic = ReceiverKeepalive.encode([])
    wrongMagic[3] = 0x41
    var otherFlags = ReceiverKeepalive.encode([])
    otherFlags[4] = 0xFE
    otherFlags[15] = 0x55
    cases += [("short", short), ("long", long), ("wrong-magic", wrongMagic), ("other-bits", otherFlags)]
    return cases.map { name, data in
        KeepaliveJSON(name: name, hex: hex(data), flags: ReceiverKeepalive.decode(data).map { Int($0.rawValue) })
    }
}

func micFrame(_ codec: AudioCodec, _ sequence: UInt32, bytes: Int, fill: UInt8, discontinuity: Bool = false) -> AudioPacket {
    AudioPacket(
        codec: codec, flags: discontinuity ? .discontinuity : [], sequence: sequence,
        sampleTime: UInt64(sequence) * UInt64(MicFormat.samplesPerFrame),
        payload: Data(repeating: fill, count: bytes))
}

func micPackerTraces() -> [MicPackerTraceJSON] {
    func run(name: String, profile: StreamProfile, frames: [(AudioPacket, Bool)]) -> MicPackerTraceJSON {
        var packer = MicPacker()
        packer.profile = profile
        let steps = frames.map { frame, muted in
            MicPackerStepJSON(frame: frameJSON(frame), muted: muted, output: packer.pack(frame, muted: muted).map(hex))
        }
        return MicPackerTraceJSON(name: name, profile: Int(profile.rawValue), steps: steps)
    }
    let start = UInt32.max - 2
    var lan: [(AudioPacket, Bool)] = []
    for i in 0..<8 {
        let frame = micFrame(.opus, start &+ UInt32(i), bytes: 50, fill: UInt8(i), discontinuity: i == 0)
        lan.append((frame, i == 5))
    }
    var wan: [(AudioPacket, Bool)] = []
    for i in 0..<9 {
        wan.append((micFrame(.opus, 100 + UInt32(i), bytes: 40, fill: UInt8(0x10 + i)), false))
    }
    // A codec change and a discontinuity in the middle of a WAN pair flush it.
    let mixed: [(AudioPacket, Bool)] = [
        (micFrame(.opus, 500, bytes: 40, fill: 1), false),
        (micFrame(.pcm16, 501, bytes: MicFormat.pcm16FrameBytes, fill: 2), false),
        (micFrame(.pcm16, 502, bytes: MicFormat.pcm16FrameBytes, fill: 3), true),
        (micFrame(.opus, 503, bytes: 40, fill: 4), false),
        (micFrame(.opus, 504, bytes: 40, fill: 5, discontinuity: true), false),
        (micFrame(.opus, 505, bytes: 40, fill: 6), false),
        (micFrame(.opus, 506, bytes: 40, fill: 7), false),
    ]
    // Large frames: copies stop at the 1200 B limit.
    var large: [(AudioPacket, Bool)] = []
    for i in 0..<5 {
        large.append((micFrame(.opus, 900 + UInt32(i), bytes: 380, fill: UInt8(i)), false))
    }
    return [
        run(name: "lan-opus", profile: .lan, frames: lan),
        run(name: "wan-opus", profile: .wan, frames: wan),
        run(name: "wan-mixed", profile: .wan, frames: mixed),
        run(name: "lan-large", profile: .lan, frames: large),
    ]
}

func micDatagramCases() -> [MicDatagramJSON] {
    var cases: [MicDatagramJSON] = []
    for trace in micPackerTraces() {
        for (stepIndex, step) in trace.steps.enumerated() {
            for (outIndex, out) in step.output.enumerated() {
                // swiftlint:disable:next force_try
                let decoded = try! MicDatagram.decode(unhex(out))
                cases.append(micJSON(decoded, name: "\(trace.name)-\(stepIndex)-\(outIndex)"))
            }
        }
    }
    return cases
}

func qualityData() -> (
    [StreamQualityJSON], [InternetQualityJSON], [EncodingJSON], [ProfileJSON], [DataRateJSON], [DecisionJSON],
    [PathClassifyJSON]
) {
    let qualities = StreamQuality.allCases.map {
        StreamQualityJSON(
            raw: $0.rawValue, codec: Int($0.codec.rawValue), opusBitrate: $0.opusBitrate,
            payloadBitrate: $0.payloadBitrate, displayName: $0.displayName)
    }
    let internet = InternetQuality.allCases.map {
        InternetQualityJSON(
            raw: $0.rawValue, quality: $0.quality.rawValue, displayName: $0.displayName,
            expectedMegabytesPerHour: $0.expectedMegabytesPerHour, menuName: $0.menuName)
    }
    var encodings: [(String, StreamEncoding)] = StreamQuality.allCases.map { ("lan-\($0.rawValue)", .lan($0)) }
    encodings += InternetQuality.allCases.map { ("wan-\($0.rawValue)", .wan($0)) }
    encodings += [
        ("opus96-10ms", StreamEncoding(quality: .opus96, frameSlots: 2)),
        ("pcm-forced-20ms", StreamEncoding(quality: .pcm, frameSlots: 4, copyBitrate: 24_000)),
    ]
    let encodingJSON = encodings.map { name, e in
        EncodingJSON(
            name: name, quality: e.quality.rawValue, frameSlots: e.frameSlots, copyBitrate: e.copyBitrate,
            displayName: e.displayName)
    }
    let profiles = StreamProfile.allCases.map { p in
        ProfileJSON(
            profile: Int(p.rawValue), displayName: p.displayName, statsName: p.statsName,
            keepaliveIntervalBits: p.keepaliveInterval.bitPattern, livenessTimeoutBits: p.livenessTimeout.bitPattern,
            jitter: JitterLatencyMode.allCases.map { ProfileJitterJSON(mode: $0.rawValue, config: configJSON(p.jitterConfig($0))) },
            micJitter: configJSON(.mic(p)),
            qualityNotes: InternetQuality.allCases.map { p.qualityNote(lan: .opus192, internet: $0) })
    }
    let paths: [StreamPath] = [.local, .tailscaleDirect, .tailscaleRelay, .tailscale, .internet]
    var rates: [DataRateJSON] = []
    for (name, encoding) in encodings {
        for profile in StreamProfile.allCases {
            for path in paths {
                let e = StreamDataRate.estimate(encoding, profile: profile, path: path)
                rates.append(
                    DataRateJSON(
                        encoding: name, profile: Int(profile.rawValue), path: path.rawValue,
                        datagramsPerSecondBits: e.datagramsPerSecond.bitPattern,
                        payloadBytesPerSecondBits: e.payloadBytesPerSecond.bitPattern,
                        wireBytesPerSecondBits: e.wireBytesPerSecond.bitPattern, largestDatagram: e.largestDatagram))
            }
        }
    }
    let kinds: [NetworkAddressKind?] = [nil, .loopback, .lan, .tailnet, .other]
    var decisions: [DecisionJSON] = []
    for kind in kinds {
        for host in [false, true] {
            for expensive in [false, true] {
                decisions.append(
                    DecisionJSON(
                        remoteKind: kind?.rawValue, targetIsHostName: host, expensive: expensive,
                        profile: Int(StreamProfile.decide(remoteKind: kind, targetIsHostName: host, phoneOnExpensivePath: expensive).rawValue)))
            }
        }
    }
    let tsPaths: [TailscaleStatus.Path?] = [nil, .direct, .relay, .unknown]
    var classified: [PathClassifyJSON] = []
    for kind in kinds {
        for ts in tsPaths {
            classified.append(
                PathClassifyJSON(
                    remoteKind: kind?.rawValue, tailscalePath: ts?.rawValue,
                    path: StreamPath.classify(remoteKind: kind, tailscalePath: ts).rawValue))
        }
    }
    return (qualities, internet, encodingJSON, profiles, rates, decisions, classified)
}

func protoGolden() -> ProtoGolden {
    let (qualities, internet, encodings, profiles, rates, decisions, classified) = qualityData()
    return ProtoGolden(
        keepalives: keepaliveCases(),
        micDatagrams: micDatagramCases(),
        micPackerTraces: micPackerTraces(),
        streamQualities: qualities, internetQualities: internet, encodings: encodings, profiles: profiles,
        dataRates: rates, decisions: decisions, pathClassifications: classified,
        control: controlCatalog().map { name, message, hasFloat in
            ControlJSON(name: name, payload: String(decoding: message.payload(), as: UTF8.self), hasFloat: hasFloat)
        },
        controlRejects: controlRejects(),
        connectFrame: hex(ControlMessage.connect.frame()))
}

// MARK: - Rust → Swift

func verifyProto(from path: String) throws -> Bool {
    let dump = try JSONDecoder().decode(RustProtoDump.self, from: Data(contentsOf: URL(fileURLWithPath: path)))
    var ok = true
    func fail(_ message: String) {
        ok = false
        print("MISMATCH \(message)")
    }
    for k in dump.keepalives {
        let decoded = ReceiverKeepalive.decode(unhex(k.hex)).map { Int($0.rawValue) }
        if decoded != k.flags { fail("keepalive \(k.name)") }
    }
    let sorted = JSONEncoder()
    sorted.outputFormatting = [.sortedKeys]
    for expected in dump.micDatagrams {
        do {
            let decoded = try MicDatagram.decode(unhex(expected.hex))
            let actual = micJSON(decoded, name: expected.name)
            if try sorted.encode(actual) != sorted.encode(expected) { fail("mic \(expected.name)") }
        } catch {
            fail("mic \(expected.name): \(error)")
        }
    }
    let catalog = Dictionary(uniqueKeysWithValues: controlCatalog().map { ($0.0, $0.1) })
    for message in dump.control {
        guard let expected = catalog[message.name] else {
            fail("control \(message.name): not in the Swift catalog")
            continue
        }
        do {
            let decoded = try ControlMessage.decode(payload: Data(message.payload.utf8))
            if decoded != expected { fail("control \(message.name): decodes to \(decoded)") }
        } catch {
            fail("control \(message.name): \(error)")
        }
    }
    if dump.control.count != catalog.count { fail("control: Rust sent \(dump.control.count) of \(catalog.count) messages") }
    print(
        ok
            ? "all \(dump.keepalives.count) keepalives, \(dump.micDatagrams.count) mic datagrams and "
                + "\(dump.control.count) control messages from Rust decode identically in Swift"
            : "FAILED")
    return ok
}
