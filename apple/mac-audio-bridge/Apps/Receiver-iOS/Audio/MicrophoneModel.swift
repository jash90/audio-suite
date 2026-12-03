import AVFoundation
import BridgeCore
import Foundation
import os
import UIKit

/// "Talk through iPhone": the phone's microphone as the Mac's
/// "iPhone Mic (Mac Audio Bridge)".
///
/// - Arming (the toggle, foreground only — iOS does not let an app start
///   recording from the background): asks for microphone permission, then
///   the playback controller rebuilds the engine with the input
///   (`.playAndRecord` + A2DP, the built-in mic). Capture then keeps
///   running in the background and on the lock screen.
/// - Sending: only after the Mac asks (`micStart`, when a call opens its
///   mic) and only to that Mac's stream flow; `micStop` or a lost control
///   connection ends it. The state goes to the Macs as `micState`.
/// - Mute: frames carry silence (the Mac's stream stays steady).
@MainActor
final class MicrophoneModel: ObservableObject {
    enum Phase: Equatable {
        case off
        case arming
        /// Capture runs; no Mac asked for the mic yet.
        case armed
        /// Sending to the Mac that asked.
        case live(macName: String)
        case unavailable(String)
    }

    @Published private(set) var phase: Phase = .off
    @Published private(set) var level: Float = 0
    @Published private(set) var echoCancellation = false
    @Published var muted = false {
        didSet {
            sender.muted = muted
            publishState()
        }
    }

    /// The user's choice, persisted (re-armed at the next foreground launch).
    static let armedKey = "phoneMicrophoneEnabled"

    /// False with the Rust playback engine, which has no mic path (the mic
    /// rides the Swift receiver's sender flows): the mic is never armed and
    /// the Settings section is hidden. The stored choice is left untouched,
    /// so it applies again on the Swift engine.
    let isSupported: Bool

    private let playback: PlaybackController
    private let sources: SourcesModel
    private let receiver: UDPReceiver
    private let sender: MicSender
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "mic")
    private var meterLoop: Task<Void, Never>?
    /// The Mac that asked for the mic, and its source tag.
    private var requestedBy: (id: String, tag: UInt32)?
    private var problem: String?
    /// The current problem clears itself: the capture starts again on its
    /// own (foreground return, or the audio is this app's again) while the
    /// user leaves the microphone on.
    private var problemRearms = false
    /// A disarm invalidates arm attempts still in flight.
    private var armIntent = MicArmIntent()

    init(playback: PlaybackController, sources: SourcesModel, receiver: UDPReceiver, isSupported: Bool = true) {
        self.isSupported = isSupported
        self.playback = playback
        self.sources = sources
        self.receiver = receiver
        sender = MicSender(
            ring: playback.captureContext.ring,
            profile: Self.makeProfileProvider(receiver: receiver),
            send: Self.makeSend(receiver: receiver))
        sources.onMicCommand = { [weak self] id, start, tag in
            self?.macCommand(id: id, start: start, tag: tag)
        }
        playback.onCaptureSuspended = { [weak self] in
            self?.captureSuspended()
        }
        playback.onCaptureRearm = { [weak self] in
            self?.restartSuspendedCapture()
        }
    }

    var isArmed: Bool {
        switch phase {
        case .armed, .live: true
        default: false
        }
    }

    /// A re-arm is pending: the mic is armed in intent and waits for the
    /// audio to come back.
    var rearmPending: Bool {
        if case .unavailable = phase { return problemRearms }
        return false
    }

    /// What the toggles show (on while a re-arm is pending, so a tap disarms).
    var toggleIsOn: Bool {
        MicArmIntent.toggleIsOn(armed: isArmed, arming: phase == .arming, rearmPending: rearmPending)
    }

    /// Re-arms at launch when the user left it on (the app is in the
    /// foreground then).
    func restoreAtLaunch() {
        guard isSupported, UserDefaults.standard.bool(forKey: Self.armedKey),
            UIApplication.shared.applicationState != .background
        else { return }
        Task { await setArmed(true, byUser: false) }
    }

    /// The app came to the foreground: a capture dropped in the background
    /// starts again.
    func appBecameActive() {
        restartSuspendedCapture()
    }

    /// A capture that was dropped (background start, a failed resume) or
    /// refused (another app held the audio) starts again, if the user left
    /// the microphone on. Automatic: a pending re-arm is kept.
    private func restartSuspendedCapture() {
        guard isSupported, UserDefaults.standard.bool(forKey: Self.armedKey) else { return }
        if case .unavailable = phase, problemRearms {
            Task { await setArmed(true, byUser: false) }
        }
    }

    /// Arms or disarms the microphone. `byUser`: the toggle (only the user's
    /// own choice drops a pending re-arm); otherwise restored at launch, on
    /// a foreground return, or a re-arm once the audio is this app's again.
    func setArmed(_ on: Bool, byUser: Bool) async {
        // Never arms without a mic path (Rust engine), whoever calls.
        guard isSupported else { return }
        UserDefaults.standard.set(on, forKey: Self.armedKey)
        if !on {
            armIntent.disarm()
            stopSending()
            sender.stop()
            meterLoop?.cancel()
            meterLoop = nil
            phase = .off
            problem = nil
            problemRearms = false
            level = 0
            await playback.setCaptureEnabled(false, reason: "mic off", byUser: byUser)
            publishState()
            return
        }
        guard !isArmed, phase != .arming else { return }
        let attempt = armIntent.beginArm()
        phase = .arming
        guard await Self.requestPermission() else {
            guard armIntent.isCurrent(attempt) else { return }
            fail("Microphone access is off — allow it in Settings › Mac Audio Bridge")
            return
        }
        guard armIntent.isCurrent(attempt) else { return }
        guard UIApplication.shared.applicationState != .background else {
            fail(Self.foregroundProblem, rearms: true)
            return
        }
        let result = await playback.setCaptureEnabled(
            true, reason: byUser ? "mic armed" : "mic re-armed", byUser: byUser)
        guard armIntent.isCurrent(attempt) else {
            // The user turned the mic off while this arm was in flight: it
            // must not stay on (or re-arm itself later).
            if result == .running {
                await playback.setCaptureEnabled(false, reason: "mic off during arm", byUser: true)
            }
            return
        }
        switch result {
        case .running:
            break
        case .refusedOtherAppAudio:
            fail(Self.otherAppAudioProblem, rearms: true)
            return
        case .failed, .off:
            fail("The microphone could not start")
            return
        }
        problem = nil
        problemRearms = false
        echoCancellation = playback.voiceProcessingActive
        sender.start()
        phase = .armed
        startMeterLoop()
        if let requestedBy {
            beginSending(id: requestedBy.id, tag: requestedBy.tag)
        }
        publishState()
        logger.notice("mic armed (echo cancellation \(self.echoCancellation))")
    }

    // MARK: - Mac requests

    private func macCommand(id: String, start: Bool, tag: UInt32) {
        if start {
            requestedBy = (id, tag)
            if isArmed {
                beginSending(id: id, tag: tag)
            }
            publishState()
        } else if requestedBy?.id == id {
            requestedBy = nil
            stopSending()
            publishState()
        }
    }

    private func beginSending(id: String, tag: UInt32) {
        sender.setSending(to: tag)
        let name = sources.sources.first { $0.id == id }?.name ?? "Mac"
        phase = .live(macName: name)
        logger.notice("mic: sending to \(name, privacy: .public)")
    }

    private func stopSending() {
        sender.setSending(to: nil)
        if case .live = phase {
            phase = .armed
        }
    }

    private func captureSuspended() {
        stopSending()
        sender.stop()
        meterLoop?.cancel()
        meterLoop = nil
        fail(Self.foregroundProblem, rearms: true)
    }

    private static let foregroundProblem = "Open the app to restart the microphone"
    /// The arm was refused, not failed: another app (a video, another
    /// player, a call) holds the audio, and starting the mic would take it.
    private static let otherAppAudioProblem =
        "Another app is using the audio — the microphone starts when the Mac plays on this iPhone again"

    /// `rearms`: the capture starts again on its own (`restartSuspendedCapture`).
    private func fail(_ message: String, rearms: Bool = false) {
        problem = message
        problemRearms = rearms
        phase = .unavailable(message)
        publishState()
        logger.error("mic unavailable: \(message, privacy: .public)")
    }

    // MARK: - State

    private func publishState() {
        sources.setMicState(
            MicState(armed: isArmed, sending: sender.isSending, muted: muted, problem: problem))
    }

    /// 10 Hz: the meter, echo-cancellation follow-up after route changes.
    private func startMeterLoop() {
        meterLoop?.cancel()
        meterLoop = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                self.level = self.sender.inputLevel
                let echo = self.playback.voiceProcessingActive
                if self.echoCancellation != echo { self.echoCancellation = echo }
                try? await Task.sleep(for: .milliseconds(100))
            }
        }
    }

    private static func requestPermission() async -> Bool {
        switch AVAudioApplication.shared.recordPermission {
        case .granted: return true
        case .denied: return false
        default: return await AVAudioApplication.requestRecordPermission()
        }
    }

    // MARK: - Nonisolated factories (the send queue calls these)

    nonisolated private static func makeSend(receiver: UDPReceiver) -> MicSender.Send {
        { datagrams, tag in receiver.sendMic(datagrams, toSource: tag) }
    }

    nonisolated private static func makeProfileProvider(receiver: UDPReceiver) -> MicSender.ProfileProvider {
        { receiver.profile }
    }
}
