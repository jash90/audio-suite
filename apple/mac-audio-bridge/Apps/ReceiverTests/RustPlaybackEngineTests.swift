// Runs the receiver's engine (SuiteCore) end to end without audio output:
// BridgeCore-encoded datagrams (the Mac sender's wire format) over loopback
// into the session's UDP socket, and the render block called directly into
// plain buffers (no AVAudioEngine, no audio session, nothing audible).
// Hostless unit tests of the `Receiver` scheme (iOS simulator); see
// docs/rust-engine.md.
//
// No `FakeMac` here: the engine runs with `source: .none`, so it opens no
// control connection to fake, and SuiteCore's testing variant (the only one
// with `FakeMac`) cannot be linked next to the app variant.
import AVFoundation
import BridgeCore
import Darwin
import Synchronization
import Testing

@Suite(.serialized)
struct RustPlaybackEngineTests {
    /// One 5 ms PCM16 stereo frame. 0x3030 reads the same in either byte
    /// order, so the expected level does not depend on the wire endianness.
    private static let level = Float(Int16(0x3030)) / 32768
    private static let payload = Data(repeating: 0x30, count: AudioFormat.pcm16FrameBytes)
    /// A second Mac's stream (or audio sent while playback is yielded), at a
    /// different level.
    private static let otherPayload = Data(repeating: 0x10, count: AudioFormat.pcm16FrameBytes)
    private static let otherLevel = Float(Int16(0x1010)) / 32768
    /// A third Mac's stream.
    private static let thirdPayload = Data(repeating: 0x20, count: AudioFormat.pcm16FrameBytes)
    private static let thirdLevel = Float(Int16(0x2020)) / 32768
    private static let firstTag: UInt32 = SourceTag.make(sourceID: "rust-engine-test-mac-a")
    private static let otherTag: UInt32 = SourceTag.make(sourceID: "rust-engine-test-mac-b")

    /// A started engine (its UDP socket bound).
    private static func startedEngine(_ name: String) throws -> RustPlaybackEngine {
        let engine = RustPlaybackEngine(receiverID: "rust-engine-\(name)", advertisedName: "Engine \(name)", latency: .low)
        try engine.start()
        return engine
    }

    @Test func rendersLoopbackAudioAndFeedsTheWatchdogCounters() throws {
        let engine = try Self.startedEngine("render")
        engine.restart()
        let sender = try LoopbackSender(port: try #require(engine.udpPort), ipv6: true)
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
        #expect(output.isAt(Self.level), "no audio after \(steps) render calls: \(engine.statsJSONLine() ?? "")")
        #expect(output.left[0] == output.right[0])
        #expect(engine.renderCallCount == steps)

        let stats = engine.jitterStats
        #expect(stats.received > 0, "\(engine.statsJSONLine() ?? "")")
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
        #expect(output.isAt(Self.level), "no audio after restart: \(engine.statsJSONLine() ?? "")")
    }

    /// Before `start` (or when it failed) the engine is inert, not a crash:
    /// the render block plays silence, every reading is zero, the mic and
    /// the gate are no-ops. Settings made meanwhile apply at the start.
    @Test func anUnstartedEngineRendersSilenceAndReadsZero() throws {
        let engine = RustPlaybackEngine(receiverID: "rust-engine-idle", advertisedName: "Engine idle", latency: .low)
        engine.setGateMode(.locked(Self.otherTag))
        engine.setExpensivePath(true)
        engine.setLatencyMode(.safe)
        let output = RenderTarget(frames: AudioFormat.samplesPerFrame)
        output.left.update(repeating: 1)
        output.right.update(repeating: 1)
        output.render(with: engine.makeRenderBlock())
        #expect(output.peak == 0)
        #expect(engine.udpPort == nil)
        #expect(engine.renderCallCount == 0)
        #expect(engine.jitterStats.received == 0)
        #expect(engine.playoutStream == nil)
        #expect(engine.statsJSONLine() == nil)
        #expect(engine.secondsSinceLastAudio() == nil)
        #expect(!engine.sendMic([Data([1, 2, 3])], toSource: Self.otherTag))
        engine.restart()
        engine.beginFadeOut()

        // The gate set before the start holds: only the other Mac plays.
        try engine.start()
        let port = try #require(engine.udpPort)
        let first = try LoopbackSender(port: port, ipv6: false)
        var firstStream = Stream(tag: Self.firstTag, payload: Self.payload)
        for _ in 0..<20 { first.send(firstStream.next()) }
        #expect(waitUntil { engine.statsJSONLine()?.contains("\"foreignDropped\":20,") == true })
        #expect(engine.jitterStats.received == 0)
        #expect(engine.statsJSONLine()?.contains("\"latencyMode\":\"safe\"") == true, "\(engine.statsJSONLine() ?? "")")
    }

    /// M4.4: the session no longer keeps the first Mac for good. Driven by
    /// the app's `SourceArbiter`, as `SourcesModel` does: the open gate
    /// adopts the first Mac (reported through `onSourceAdopted`); the user
    /// picks another Mac while the first still streams, and it plays; the
    /// user disconnects it, the gate reopens and adopts a third Mac; the
    /// user goes back to the first Mac, and it plays again. The mic follows
    /// the active Mac's flow.
    @Test func followsTheArbiterFromMacToMac() throws {
        let engine = try Self.startedEngine("gate")
        engine.restart()
        let adopted = Mutex<[UInt32]>([])
        engine.onSourceAdopted = { tag in adopted.withLock { $0.append(tag) } }
        let port = try #require(engine.udpPort)
        let macA = try LoopbackSender(port: port, ipv6: false)
        let macB = try LoopbackSender(port: port, ipv6: true)
        let macC = try LoopbackSender(port: port, ipv6: false)
        let output = RenderTarget(frames: AudioFormat.samplesPerFrame)
        let render = engine.makeRenderBlock()
        var streamA = Stream(tag: Self.firstTag, payload: Self.payload)
        var streamB = Stream(tag: Self.otherTag, payload: Self.otherPayload)
        let thirdTag: UInt32 = SourceTag.make(sourceID: "rust-engine-test-mac-c")
        var streamC = Stream(tag: thirdTag, payload: Self.thirdPayload)
        let (idA, idB) = ("rust-engine-test-mac-a", "rust-engine-test-mac-b")

        var arbiter = SourceArbiter()
        for (id, name) in [(idA, "Mac A"), (idB, "Mac B")] {
            arbiter.sourceSeen(id: id, name: name)
            arbiter.controlConnected(id: id)
            _ = arbiter.statusReceived(id: id, Self.status(id, name, streaming: false))
        }
        engine.setGateMode(arbiter.gateMode)
        #expect(arbiter.gateMode == .adoptAny(excluding: []))

        /// The given Macs stream; renders until `level` plays (up to 4 s).
        func play(_ macs: Set<Character>, until level: Float) -> Bool {
            for _ in 0..<800 {
                if macs.contains("A") { macA.send(streamA.next()) }
                if macs.contains("B") { macB.send(streamB.next()) }
                if macs.contains("C") { macC.send(streamC.next()) }
                usleep(5_000)
                output.render(with: render)
                if output.isAt(level) { return true }
            }
            return false
        }

        // Nothing is active: Mac A, heard first, is adopted; then its status
        // says it streams here and the arbiter makes it active.
        #expect(play(["A"], until: Self.level), "Mac A not adopted: \(engine.statsJSONLine() ?? "")")
        #expect(waitUntil { adopted.withLock { $0 } == [Self.firstTag] })
        arbiter.audioAdopted(tag: Self.firstTag)
        _ = arbiter.statusReceived(id: idA, Self.status(idA, "Mac A", streaming: true))
        engine.setGateMode(arbiter.gateMode)
        #expect(arbiter.activeID == idA)
        #expect(arbiter.gateMode == .locked(Self.firstTag))

        // The user picks Mac B while Mac A still streams: B plays.
        _ = arbiter.userConnect(id: idB)
        engine.setGateMode(arbiter.gateMode)
        #expect(arbiter.gateMode == .locked(Self.otherTag))
        #expect(play(["A", "B"], until: Self.otherLevel), "Mac B does not play: \(engine.statsJSONLine() ?? "")")
        #expect(adopted.withLock { $0 } == [Self.firstTag], "a Mac the arbiter let through is no adoption")

        // The mic goes back on the active Mac's flow only.
        #expect(engine.sendMic([Data("mic-b".utf8)], toSource: Self.otherTag))
        #expect(macB.receive(prefix: "mic") == Data("mic-b".utf8))
        #expect(macA.receive(prefix: "mic", timeout: 0.2) == nil)
        #expect(!engine.sendMic([Data("mic-x".utf8)], toSource: 0x5555_5555))

        // The user disconnects Mac B: the gate reopens (without A and B,
        // which the user turned away), and Mac C, starting now, is adopted.
        _ = arbiter.userDisconnect(id: idB)
        engine.setGateMode(arbiter.gateMode)
        #expect(arbiter.gateMode == .adoptAny(excluding: [Self.firstTag, Self.otherTag]))
        #expect(play(["A", "B", "C"], until: Self.thirdLevel), "the gate did not reopen: \(engine.statsJSONLine() ?? "")")
        #expect(waitUntil { adopted.withLock { $0 } == [Self.firstTag, thirdTag] })
        arbiter.audioAdopted(tag: thirdTag)
        engine.setGateMode(arbiter.gateMode)
        #expect(arbiter.gateMode == .locked(thirdTag))

        // Back to Mac A, the first one, which the old session kept for good.
        _ = arbiter.userConnect(id: idA)
        engine.setGateMode(arbiter.gateMode)
        #expect(arbiter.gateMode == .locked(Self.firstTag))
        #expect(play(["A", "B", "C"], until: Self.level), "Mac A does not play again: \(engine.statsJSONLine() ?? "")")
    }

    /// #19 on this engine: while playback is yielded to another app the
    /// audio engine is stopped (no render calls) but the Mac's datagrams
    /// keep arriving. The resume (`AudioOutput.start` → `restart`) must not
    /// play that backlog, and the watchdog, reset on resume as
    /// `PlaybackController` does, must not take the yielded time for a stall.
    @Test func resumeAfterYieldPlaysFreshAudioWithoutAStall() throws {
        let engine = try Self.startedEngine("yield")
        engine.restart()
        let sender = try LoopbackSender(port: try #require(engine.udpPort), ipv6: false)
        let output = RenderTarget(frames: AudioFormat.samplesPerFrame)
        let render = engine.makeRenderBlock()
        var stream = Stream(tag: Self.firstTag, payload: Self.payload)
        var watchdog = PlaybackWatchdog()
        let clock = ContinuousClock()
        let started = clock.now
        func seconds() -> TimeInterval {
            let elapsed = clock.now - started
            return TimeInterval(elapsed.components.seconds) + TimeInterval(elapsed.components.attoseconds) / 1e18
        }
        var restarts = 0
        func supervise() {
            let stats = engine.jitterStats
            let verdict = watchdog.evaluate(
                now: seconds(), received: stats.received, played: stats.played, renderCalls: engine.renderCallCount)
            if case .restart = verdict { restarts += 1 }
        }

        var steps = 0
        while steps < 800, !output.isAt(Self.level) {
            sender.send(stream.next())
            usleep(5_000)
            output.render(with: render)
            if steps % 50 == 0 { supervise() }
            steps += 1
        }
        #expect(output.isAt(Self.level), "\(engine.statsJSONLine() ?? "")")

        // Yielded: the engine fades out and stops rendering; the watchdog is
        // not fed; 1.5 s of other audio arrives meanwhile.
        engine.beginFadeOut()
        output.render(with: render)
        var yielded = Stream(tag: Self.firstTag, payload: Self.otherPayload, startingAt: stream.sequence)
        for _ in 0..<300 {
            sender.send(yielded.next())
            usleep(5_000)
        }
        let sent = steps + 300
        #expect(waitUntil { engine.jitterStats.received >= sent }, "\(engine.statsJSONLine() ?? "")")

        // Resume: what PlaybackController and AudioOutput do.
        watchdog.reset()
        engine.restart()
        stream = Stream(tag: Self.firstTag, payload: Self.payload, startingAt: yielded.sequence)
        var heardBacklog = false
        steps = 0
        while steps < 800, !output.isAt(Self.level) {
            sender.send(stream.next())
            usleep(5_000)
            output.render(with: render)
            if output.left.contains(where: { abs($0 - Self.otherLevel) < 1e-4 }) { heardBacklog = true }
            if steps % 50 == 0 { supervise() }
            steps += 1
        }
        #expect(output.isAt(Self.level), "no audio after the resume: \(engine.statsJSONLine() ?? "")")
        #expect(!heardBacklog, "the audio received while yielded was played")
        supervise()
        #expect(restarts == 0)
    }

    /// A stats tick costs ONE full `stats()` call however many readings it
    /// takes (jitter, concealment, stream, network counters), and a
    /// supervision read right after it reuses that snapshot. Reads outside a
    /// tick stay live. (The old code made one full call per reading.)
    @Test func aStatsTickMakesOneFullCall() throws {
        let engine = try Self.startedEngine("stats")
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
        var engine: RustPlaybackEngine? = try Self.startedEngine("lifetime")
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

    private static func status(_ id: String, _ name: String, streaming: Bool) -> SourceStatus {
        SourceStatus(
            sourceID: id, name: name, sourceTag: SourceTag.make(sourceID: id), driverInstalled: true,
            outputIsOurs: streaming, streamingToYou: streaming, streamingTo: streaming ? "iPhone" : nil,
            audioPlaying: streaming, outputDeviceName: nil, volume: 1, muted: false, quality: .opus192,
            usedBy: nil, problem: nil)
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
    /// The next frame's sequence number.
    private(set) var sequence: UInt32

    init(tag: UInt32, payload: Data, startingAt sequence: UInt32 = 0) {
        self.tag = tag
        self.payload = payload
        self.sequence = sequence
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

/// A UDP socket sending to `127.0.0.1:port` or `[::1]:port`, like a Mac's
/// audio socket (it also reads what comes back on that flow).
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

    /// The next datagram that comes back starting with `prefix` (keepalives
    /// are skipped), or nil after `timeout` seconds.
    func receive(prefix: String, timeout: TimeInterval = 5) -> Data? {
        let deadline = Date().addingTimeInterval(timeout)
        var buffer = [UInt8](repeating: 0, count: 2048)
        var wait = timeval(tv_sec: 0, tv_usec: 20_000)
        setsockopt(socket, SOL_SOCKET, SO_RCVTIMEO, &wait, socklen_t(MemoryLayout<timeval>.size))
        while Date() < deadline {
            let count = recv(socket, &buffer, buffer.count, 0)
            guard count > 0 else { continue }
            let data = Data(buffer[0..<count])
            if data.starts(with: Data(prefix.utf8)) { return data }
        }
        return nil
    }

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
