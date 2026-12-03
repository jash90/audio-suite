import AVFoundation
import BridgeCore
import os
import SwiftUI

/// Wires the playback engine (the Rust receiver session: UDP socket, gate,
/// jitter buffer), the audio output, the Macs and the mic, and exposes UI
/// state.
@MainActor
final class ReceiverModel: ObservableObject {
    enum Phase: Equatable {
        case idle
        case running
        case failed(String)
    }

    @Published private(set) var phase: Phase = .idle
    @Published private(set) var ipAddress: String?
    @Published private(set) var bufferMilliseconds = 0
    @Published private(set) var targetMilliseconds = 0
    @Published private(set) var outputMilliseconds = 0
    @Published private(set) var totalMilliseconds = 0
    @Published private(set) var lostPercent: Double = 0
    @Published private(set) var lateCount = 0
    @Published private(set) var rebufferCount = 0
    @Published private(set) var underrunCount = 0
    @Published private(set) var recoveredCount = 0
    @Published private(set) var concealedCount = 0
    @Published private(set) var malformedCount = 0
    /// "Opus 192 kbit/s" / "PCM (uncompressed)"; nil before the first frame.
    @Published private(set) var codecDescription: String?
    @Published private(set) var outputRoute: String?
    @Published private(set) var latencyMode: JitterLatencyMode = .balanced
    @Published private(set) var engineRunning = false
    @Published private(set) var engineRestarts = 0
    /// Datagrams dropped because another Mac is the active source.
    @Published private(set) var foreignCount = 0
    /// Internet mode: how the stream arrives, its profile, and data use.
    @Published private(set) var streamPath: StreamPath?
    @Published private(set) var streamProfile: StreamProfile = .lan
    @Published private(set) var sessionMegabytes: Double = 0
    @Published private(set) var megabytesPerHour: Double = 0
    /// Network jitter and the relative packet-delay percentiles (ms).
    @Published private(set) var jitterMilliseconds: Double = 0
    @Published private(set) var delayP50Milliseconds: Double = 0
    @Published private(set) var delayP95Milliseconds: Double = 0
    @Published private(set) var delayP99Milliseconds: Double = 0
    /// p95 packet delay, one sample per second, newest last (≤ 60).
    @Published private(set) var delayHistory: [Double] = []
    /// Loss and rebuffers over the last `recentWindow` seconds.
    @Published private(set) var recentLossPercent: Double = 0
    @Published private(set) var recentRebuffers = 0

    /// The Macs, the control connections and source arbitration.
    let sources: SourcesModel
    /// "Talk through iPhone".
    let mic: MicrophoneModel

    /// The receiver session: it owns the UDP socket the Macs stream to.
    private let engine: RustPlaybackEngine
    /// Advertises the session's UDP port over Bonjour.
    private let advertiser = RustServiceAdvertiser()
    /// The port `advertiser` registered.
    private var advertisedPort: UInt16?
    /// Owns the audio engine and keeps it running across interruptions,
    /// route changes and media-services resets.
    private let playback: PlaybackController
    private let statsWriter = StatsJSONLWriter()

    /// Model-owned stats loop (4 Hz UI refresh, 1 Hz JSONL line). It must NOT
    /// live in the view: `Timer.publish` publishers created inside a SwiftUI
    /// `body` are re-created on every body evaluation, so the 1 Hz logging
    /// timer was reset by the 4 Hz UI updates and never fired — stats.jsonl
    /// only got stale zero lines whenever the view sat still. A main-actor
    /// task keeps ticking in the background too, as long as the active audio
    /// session keeps the app running.
    private var statsLoop: Task<Void, Never>?
    private var tick = 0
    private var usageMeter = DataUsageMeter()
    private var countedDatagrams = 0
    private var countedBytes = 0
    /// Per-second (lost, played, rebuffers) deltas for the recent window.
    private var recentSeconds: [(lost: Int, played: Int, rebuffers: Int)] = []
    private var lastCounters = (lost: 0, played: 0, rebuffers: 0)
    private static let recentWindow = 10
    private static let historyLength = 60

    /// `Documents/stats.jsonl`, for "Share stats log".
    var statsFileURL: URL { statsWriter.fileURL }

    init() {
        engine = RustPlaybackEngine(
            receiverID: SourcesModel.phoneID, advertisedName: ReceiverIdentity.serviceName(),
            latency: .balanced)
        playback = PlaybackController(playbackEngine: engine)
        sources = SourcesModel(receiver: engine)
        mic = MicrophoneModel(playback: playback, sources: sources, receiver: engine)
        sources.localMediaHandler = { [weak playback] command, macIsPlaying in
            playback.map { $0.handleMediaCommand(command, macIsPlaying: macIsPlaying) } ?? command
        }
        sources.localResumeHandler = { [weak playback] in
            playback?.resumeLocalPlayback()
        }
        playback.onYieldedChanged = { [weak sources] yielded in
            sources?.setLocalPlaybackYielded(yielded)
        }
        playback.onResumeError = { [weak sources] message in
            sources?.setLocalResumeError(message)
        }
        playback.macPlayback = { [weak sources] pausedID in
            sources?.controllableMacPlayback(preferring: pausedID)
        }
        playback.onMacCommand = { [weak sources] command, id in
            sources?.sendMacCommand(command, to: id)
        }
        sources.onMacPlaybackReport = { [weak playback] in
            playback?.macPlaybackChanged()
        }
        engine.onSocketRebound = Self.makeReboundHandler(model: self)
    }

    /// Hops to the main actor (the engine calls it on its event thread).
    nonisolated private static func makeReboundHandler(model: ReceiverModel) -> @Sendable (UInt16) -> Void {
        { [weak model] port in
            DispatchQueue.main.async {
                MainActor.assumeIsolated { model?.socketRebound(port: port) }
            }
        }
    }

    /// The session replaced a dead UDP socket (iOS can reclaim a suspended
    /// app's sockets). Same port: the Bonjour registration still points at
    /// it. Another port (the old one was taken meanwhile): register again,
    /// as the old `NWListener` did.
    private func socketRebound(port: UInt16) {
        let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "rust-engine")
        logger.notice("receiver UDP socket rebound on port \(port)")
        guard phase == .running, port != advertisedPort else { return }
        advertiser.stop()
        advertise(port: port)
    }

    private func advertise(port: UInt16) {
        advertisedPort = port
        advertiser.start(name: ReceiverIdentity.serviceName(), port: port)
    }

    deinit {
        statsLoop?.cancel()
    }

    /// Starts listening and audio playback (called automatically on launch).
    /// Playback never fails the start: the controller retries on its own, so
    /// a session that cannot be activated right now (locked launch, call in
    /// progress) recovers without user action.
    func start() {
        guard phase != .running else { return }
        ipAddress = Self.wiFiIPv4Address()
        playback.start()
        do {
            try startNetwork()
            phase = .running
            sources.start()
            startStatsLoop()
            mic.restoreAtLaunch()
        } catch {
            phase = .failed("Start failed: \(error.localizedDescription)")
        }
    }

    /// Starts the receiver session (binds its UDP socket) and advertises
    /// its port. A failure leaves the model in `.failed`.
    private func startNetwork() throws {
        try engine.start()
        guard let port = engine.udpPort else { return }
        let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "rust-engine")
        logger.notice("receiver session started (SuiteCore \(RustPlaybackEngine.version, privacy: .public)), UDP port \(port)")
        advertise(port: port)
    }

    /// Main-actor loop (the model is @MainActor, so the task inherits it):
    /// refresh the UI state every second tick (2 Hz) and write one JSONL line
    /// every fourth tick (1 Hz). Ticks where the task was resumed late
    /// self-correct on the next tick — the jitter-buffer counters are
    /// cumulative, not per-tick.
    private func startStatsLoop() {
        guard statsLoop == nil else { return }
        statsLoop = Task { [weak self] in
            while !Task.isCancelled {
                if let self {
                    if self.tick.isMultiple(of: 2) {
                        self.refreshStats()
                    }
                    self.tick += 1
                    if self.tick.isMultiple(of: 4) {
                        self.logStats()
                    }
                }
                try? await Task.sleep(for: .milliseconds(250))
            }
        }
    }

    /// Applies a latency-mode change immediately: the buffer resets and
    /// prebuffers with the new target range (the WAN variant while the
    /// stream runs the Internet profile).
    func setLatencyMode(_ mode: JitterLatencyMode) {
        guard mode != latencyMode else { return }
        latencyMode = mode
        engine.setLatencyMode(mode)
    }

    /// Pulls latency and loss snapshots for the UI — called 2×/s by the
    /// model's stats loop.
    func refreshStats() {
        // One engine snapshot serves every read of this tick.
        engine.withStatsSnapshot(maxAge: .zero) { refreshStatsFromSnapshot() }
    }

    private func refreshStatsFromSnapshot() {
        let session = AVAudioSession.sharedInstance()
        engine.setOutputLatency(ioBuffer: session.ioBufferDuration, output: session.outputLatency)
        let stats = engine.jitterStats
        let network = networkCounters()

        // Jitter-buffer depth plus the frame currently being rendered.
        let bufferFrames = Double(stats.depthFrames) + playback.partiallyPlayedFrames
        bufferMilliseconds = Int(
            (bufferFrames * Double(AudioFormat.frameDurationMs)).rounded())
        targetMilliseconds = stats.targetFrames * AudioFormat.frameDurationMs
        // On Bluetooth this includes the headphone link's own latency.
        let outputSeconds = session.outputLatency + session.ioBufferDuration
        outputMilliseconds = Int((outputSeconds * 1000).rounded())
        totalMilliseconds = bufferMilliseconds + outputMilliseconds

        let playoutSlots = stats.played + stats.lost
        lostPercent = playoutSlots > 0
            ? Double(stats.lost) / Double(playoutSlots) * 100 : 0
        lateCount = stats.late
        rebufferCount = stats.rebuffers
        underrunCount = stats.underruns
        recoveredCount = stats.recovered
        jitterMilliseconds = stats.jitterSeconds * 1000
        delayP50Milliseconds = stats.delayP50Seconds * 1000
        delayP95Milliseconds = stats.delayP95Seconds * 1000
        delayP99Milliseconds = stats.delayP99Seconds * 1000
        let audio = playback.snapshot
        concealedCount = audio.concealment.concealedFrames
        codecDescription = audio.stream?.displayName
        malformedCount = network.malformed
        foreignCount = network.foreign
        outputRoute = session.currentRoute.outputs.first?.portName
        engineRunning = playback.isEngineRunning
        engineRestarts = audio.engineRestarts
        let profile = network.profile
        if streamProfile != profile { streamProfile = profile }
        let path = currentPath(network)
        if streamPath != path { streamPath = path }
    }

    /// The UDP side's readings (from the session's stats).
    private struct NetworkCounters {
        var malformed: Int
        var foreign: Int
        var datagrams: Int
        var bytes: Int
        var senderKind: NetworkAddressKind?
        var secondsSinceLastAudio: TimeInterval?
        var profile: StreamProfile
    }

    /// Zero before the session started.
    private func networkCounters() -> NetworkCounters {
        guard let stats = engine.stats() else { // the tick's snapshot inside `refreshStats`
            return NetworkCounters(malformed: 0, foreign: 0, datagrams: 0, bytes: 0, profile: .lan)
        }
        return NetworkCounters(
            malformed: Int(clamping: stats.malformed),
            foreign: Int(clamping: stats.foreign),
            datagrams: Int(clamping: stats.datagrams),
            bytes: Int(clamping: stats.bytes),
            senderKind: RustPlaybackEngine.networkKind(stats.senderNetwork),
            secondsSinceLastAudio: stats.secondsSinceLastAudio,
            profile: stats.profile == .wan ? .wan : .lan)
    }

    /// The Mac's view of the path while it streams to us (it knows direct
    /// vs relay), else the class of the sender's address.
    private func currentPath(_ network: NetworkCounters) -> StreamPath? {
        guard (network.secondsSinceLastAudio ?? .infinity) < 2 else { return nil }
        if let status = sources.active?.status, status.streamingToYou, let path = status.path {
            return path
        }
        return StreamPath.classify(remoteKind: network.senderKind, tailscalePath: nil)
    }

    /// 1 Hz: datagrams and bytes received since the last call, with the
    /// path's per-datagram overhead.
    private func recordUsage(_ network: NetworkCounters) {
        let datagrams = network.datagrams
        let bytes = network.bytes
        usageMeter.record(
            datagrams: datagrams - countedDatagrams, payloadBytes: bytes - countedBytes,
            path: streamPath ?? .local)
        countedDatagrams = datagrams
        countedBytes = bytes
        sessionMegabytes = usageMeter.totalMegabytes
        megabytesPerHour = usageMeter.megabytesPerHour
    }

    /// 1 Hz: the recent loss / rebuffer window and the delay history.
    private func recordRecent(_ stats: JitterBufferStats) {
        let delta = (
            lost: max(stats.lost - lastCounters.lost, 0),
            played: max(stats.played - lastCounters.played, 0),
            rebuffers: max(stats.rebuffers - lastCounters.rebuffers, 0))
        lastCounters = (stats.lost, stats.played, stats.rebuffers)
        recentSeconds.append(delta)
        if recentSeconds.count > Self.recentWindow { recentSeconds.removeFirst() }
        let lost = recentSeconds.reduce(0) { $0 + $1.lost }
        let slots = lost + recentSeconds.reduce(0) { $0 + $1.played }
        recentLossPercent = slots > 0 ? Double(lost) / Double(slots) * 100 : 0
        recentRebuffers = recentSeconds.reduce(0) { $0 + $1.rebuffers }
        if streamPath != nil {
            delayHistory.append(stats.delayP95Seconds * 1000)
            if delayHistory.count > Self.historyLength { delayHistory.removeFirst() }
        }
    }

    /// Writes one JSON line of telemetry to `Documents/stats.jsonl` — called
    /// 1 Hz by the model's stats loop. The encode happens here; only `Data`
    /// crosses to the writer's utility queue.
    func logStats() {
        guard phase == .running else { return }
        engine.withStatsSnapshot(maxAge: .zero) { logStatsFromSnapshot() }
    }

    private func logStatsFromSnapshot() {
        recordUsage(networkCounters())
        let stats = engine.jitterStats
        recordRecent(stats)
        logSessionLine(audio: playback.snapshot, session: AVAudioSession.sharedInstance())
    }

    /// The session's JSON line (desktop receiver keys, `"engine": "rust"`)
    /// with the fields only the app knows (route, interruptions, restarts,
    /// source, path, data use) merged in.
    private func logSessionLine(audio: PlaybackController.Snapshot, session: AVAudioSession) {
        guard
            let data = engine.statsJSONLine()?.data(using: .utf8),
            var object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
        else { return }
        let appFields: [String: Any] = [
            "route": session.currentRoute.outputs.first?.portName ?? "",
            "latencyMode": latencyMode.rawValue,
            "engineRunning": audio.engineRunning,
            "renderCallsPerSec": audio.renderCallsPerSecond,
            "engineRestarts": audio.engineRestarts,
            "sessionSampleRate": audio.sessionSampleRate,
            "routeChanges": audio.routeChanges,
            "interruptions": audio.interruptions,
            "source": sources.active?.name ?? "",
            "path": streamPath?.displayName ?? "",
            "bytesTotal": usageMeter.totalBytes,
            "mbPerHour": (usageMeter.megabytesPerHour * 10).rounded() / 10,
        ]
        object.merge(appFields) { _, app in app }
        guard let line = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys]) else { return }
        statsWriter.append(encodedLine: line)
    }

    /// The device's Wi-Fi IPv4 address (interface en0), shown so the user can type
    /// it into the Mac app.
    nonisolated private static func wiFiIPv4Address() -> String? {
        var interfaces: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&interfaces) == 0, let first = interfaces else { return nil }
        defer { freeifaddrs(interfaces) }

        var cursor: UnsafeMutablePointer<ifaddrs>? = first
        while let current = cursor {
            let interface = current.pointee
            cursor = interface.ifa_next
            guard let address = interface.ifa_addr,
                address.pointee.sa_family == UInt8(AF_INET),
                String(cString: interface.ifa_name) == "en0"
            else { continue }
            var addressCopy = UnsafeRawPointer(address).assumingMemoryBound(to: sockaddr_in.self).pointee
            var buffer = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
            guard let rendered = inet_ntop(
                AF_INET, &addressCopy.sin_addr, &buffer, socklen_t(INET_ADDRSTRLEN))
            else {
                return nil
            }
            let length = Int(strlen(rendered))
            return rendered.withMemoryRebound(to: UInt8.self, capacity: length) {
                String(decoding: UnsafeBufferPointer(start: $0, count: length), as: UTF8.self)
            }
        }
        return nil
    }
}

extension JitterLatencyMode {
    var displayName: String {
        switch self {
        case .low: "Low"
        case .balanced: "Balanced"
        case .safe: "Safe"
        }
    }
}
