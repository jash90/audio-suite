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

/// Plays through SuiteCore (audio-suite `crates/suite-ffi`): its `Receiver`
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
    /// Kept alive as long as this engine (the app's lifetime): the render
    /// block holds only its handle, and no UniFFI call runs on the audio
    /// thread.
    private let renderer: SuiteCore.Renderer
    private let renderHandle: UInt64

    /// Binds the UDP socket (49000, else any port; see `udpPort`) and starts
    /// the session's keepalive and event threads.
    init(receiverID: String, advertisedName: String, latency: JitterLatencyMode) throws {
        var config = defaultReceiverConfig(receiverId: receiverID, advertisedName: advertisedName)
        config.latency = Self.latencyMode(latency)
        config.watchdog = false
        config.source = .none
        receiver = try SuiteCore.Receiver.start(config: config, listener: RustEventLogger())
        renderer = receiver.renderer()
        renderHandle = renderer.renderHandle()
    }

    deinit {
        receiver.stop()
    }

    /// The bound UDP port, advertised as `_macaudiobridge._udp`.
    var udpPort: UInt16 { receiver.udpPort() }

    /// SuiteCore's version string, for the log.
    static var version: String { engineVersion() }

    func stats() -> SuiteCore.ReceiverStats { receiver.stats() }

    /// One JSON stats line (desktop receiver keys, `"engine": "rust"`).
    /// Starts new windows for the per-line maxima: call it at 1 Hz only.
    func statsJSONLine() -> String { receiver.statsJsonLine() }

    func setLatencyMode(_ mode: JitterLatencyMode) {
        receiver.setLatencyMode(mode: Self.latencyMode(mode))
    }

    // MARK: - PlaybackEngine

    /// Captures only the render handle (a plain integer): no Swift object
    /// is retained, released or called on the render thread.
    func makeRenderBlock() -> AVAudioSourceNodeRenderBlock {
        let handle = renderHandle
        return { _, _, frameCount, audioBufferList in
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
        renderer.restart()
    }

    func beginFadeOut() {
        renderer.beginFadeOut()
    }

    var renderCallCount: Int { Int(clamping: renderer.renderCalls()) }

    var partiallyPlayedFrames: Double { renderer.partiallyPlayedFrames() }

    var jitterStats: JitterBufferStats { Self.jitterStats(receiver.stats()) }

    var concealmentStats: ConcealmentStats { Self.concealmentStats(receiver.stats()) }

    var playoutStream: PlayoutStream? { Self.playoutStream(receiver.stats()) }

    func setOutputLatency(ioBuffer: TimeInterval, output: TimeInterval) {
        renderer.setOutputLatency(ioBufferMs: ioBuffer * 1000, outputLatencyMs: output * 1000)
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
/// daemon restarted) is retried with a backoff of 1, 2, 4, 8, 16 and 30 s
/// (about a minute), then given up until the next `start` (today: the next
/// launch); a success resets the backoff and `stop` cancels a pending retry. Without the retry the Mac could not find
/// the phone until the app was reopened.
@MainActor
final class RustServiceAdvertiser {
    /// Retries after the first failure before giving up.
    nonisolated static let maxRetries = 6

    /// Delay before retry `attempt` (0-based): 1, 2, 4, 8, 16, 30 s.
    nonisolated static func retryDelay(attempt: Int) -> TimeInterval {
        min(30, TimeInterval(1 << min(attempt, 5)))
    }

    private var service: DNSServiceRef?
    /// The callback's context, retained while `service` is alive.
    private var context: Unmanaged<RegisterReplyContext>?
    private var registration: (name: String, port: UInt16)?
    private var retryAttempt = 0
    private var pendingRetry: DispatchWorkItem?
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "rust-engine")

    /// Registers `name` on `port`; failures are reported to
    /// `ReceiverAdvertisement` and the log, and retried. A no-op while
    /// registered or while a retry is pending; after the retries ran out it
    /// starts a fresh cycle.
    func start(name: String, port: UInt16) {
        guard service == nil, pendingRetry == nil else { return }
        registration = (name, port)
        retryAttempt = 0
        register()
    }

    func stop() {
        registration = nil
        pendingRetry?.cancel()
        pendingRetry = nil
        deallocateService()
        ReceiverAdvertisement.shared.apply(.status(.starting))
        ReceiverAdvertisement.shared.apply(.registeredName(nil))
    }

    private func register() {
        guard let registration, service == nil else { return }
        let advertisement = ReceiverAdvertisement.shared
        advertisement.apply(.status(.starting))
        advertisement.apply(.port(registration.port))
        let txt = Self.txtRecord([ReceiverService.versionKey: ReceiverService.protocolVersion])
        let context = Unmanaged.passRetained(RegisterReplyContext(owner: self))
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
        DNSServiceSetDispatchQueue(reference, .main)
        service = reference
        self.context = context
        logger.notice("rust engine: advertising on UDP port \(registration.port)")
    }

    /// The callback reported success for `reference` (its address).
    fileprivate func registered(_ reference: Int, name: String?) {
        guard let service, Int(bitPattern: service) == reference else { return }
        retryAttempt = 0
        ReceiverAdvertisement.shared.apply(.registeredName(name))
        ReceiverAdvertisement.shared.apply(.status(.advertising))
    }

    /// The callback reported `error` for `reference` (its address). Runs after the
    /// callback has returned (see `rustServiceRegisterReply`), so the
    /// reference is not deallocated from inside its own callback; a stale
    /// report (the reference was replaced meanwhile) is ignored.
    fileprivate func registrationFailed(_ reference: Int, error: DNSServiceErrorType) {
        guard let service, Int(bitPattern: service) == reference else { return }
        deallocateService()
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
        guard retryAttempt < Self.maxRetries else {
            logger.error("rust engine: Bonjour registration given up after \(Self.maxRetries) retries")
            return
        }
        let delay = Self.retryDelay(attempt: retryAttempt)
        retryAttempt += 1
        let work = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.pendingRetry = nil
                self.register()
            }
        }
        pendingRetry = work
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    /// Ends the registration; no callback arrives for it afterwards.
    private func deallocateService() {
        if let service { DNSServiceRefDeallocate(service) }
        service = nil
        context?.release()
        context = nil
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

/// The `DNSServiceRegister` context: a weak way back to the advertiser.
private final class RegisterReplyContext {
    weak var owner: RustServiceAdvertiser?

    init(owner: RustServiceAdvertiser) {
        self.owner = owner
    }
}

/// `DNSServiceRegister` callback (a C function: no captures, no actor
/// isolation). `DNSServiceSetDispatchQueue(.main)` delivers it on the main
/// queue, while the context is retained by the advertiser.
private func rustServiceRegisterReply(
    _ service: DNSServiceRef?, _ flags: DNSServiceFlags, _ error: DNSServiceErrorType,
    _ name: UnsafePointer<CChar>?, _ type: UnsafePointer<CChar>?, _ domain: UnsafePointer<CChar>?,
    _ context: UnsafeMutableRawPointer?
) {
    // Plain addresses cross into the main actor: pointers are not Sendable.
    guard let contextAddress = context.map({ Int(bitPattern: $0) }) else { return }
    let reference = Int(bitPattern: service)
    let registeredName = name.map { String(cString: $0) }
    MainActor.assumeIsolated {
        guard let pointer = UnsafeMutableRawPointer(bitPattern: contextAddress) else { return }
        let owner = Unmanaged<RegisterReplyContext>.fromOpaque(pointer).takeUnretainedValue().owner
        guard error == kDNSServiceErr_NoError else {
            // Deallocate the reference after this callback returns.
            DispatchQueue.main.async {
                MainActor.assumeIsolated { owner?.registrationFailed(reference, error: error) }
            }
            return
        }
        owner?.registered(reference, name: registeredName)
    }
}
#endif
