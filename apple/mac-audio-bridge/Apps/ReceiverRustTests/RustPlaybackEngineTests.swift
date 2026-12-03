// Runs the Rust engine end to end without audio output: BridgeCore-encoded
// datagrams (the Mac sender's wire format) over loopback into SuiteCore's
// UDP socket, and the render block called directly into plain buffers (no
// AVAudioEngine, no audio session, nothing audible). Hostless unit tests of
// the opt-in `ReceiverRust` target (scheme `Receiver-Rust`, Debug, iOS
// simulator); see docs/rust-engine.md.
//
// No `FakeMac` here: the engine runs with `source: .none`, so it opens no
// control connection to fake, and SuiteCore's testing variant (the only one
// with `FakeMac`) cannot be linked next to the app variant.
#if SUITECORE && DEBUG
import AVFoundation
import BridgeCore
import Darwin
import Testing

@Suite(.serialized)
struct RustPlaybackEngineTests {
    /// One 5 ms PCM16 stereo frame. 0x3030 reads the same in either byte
    /// order, so the expected level does not depend on the wire endianness.
    private static let level = Float(Int16(0x3030)) / 32768
    private static let payload = Data(repeating: 0x30, count: AudioFormat.pcm16FrameBytes)
    /// A second Mac's stream, at a different level.
    private static let otherPayload = Data(repeating: 0x10, count: AudioFormat.pcm16FrameBytes)
    private static let otherLevel = Float(Int16(0x1010)) / 32768
    private static let firstTag: UInt32 = 0x1111_1111
    private static let otherTag: UInt32 = 0x2222_2222

    @Test func rendersLoopbackAudioAndFeedsTheWatchdogCounters() throws {
        let engine = try RustPlaybackEngine(
            receiverID: "rust-engine-test", advertisedName: "Rust engine test", latency: .low)
        engine.restart()
        let sender = try LoopbackSender(port: engine.udpPort, ipv6: true)
        let output = RenderTarget(frames: AudioFormat.samplesPerFrame)
        let render = engine.makeRenderBlock()
        var stream = Stream(tag: Self.firstTag, payload: Self.payload)

        func step() {
            sender.send(stream.next())
            usleep(5_000)
            output.render(with: render)
        }

        // Up to 4 s (a loaded host) for the session to adopt the sender,
        // buffer and fade in.
        var steps = 0
        while steps < 800, !output.isAt(Self.level) {
            step()
            steps += 1
        }
        #expect(output.isAt(Self.level), "no audio after \(steps) render calls: \(engine.statsJSONLine())")
        #expect(output.left[0] == output.right[0])
        #expect(engine.renderCallCount == steps)

        let stats = engine.jitterStats
        #expect(stats.received > 0, "\(engine.statsJSONLine())")
        #expect(stats.played > 0)
        #expect(engine.playoutStream == PlayoutStream(codec: .pcm16, payloadBytes: AudioFormat.pcm16FrameBytes))

        // The fade-out reaches silence within 10 ms and stays there.
        engine.beginFadeOut()
        for _ in 0..<4 { step() }
        #expect(output.peak == 0)

        // `restart` clears it: audio comes back.
        engine.restart()
        steps = 0
        while steps < 800, !output.isAt(Self.level) {
            step()
            steps += 1
        }
        #expect(output.isAt(Self.level), "no audio after restart: \(engine.statsJSONLine())")
    }

    /// The session locks onto the first stream it hears and has no API to
    /// reopen the gate: a second Mac (another source tag) is dropped for
    /// the engine's lifetime, even after the first one stops.
    @Test func keepsTheFirstSenderAndDropsAnother() throws {
        let engine = try RustPlaybackEngine(
            receiverID: "rust-engine-gate-test", advertisedName: "Rust gate test", latency: .low)
        engine.restart()
        let first = try LoopbackSender(port: engine.udpPort, ipv6: false)
        let other = try LoopbackSender(port: engine.udpPort, ipv6: true)
        let output = RenderTarget(frames: AudioFormat.samplesPerFrame)
        let render = engine.makeRenderBlock()
        var firstStream = Stream(tag: Self.firstTag, payload: Self.payload)
        var otherStream = Stream(tag: Self.otherTag, payload: Self.otherPayload)

        var steps = 0
        while steps < 800, !output.isAt(Self.level) {
            first.send(firstStream.next())
            usleep(5_000)
            output.render(with: render)
            steps += 1
        }
        #expect(output.isAt(Self.level), "first sender not adopted: \(engine.statsJSONLine())")

        // The first Mac goes quiet: wait until every datagram it sent has
        // landed (one frame each); then another one streams for 1 s.
        #expect(waitUntil { engine.jitterStats.received == steps }, "\(engine.statsJSONLine())")
        let receivedBefore = engine.jitterStats.received
        var heardOther = false
        for _ in 0..<200 {
            other.send(otherStream.next())
            usleep(5_000)
            output.render(with: render)
            if output.isAt(Self.otherLevel) { heardOther = true }
        }
        #expect(!heardOther)
        // Every datagram of the other Mac lands in the gate's drop count,
        // and none in the jitter buffer.
        #expect(waitUntil { engine.statsJSONLine().contains("\"foreignDropped\":200,") }, "\(engine.statsJSONLine())")
        #expect(engine.jitterStats.received == receivedBefore, "\(engine.statsJSONLine())")
    }

    /// A stats tick costs ONE full `stats()` call however many readings it
    /// takes (jitter, concealment, stream, network counters), and a
    /// supervision read right after it reuses that snapshot. Reads outside a
    /// tick stay live. (The old code made one full call per reading.)
    @Test func aStatsTickMakesOneFullCall() throws {
        let engine = try RustPlaybackEngine(
            receiverID: "rust-engine-stats-test", advertisedName: "Rust stats test", latency: .low)
        let before = engine.fullStatsCalls

        // What `ReceiverModel.refreshStats` reads in one tick.
        engine.withStatsSnapshot(maxAge: .zero) {
            _ = engine.jitterStats
            _ = engine.concealmentStats
            _ = engine.playoutStream
            _ = engine.stats()
        }
        #expect(engine.fullStatsCalls - before == 1)

        // Supervision inside the freshness window: no further call.
        let supervised = engine.withStatsSnapshot(maxAge: .seconds(60)) { engine.jitterStats }
        #expect(engine.fullStatsCalls - before == 1)
        #expect(supervised.received == 0)

        // Too old for `maxAge: .zero`: a new snapshot.
        engine.withStatsSnapshot(maxAge: .zero) { _ = engine.jitterStats }
        #expect(engine.fullStatsCalls - before == 2)

        // A nested scope shares the outer snapshot; reads outside are live.
        engine.withStatsSnapshot(maxAge: .zero) {
            engine.withStatsSnapshot(maxAge: .zero) { _ = engine.jitterStats }
            _ = engine.concealmentStats
        }
        #expect(engine.fullStatsCalls - before == 3)
        _ = engine.jitterStats
        _ = engine.jitterStats
        #expect(engine.fullStatsCalls - before == 5)
    }

    /// The render block owns the renderer: released after the engine, as
    /// an `AVAudioSourceNode` may be, it still renders, and the renderer
    /// goes away only with the last block.
    @Test func renderBlockKeepsTheRendererAlive() throws {
        var engine: RustPlaybackEngine? = try RustPlaybackEngine(
            receiverID: "rust-engine-lifetime-test", advertisedName: "Rust lifetime test", latency: .low)
        weak var renderer = engine?.render.renderer
        var render = engine?.makeRenderBlock()
        engine = nil
        #expect(renderer != nil)

        let output = RenderTarget(frames: AudioFormat.samplesPerFrame)
        output.left.update(repeating: 1)
        output.right.update(repeating: 1)
        output.render(with: try #require(render))
        #expect(output.peak == 0)

        render = nil
        #expect(renderer == nil)
    }
}

/// Polls `condition` every 10 ms for up to `timeout` seconds (a loaded
/// host delays the receive thread).
private func waitUntil(timeout: TimeInterval = 5, _ condition: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(timeout)
    while !condition() {
        if Date() >= deadline { return false }
        usleep(10_000)
    }
    return true
}

@Suite(.serialized) @MainActor struct RustServiceAdvertiserTests {
    /// The DNSServiceRegister callback reaches the advertiser (registered
    /// name, `.advertising`), and `stop` ends it. Registers a unique name
    /// on an unused port for a moment; nothing listens there.
    @Test func registersAndStops() async {
        let advertiser = RustServiceAdvertiser()
        let name = "RustAdvertiserTest \(UInt32.random(in: 0...UInt32.max))"
        advertiser.start(name: name, port: 49_999)
        let advertisement = ReceiverAdvertisement.shared
        let deadline = Date().addingTimeInterval(10)
        while advertisement.status != .advertising, Date() < deadline {
            try? await Task.sleep(for: .milliseconds(20))
        }
        #expect(advertisement.status == .advertising)
        #expect(advertisement.registeredName == name)
        #expect(advertisement.port == 49_999)
        advertiser.stop()
        #expect(advertisement.status == .starting)
        #expect(advertisement.registeredName == nil)
    }

    /// `stop` deregisters and a new `start` registers again, also when it
    /// follows at once (the earlier registration's callbacks are ignored).
    /// A registration left behind would make Bonjour rename the next one.
    @Test func stopThenStartRegistersTheSameNameAgain() async {
        let advertiser = RustServiceAdvertiser()
        let name = "RustAdvertiserTest \(UInt32.random(in: 0...UInt32.max))"
        advertiser.start(name: name, port: 49_999)
        advertiser.stop()
        advertiser.start(name: name, port: 49_999)
        #expect(await advertised(name))
        advertiser.stop()
        advertiser.start(name: name, port: 49_998)
        #expect(await advertised(name))
        #expect(ReceiverAdvertisement.shared.port == 49_998)
        advertiser.stop()
    }

    /// Releasing the advertiser ends its registration: a new one gets the
    /// same name instead of a Bonjour rename.
    @Test func releasingTheAdvertiserDeregisters() async {
        let name = "RustAdvertiserTest \(UInt32.random(in: 0...UInt32.max))"
        var first: RustServiceAdvertiser? = RustServiceAdvertiser()
        first?.start(name: name, port: 49_999)
        #expect(await advertised(name))
        first = nil

        let second = RustServiceAdvertiser()
        second.start(name: name, port: 49_999)
        #expect(await advertised(name))
        second.stop()
    }

    /// Waits up to 10 s for `.advertising`, then reports whether `name` is
    /// the registered name.
    private func advertised(_ name: String) async -> Bool {
        let advertisement = ReceiverAdvertisement.shared
        let deadline = Date().addingTimeInterval(10)
        while advertisement.status != .advertising, Date() < deadline {
            try? await Task.sleep(for: .milliseconds(20))
        }
        return advertisement.status == .advertising && advertisement.registeredName == name
    }

    /// A failed Bonjour registration is retried after 1, 2, 4, 8 and 16 s,
    /// then every 30 s for as long as the advertiser runs.
    @Test func retryBackoffDoublesThenStaysAt30Seconds() {
        let delays = (0..<8).map { RustServiceAdvertiser.retryDelay(attempt: $0) }
        #expect(delays == [1, 2, 4, 8, 16, 30, 30, 30])
        #expect(RustServiceAdvertiser.retryDelay(attempt: 1_000) == 30)
    }
}

/// Consecutive PCM16 frames of one Mac (source tag), encoded as the sender
/// does.
private struct Stream {
    let tag: UInt32
    let payload: Data
    private var sequence: UInt32 = 0

    init(tag: UInt32, payload: Data) {
        self.tag = tag
        self.payload = payload
    }

    mutating func next() -> Data {
        let packet = AudioPacket(
            codec: .pcm16, sequence: sequence,
            sampleTime: UInt64(sequence) * UInt64(AudioFormat.samplesPerFrame), payload: payload)
        sequence &+= 1
        return AudioDatagram(primary: packet, redundant: [], source: tag).encoded()
    }
}

/// Two deinterleaved Float32 channels behind an `AudioBufferList`, like the
/// `AVAudioSourceNode` hands the render block. Zeroed, not NaN: the reverted
/// first version of this test filled them with NaN, so its "no audio yet"
/// loop condition (`peak < level`) was false from the start, the loop never
/// ran, and no datagram was ever sent (hence `received == 0`).
private final class RenderTarget {
    let left: UnsafeMutableBufferPointer<Float>
    let right: UnsafeMutableBufferPointer<Float>
    private let list: UnsafeMutableAudioBufferListPointer
    private let frames: Int

    init(frames: Int) {
        self.frames = frames
        left = .allocate(capacity: frames)
        right = .allocate(capacity: frames)
        left.initialize(repeating: 0)
        right.initialize(repeating: 0)
        list = AudioBufferList.allocate(maximumBuffers: 2)
        let bytes = UInt32(frames * MemoryLayout<Float>.size)
        list[0] = AudioBuffer(mNumberChannels: 1, mDataByteSize: bytes, mData: UnsafeMutableRawPointer(left.baseAddress))
        list[1] = AudioBuffer(mNumberChannels: 1, mDataByteSize: bytes, mData: UnsafeMutableRawPointer(right.baseAddress))
    }

    deinit {
        left.deallocate()
        right.deallocate()
        free(list.unsafeMutablePointer)
    }

    /// Largest absolute sample of the last render (NaN counts as infinite).
    var peak: Float {
        var result: Float = 0
        for sample in left where !(abs(sample) <= result) { result = sample.isNaN ? .infinity : abs(sample) }
        for sample in right where !(abs(sample) <= result) { result = sample.isNaN ? .infinity : abs(sample) }
        return result
    }

    /// Every sample of the last render on both channels is `level`.
    func isAt(_ level: Float) -> Bool {
        left.allSatisfy { abs($0 - level) < 1e-4 } && right.allSatisfy { abs($0 - level) < 1e-4 }
    }

    func render(with block: AVAudioSourceNodeRenderBlock) {
        var silence = ObjCBool(false)
        var time = AudioTimeStamp()
        _ = block(&silence, &time, AVAudioFrameCount(frames), list.unsafeMutablePointer)
    }
}

/// A UDP socket sending to `127.0.0.1:port` or `[::1]:port`.
private final class LoopbackSender {
    private let socket: Int32
    private var storage = sockaddr_storage()
    private let length: socklen_t

    init(port: UInt16, ipv6: Bool) throws {
        socket = Darwin.socket(ipv6 ? AF_INET6 : AF_INET, SOCK_DGRAM, 0)
        guard socket >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        if ipv6 {
            var address = sockaddr_in6()
            address.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
            address.sin6_family = sa_family_t(AF_INET6)
            address.sin6_port = port.bigEndian
            address.sin6_addr = in6addr_loopback
            length = socklen_t(MemoryLayout<sockaddr_in6>.size)
            withUnsafeMutableBytes(of: &storage) { $0.copyBytes(from: withUnsafeBytes(of: address) { Array($0) }) }
        } else {
            var address = sockaddr_in()
            address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            address.sin_family = sa_family_t(AF_INET)
            address.sin_port = port.bigEndian
            address.sin_addr.s_addr = inet_addr("127.0.0.1")
            length = socklen_t(MemoryLayout<sockaddr_in>.size)
            withUnsafeMutableBytes(of: &storage) { $0.copyBytes(from: withUnsafeBytes(of: address) { Array($0) }) }
        }
    }

    deinit { close(socket) }

    func send(_ data: Data) {
        let length = length
        _ = data.withUnsafeBytes { bytes in
            withUnsafePointer(to: &storage) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    sendto(socket, bytes.baseAddress, bytes.count, 0, $0, length)
                }
            }
        }
    }
}
#endif
