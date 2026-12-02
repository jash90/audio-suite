// The Rust engine for A/B tests against the Swift one: Debug builds of the
// `ReceiverRust` target only (see docs/rust-engine.md). The default
// `Receiver` target and every release build compile this file to nothing.
#if SUITECORE && DEBUG
import AVFoundation
import BridgeCore
import dnssd
import Foundation
import os
import SuiteCore

/// Plays through SuiteCore (`crates/suite-ffi`): its `Receiver`
/// owns the UDP socket, the jitter buffer, the Opus decoder and the playout
/// reader, and `AudioOutput`'s render block pulls it with
/// `suite_ffi_render`. Swift keeps the session, the `AVAudioEngine`, the
/// interruption / route handling (`PlaybackController`, `AudioFocusPolicy`)
/// and the watchdog: the session runs with `watchdog: false`, and the
/// app's `PlaybackWatchdog` is fed with this engine's counters, so both A/B
/// arms share one restart policy.
///
/// SuiteCore and BridgeCore both define `StreamQuality`, `StreamProfile`
/// and `StreamPath`, so SuiteCore types are qualified here and SuiteCore is
/// imported nowhere else.
///
/// What the Rust session does not do (yet): follow the source arbiter, the
/// phone mic, and the voice traffic class on its socket. Its gate locks onto
/// the first stream (source tag) it hears, and SuiteCore has no call to
/// reopen it, so every other tag is dropped for the engine's lifetime (the
/// app's launch). The Swift engine's gate locks the same way, but
/// `SourcesModel` re-sets it from the arbiter. The control connections stay
/// in `SourcesModel` (`SourceTarget.none`).
final class RustPlaybackEngine: PlaybackEngine, @unchecked Sendable {
    private let receiver: SuiteCore.Receiver
    /// The renderer and its `suite_ffi_render` handle. Every render block
    /// holds it too, so the renderer outlives any `AVAudioSourceNode` that
    /// can still call the block, whoever releases this engine first.
    let render: RenderHandle

    /// Binds the UDP socket (49000, else any port; see `udpPort`) and starts
    /// the session's keepalive and event threads.
    init(receiverID: String, advertisedName: String, latency: JitterLatencyMode) throws {
        var config = defaultReceiverConfig(receiverId: receiverID, advertisedName: advertisedName)
        config.latency = Self.latencyMode(latency)
        config.watchdog = false
        config.source = .none
        receiver = try SuiteCore.Receiver.start(config: config, listener: RustEventLogger())
        render = RenderHandle(receiver.renderer())
    }

    deinit {
        receiver.stop()
    }

    /// The bound UDP port, advertised as `_macaudiobridge._udp`.
    var udpPort: UInt16 { receiver.udpPort() }

    /// SuiteCore's version string, for the log.
    static var version: String { engineVersion() }

    /// Full `receiver.stats()` calls made so far (each takes the UDP and
    /// jitter-buffer mutexes the render thread's `pop` uses).
    var fullStatsCalls: Int { statsLock.withLock { fullCalls } }

    private let statsLock = NSLock()
    private var fullCalls = 0
    /// Set while `withStatsSnapshot` runs: every read returns it.
    private var pinned: SuiteCore.ReceiverStats?
    private var latest: (stats: SuiteCore.ReceiverStats, at: ContinuousClock.Instant)?

    /// The pinned snapshot inside `withStatsSnapshot`, else a fresh full call.
    func stats() -> SuiteCore.ReceiverStats {
        if let pinned = statsLock.withLock({ pinned }) { return pinned }
        return fetchStats()
    }

    private func fetchStats() -> SuiteCore.ReceiverStats {
        statsLock.withLock { fullCalls += 1 }
        return receiver.stats()
    }

    /// Serves every `stats()` / `jitterStats` / `concealmentStats` /
    /// `playoutStream` read inside `body` from ONE snapshot: the one taken
    /// at most `maxAge` ago, else a new one. Nested calls share the
    /// outer snapshot. Called from the main actor.
    func withStatsSnapshot<T>(maxAge: Duration = .zero, _ body: () throws -> T) rethrows -> T {
        if statsLock.withLock({ pinned != nil }) { return try body() }
        let snapshot: SuiteCore.ReceiverStats
        if maxAge > .zero, let reusable = statsLock.withLock({ latest }),
            ContinuousClock.now - reusable.at <= maxAge
        {
            snapshot = reusable.stats
        } else {
            let taken = ContinuousClock.now
            snapshot = fetchStats()
            statsLock.withLock { latest = (snapshot, taken) }
        }
        statsLock.withLock { pinned = snapshot }
        defer { statsLock.withLock { pinned = nil } }
        return try body()
    }

    /// One JSON stats line (desktop receiver keys, `"engine": "rust"`).
    /// Starts new windows for the per-line maxima: call it at 1 Hz only.
    func statsJSONLine() -> String { receiver.statsJsonLine() }

    func setLatencyMode(_ mode: JitterLatencyMode) {
        receiver.setLatencyMode(mode: Self.latencyMode(mode))
    }

    // MARK: - PlaybackEngine

    /// Holds `render` (and so the renderer) for the block's lifetime. On the
    /// render thread it only reads the handle: no UniFFI call runs there.
    func makeRenderBlock() -> AVAudioSourceNodeRenderBlock {
        let render = render
        return { _, _, frameCount, audioBufferList in
            let handle = render.value
            let buffers = UnsafeMutableAudioBufferListPointer(audioBufferList)
            let sampleSize = UInt32(MemoryLayout<Float>.size)
            if buffers.count >= 2 {
                guard let left = buffers[0].mData, let right = buffers[1].mData else { return noErr }
                let capacity = min(buffers[0].mDataByteSize, buffers[1].mDataByteSize) / sampleSize
                _ = suite_ffi_render(
                    handle, left.assumingMemoryBound(to: Float.self), right.assumingMemoryBound(to: Float.self),
                    min(frameCount, capacity))
            } else if buffers.count == 1, let interleaved = buffers[0].mData {
                let capacity = buffers[0].mDataByteSize / (2 * sampleSize)
                _ = suite_ffi_render(
                    handle, interleaved.assumingMemoryBound(to: Float.self), nil, min(frameCount, capacity))
            }
            return noErr
        }
    }

    func restart() {
        render.renderer.restart()
    }

    func beginFadeOut() {
        render.renderer.beginFadeOut()
    }

    var renderCallCount: Int { Int(clamping: render.renderer.renderCalls()) }

    var partiallyPlayedFrames: Double { render.renderer.partiallyPlayedFrames() }

    var jitterStats: JitterBufferStats { Self.jitterStats(stats()) }

    var concealmentStats: ConcealmentStats { Self.concealmentStats(stats()) }

    var playoutStream: PlayoutStream? { Self.playoutStream(stats()) }

    func setOutputLatency(ioBuffer: TimeInterval, output: TimeInterval) {
        render.renderer.setOutputLatency(ioBufferMs: ioBuffer * 1000, outputLatencyMs: output * 1000)
    }

    // MARK: - Mapping to the BridgeCore types the UI and the watchdog read

    static func jitterStats(_ stats: SuiteCore.ReceiverStats) -> JitterBufferStats {
        var result = JitterBufferStats()
        result.received = Int(clamping: stats.received)
        result.redundantReceived = Int(clamping: stats.redundantReceived)
        result.played = Int(clamping: stats.played)
        result.recovered = Int(clamping: stats.recovered)
        result.lost = Int(clamping: stats.lost)
        result.late = Int(clamping: stats.late)
        result.duplicates = Int(clamping: stats.duplicates)
        result.overflowDropped = Int(clamping: stats.overflowDropped)
        result.trimmed = Int(clamping: stats.trimmed)
        result.underruns = Int(clamping: stats.underruns)
        result.underrunFrames = Int(clamping: stats.underrunFrames)
        result.waitFrames = Int(clamping: stats.waitFrames)
        result.rebuffers = Int(clamping: stats.rebuffers)
        result.bufferingPops = Int(clamping: stats.bufferingPops)
        result.depthFrames = Int(clamping: stats.depthFrames)
        result.targetFrames = Int(clamping: stats.targetFrames)
        result.jitterSeconds = stats.jitterMs / 1000
        result.delayP50Seconds = stats.delayP50Ms / 1000
        result.delayP95Seconds = stats.delayP95Ms / 1000
        result.delayP99Seconds = stats.delayP99Ms / 1000
        result.delayMaxSeconds = stats.delayMaxMs / 1000
        return result
    }

    static func concealmentStats(_ stats: SuiteCore.ReceiverStats) -> ConcealmentStats {
        var result = ConcealmentStats()
        result.concealedFrames = Int(clamping: stats.concealedFrames)
        result.concealments = Int(clamping: stats.concealments)
        result.fadeOuts = Int(clamping: stats.fadeOuts)
        result.fadeIns = Int(clamping: stats.fadeIns)
        result.crossfades = Int(clamping: stats.crossfades)
        result.opusPlcFrames = Int(clamping: stats.opusPlcFrames)
        result.decodeErrors = Int(clamping: stats.decodeErrors)
        return result
    }

    static func playoutStream(_ stats: SuiteCore.ReceiverStats) -> PlayoutStream? {
        guard let codec = stats.codec else { return nil }
        let audioCodec: BridgeCore.AudioCodec = switch codec {
        case .pcm16: .pcm16
        case .opus: .opus
        }
        return PlayoutStream(
            codec: audioCodec, payloadBytes: Int(stats.payloadBytes),
            frameSlots: max(1, Int(stats.codecFrameMs) / AudioFormat.frameDurationMs))
    }

    static func networkKind(_ kind: SuiteCore.NetworkKind?) -> NetworkAddressKind? {
        switch kind {
        case .loopback: .loopback
        case .lan: .lan
        case .tailnet: .tailnet
        case .other: .other
        case nil: nil
        }
    }

    private static func latencyMode(_ mode: JitterLatencyMode) -> SuiteCore.LatencyMode {
        switch mode {
        case .low: .low
        case .balanced: .balanced
        case .safe: .safe
        }
    }
}

/// The Rust renderer plus the raw `suite_ffi_render` handle, which is
/// valid only while `renderer` is alive: whoever holds this keeps it so.
final class RenderHandle: Sendable {
    let renderer: SuiteCore.Renderer
    let value: UInt64

    init(_ renderer: SuiteCore.Renderer) {
        self.renderer = renderer
        value = renderer.renderHandle()
    }
}

/// Logs the session's events. Called on the session's event thread.
private final class RustEventLogger: SuiteCore.ReceiverListener {
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "rust-engine")

    func onEvent(event: SuiteCore.ReceiverEvent) {
        switch event {
        case .senderChanged(let address):
            logger.notice("rust engine: sender changed (\(address == nil ? "none" : "adopted", privacy: .public))")
        case .codecChanged(let codec, let frameMs, let payloadBytes):
            logger.notice("rust engine: codec \(String(describing: codec), privacy: .public), \(frameMs) ms, \(payloadBytes) B")
        case .audioStalled(let reason):
            // Not expected with `watchdog: false`; the app's watchdog acts.
            logger.warning("rust engine: stall reported (\(String(describing: reason), privacy: .public))")
        case .error(let message):
            logger.error("rust engine: \(message, privacy: .public)")
        default:
            break
        }
    }
}

/// Registers `_macaudiobridge._udp` on the Rust engine's UDP port with
/// `DNSServiceRegister` (an `NWListener` can only advertise its own port)
/// and reports the state to `ReceiverAdvertisement`, like `UDPReceiver`
/// does for its listener. Same instance name and TXT record as the Swift
/// path. Callbacks arrive on the main queue.
///
/// A failed registration (at the call or later in the callback, e.g. the
/// daemon restarted, or Local Network access granted only later) is retried
/// after 1, 2, 4, 8 and 16 s, then every 30 s until it succeeds or `stop`
/// cancels it, as `UDPReceiver` recreates a failed listener for as long as
/// it runs. A success resets the backoff. Without the retry the Mac could
/// not find the phone until the app was reopened.
@MainActor
final class RustServiceAdvertiser {
    /// Delay before retry `attempt` (0-based): 1, 2, 4, 8, 16 s, then 30 s
    /// for every later one.
    nonisolated static func retryDelay(attempt: Int) -> TimeInterval {
        min(30, TimeInterval(1 << min(attempt, 5)))
    }

    /// The live registration; releasing it deregisters the service.
    private var service: ServiceRegistration?
    private var registration: (name: String, port: UInt16)?
    /// Identifies each `DNSServiceRegister` call, so a callback reported for
    /// an earlier registration (after `stop`, a retry or a new `start`) is
    /// ignored.
    private var lastToken: UInt64 = 0
    private var retryAttempt = 0
    private var pendingRetry: PendingRetry?
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "rust-engine")

    /// Cancels a pending retry; releasing `service` ends the registration
    /// (`ServiceRegistration.deinit`). Like `stop`, without touching
    /// `ReceiverAdvertisement`.
    deinit {
        pendingRetry?.cancel()
    }

    /// Registers `name` on `port`; failures are reported to
    /// `ReceiverAdvertisement` and the log, and retried until `stop`. A
    /// no-op while registered or while a retry is pending.
    func start(name: String, port: UInt16) {
        guard service == nil, pendingRetry == nil else { return }
        registration = (name, port)
        retryAttempt = 0
        // Once per start: a retry keeps the failure status on show (no
        // `.starting` blink every 30 s) until a registration succeeds.
        ReceiverAdvertisement.shared.apply(.status(.starting))
        ReceiverAdvertisement.shared.apply(.port(port))
        register()
    }

    func stop() {
        registration = nil
        pendingRetry?.cancel()
        pendingRetry = nil
        service = nil
        ReceiverAdvertisement.shared.apply(.status(.starting))
        ReceiverAdvertisement.shared.apply(.registeredName(nil))
    }

    private func register() {
        guard let registration, service == nil else { return }
        lastToken += 1
        let txt = Self.txtRecord([ReceiverService.versionKey: ReceiverService.protocolVersion])
        let context = Unmanaged.passRetained(RegisterReplyContext(owner: self, token: lastToken))
        var reference: DNSServiceRef?
        let error = txt.withUnsafeBytes { bytes in
            DNSServiceRegister(
                &reference, 0, 0, registration.name, ReceiverService.type, nil, nil, registration.port.bigEndian,
                UInt16(bytes.count), bytes.baseAddress, rustServiceRegisterReply, context.toOpaque())
        }
        guard error == kDNSServiceErr_NoError, let reference else {
            context.release()
            failed(error)
            return
        }
        let live = ServiceRegistration(reference: reference, context: context, token: lastToken)
        let queueError = DNSServiceSetDispatchQueue(reference, .main)
        guard queueError == kDNSServiceErr_NoError else {
            // No callback would ever arrive for it; `live` deallocates it.
            failed(queueError)
            return
        }
        service = live
        logger.notice("rust engine: advertising on UDP port \(registration.port)")
    }

    /// The callback reported success for registration `token`: `name` was
    /// registered, or (`added` false) removed, which Bonjour reports before
    /// it re-registers under a new name after a conflict.
    fileprivate func registered(token: UInt64, name: String?, added: Bool) {
        guard service?.token == token else { return }
        guard added else {
            ReceiverAdvertisement.shared.apply(.registeredName(nil))
            ReceiverAdvertisement.shared.apply(.status(.starting))
            return
        }
        retryAttempt = 0
        ReceiverAdvertisement.shared.apply(.registeredName(name))
        ReceiverAdvertisement.shared.apply(.status(.advertising))
    }

    /// The callback reported `error` for registration `token`. Runs after the
    /// callback has returned (see `rustServiceRegisterReply`), so the
    /// reference is not deallocated from inside its own callback; a report
    /// for an earlier registration is ignored.
    fileprivate func registrationFailed(token: UInt64, error: DNSServiceErrorType) {
        guard service?.token == token else { return }
        service = nil
        failed(error)
    }

    private func failed(_ error: DNSServiceErrorType) {
        logger.error("rust engine: Bonjour registration failed (\(error))")
        let advertisement = ReceiverAdvertisement.shared
        if error == DNSServiceErrorType(kDNSServiceErr_PolicyDenied) {
            advertisement.apply(.status(.localNetworkDenied))
        } else {
            advertisement.apply(.status(.failed("Bonjour registration failed (\(error))")))
        }
        scheduleRetry()
    }

    private func scheduleRetry() {
        guard registration != nil, pendingRetry == nil else { return }
        let delay = Self.retryDelay(attempt: retryAttempt)
        retryAttempt += 1
        let work = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.pendingRetry = nil
                self.register()
            }
        }
        pendingRetry = PendingRetry(work)
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    /// DNS TXT wire format: length-prefixed "key=value" strings.
    private static func txtRecord(_ entries: [String: String]) -> [UInt8] {
        var bytes: [UInt8] = []
        for (key, value) in entries.sorted(by: { $0.key < $1.key }) {
            let entry = Array("\(key)=\(value)".utf8.prefix(255))
            bytes.append(UInt8(entry.count))
            bytes.append(contentsOf: entry)
        }
        return bytes
    }
}

/// A scheduled retry. Sendable so the advertiser's nonisolated `deinit` can
/// cancel it; it is otherwise only touched on the main actor.
private final class PendingRetry: @unchecked Sendable {
    private let work: DispatchWorkItem

    init(_ work: DispatchWorkItem) {
        self.work = work
    }

    func cancel() {
        work.cancel()
    }
}

/// One `DNSServiceRegister` call: the reference and the retained callback
/// context. Deallocating it ends the registration (no callback arrives for
/// it afterwards) and then releases the context. Released on the main queue,
/// the reference's dispatch queue, as `DNSServiceRefDeallocate` requires:
/// by the main-actor advertiser, or hopped there if the last release
/// happens elsewhere.
private final class ServiceRegistration: @unchecked Sendable {
    let token: UInt64
    private let reference: DNSServiceRef
    private let context: Unmanaged<RegisterReplyContext>

    init(reference: DNSServiceRef, context: Unmanaged<RegisterReplyContext>, token: UInt64) {
        self.reference = reference
        self.context = context
        self.token = token
    }

    deinit {
        if Thread.isMainThread {
            DNSServiceRefDeallocate(reference)
            context.release()
            return
        }
        // Plain addresses cross to the main queue: pointers are not Sendable.
        let referenceAddress = Int(bitPattern: reference)
        let contextAddress = Int(bitPattern: context.toOpaque())
        DispatchQueue.main.async {
            DNSServiceRefDeallocate(OpaquePointer(bitPattern: referenceAddress))
            if let pointer = UnsafeMutableRawPointer(bitPattern: contextAddress) {
                Unmanaged<RegisterReplyContext>.fromOpaque(pointer).release()
            }
        }
    }
}

/// The `DNSServiceRegister` context: a weak way back to the advertiser and
/// the registration's token.
private final class RegisterReplyContext {
    weak var owner: RustServiceAdvertiser?
    let token: UInt64

    init(owner: RustServiceAdvertiser, token: UInt64) {
        self.owner = owner
        self.token = token
    }
}

/// `DNSServiceRegister` callback (a C function: no captures, no actor
/// isolation). `DNSServiceSetDispatchQueue(.main)` delivers it on the main
/// queue, while its `ServiceRegistration` (holding the context) is alive.
private func rustServiceRegisterReply(
    _ service: DNSServiceRef?, _ flags: DNSServiceFlags, _ error: DNSServiceErrorType,
    _ name: UnsafePointer<CChar>?, _ type: UnsafePointer<CChar>?, _ domain: UnsafePointer<CChar>?,
    _ context: UnsafeMutableRawPointer?
) {
    // A plain address crosses into the main actor: pointers are not Sendable.
    guard let contextAddress = context.map({ Int(bitPattern: $0) }) else { return }
    // The other parameters are undefined when `error` is set.
    let registeredName = error == kDNSServiceErr_NoError ? name.map { String(cString: $0) } : nil
    let added = flags & DNSServiceFlags(kDNSServiceFlagsAdd) != 0
    MainActor.assumeIsolated {
        guard let pointer = UnsafeMutableRawPointer(bitPattern: contextAddress) else { return }
        let replyContext = Unmanaged<RegisterReplyContext>.fromOpaque(pointer).takeUnretainedValue()
        let owner = replyContext.owner
        let token = replyContext.token
        guard error == kDNSServiceErr_NoError else {
            // Deallocate the reference after this callback returns.
            DispatchQueue.main.async {
                MainActor.assumeIsolated { owner?.registrationFailed(token: token, error: error) }
            }
            return
        }
        owner?.registered(token: token, name: registeredName, added: added)
    }
}
#endif
