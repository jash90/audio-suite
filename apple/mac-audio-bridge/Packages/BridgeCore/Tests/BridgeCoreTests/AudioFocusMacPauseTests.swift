import Testing
@testable import BridgeCore

/// The Mac follows the phone: paused when the receiver yields to another
/// app, played again on resume only if the receiver paused it.
struct AudioFocusMacPauseTests {
    private let macID = "mac-1"
    private var playing: AudioFocusPolicy.MacPlayback { .init(id: macID, isPlaying: true) }
    private var paused: AudioFocusPolicy.MacPlayback { .init(id: macID, isPlaying: false) }

    /// Yielded with the Mac paused by the receiver, the pause confirmed by a
    /// report.
    private func yieldedWithMacPaused() -> AudioFocusPolicy {
        var policy = AudioFocusPolicy()
        _ = policy.interruptionBegan(mac: playing)
        _ = policy.macPlaybackObserved(paused, now: 0)
        return policy
    }

    @Test("Yielding while the Mac plays pauses it and remembers that")
    func yieldPausesPlayingMac() {
        var policy = AudioFocusPolicy()
        let command = policy.interruptionBegan(mac: playing)
        #expect(command == .pause)
        #expect(policy.pausedMacID == macID)
    }

    @Test("A paused Mac, or one without media control, is not paused")
    func yieldLeavesPausedOrUncontrollableMac() {
        var pausedMac = AudioFocusPolicy()
        let result1 = pausedMac.interruptionBegan(mac: paused)
        #expect(result1 == nil)
        #expect(pausedMac.pausedMacID == nil)
        var unknown = AudioFocusPolicy()
        let result2 = unknown.interruptionBegan(mac: nil)
        #expect(result2 == nil)
        #expect(unknown.pausedMacID == nil)
    }

    @Test("A second interruption while yielded keeps the pause and sends nothing")
    func repeatedInterruptionKeepsPause() {
        var policy = yieldedWithMacPaused()
        let result3 = policy.interruptionBegan(mac: paused)
        #expect(result3 == nil)
        #expect(policy.pausedMacID == macID)
    }

    @Test("Every resume plays the paused Mac once, after the engine started")
    func everyResumePlaysOnceAfterStart() {
        let triggers: [(String, (inout AudioFocusPolicy) -> Void)] = [
            ("shouldResume", { _ = $0.interruptionEnded(shouldResume: true) }),
            ("in-app Resume", { _ = $0.userRequestedPlayback() }),
            ("foreground return", { _ = $0.appBecameActive(otherAudioPlaying: false) }),
            ("secondary-audio hint", { _ = $0.otherAudioHintEnded(appActive: true, otherAudioPlaying: false) }),
            ("lock-screen play", { _ = $0.media(.play, macIsPlaying: false) }),
            ("lock-screen toggle", { _ = $0.media(.togglePlayPause, macIsPlaying: false) }),
        ]
        for (name, resume) in triggers {
            var policy = yieldedWithMacPaused()
            resume(&policy)
            #expect(policy.state == .owned, "\(name)")
            // Not before the start is confirmed.
            let result4 = policy.macPlaybackObserved(paused, now: 1)
            #expect(result4 == nil, "\(name)")
            policy.startSucceeded()
            let result5 = policy.macPlaybackObserved(paused, now: 2)
            #expect(result5 == .play, "\(name)")
            let result6 = policy.macPlaybackObserved(paused, now: 3)
            #expect(result6 == nil, "\(name): only once")
            #expect(policy.pausedMacID == nil, "\(name)")
        }
    }

    @Test("Play or toggle while yielded with the Mac paused by us forwards nothing: one play, later")
    func oneTapPlayIsNotDoubled() {
        for command in [MediaCommand.play, .togglePlayPause] {
            var policy = yieldedWithMacPaused()
            let decision = policy.media(command, macIsPlaying: false)
            #expect(decision == .init(resumeLocally: true, forward: nil), "\(command)")
            policy.startSucceeded()
            let result7 = policy.macPlaybackObserved(paused, now: 1)
            #expect(result7 == .play, "\(command)")
        }
    }

    @Test("A failed resume leaves the Mac paused and remembered")
    func failedResumeSendsNothing() {
        var policy = yieldedWithMacPaused()
        _ = policy.interruptionEnded(shouldResume: true)
        policy.startFailed()
        #expect(policy.state == .yielded)
        let result8 = policy.macPlaybackObserved(paused, now: 1)
        #expect(result8 == nil)
        #expect(policy.pausedMacID == macID)
        // The next resume that works plays it.
        _ = policy.userRequestedPlayback()
        policy.startSucceeded()
        let result9 = policy.macPlaybackObserved(paused, now: 2)
        #expect(result9 == .play)
    }

    @Test("The user started the Mac while yielded (then paused it): not played on resume")
    func userStartedMacMeanwhile() {
        var policy = yieldedWithMacPaused()
        let result10 = policy.macPlaybackObserved(playing, now: 1)
        #expect(result10 == nil)
        #expect(policy.pausedMacID == nil)
        // The user paused it again on the Mac.
        let result11 = policy.macPlaybackObserved(paused, now: 2)
        #expect(result11 == nil)
        _ = policy.interruptionEnded(shouldResume: true)
        policy.startSucceeded()
        let result12 = policy.macPlaybackObserved(paused, now: 3)
        #expect(result12 == nil)
    }

    @Test("A playing report before the pause was confirmed is in flight, not the user")
    func unconfirmedPlayingReportIsIgnored() {
        var policy = AudioFocusPolicy()
        _ = policy.interruptionBegan(mac: playing)
        let result13 = policy.macPlaybackObserved(playing, now: 0)
        #expect(result13 == nil)
        #expect(policy.pausedMacID == macID)
        _ = policy.macPlaybackObserved(paused, now: 1)
        _ = policy.interruptionEnded(shouldResume: true)
        policy.startSucceeded()
        let result14 = policy.macPlaybackObserved(paused, now: 2)
        #expect(result14 == .play)
    }

    @Test("The user's pause or play to the Mac hands it back: no play on resume")
    func userCommandHandsMacBack() {
        // Pause from the lock screen while yielded.
        var pausedByUser = yieldedWithMacPaused()
        _ = pausedByUser.media(.pause, macIsPlaying: false)
        #expect(pausedByUser.pausedMacID == nil)
        // Resumed, the Mac not reachable yet; the user plays / pauses it.
        var owned = yieldedWithMacPaused()
        _ = owned.userRequestedPlayback()
        owned.startSucceeded()
        let decision = owned.media(.pause, macIsPlaying: false)
        #expect(decision.forward == .pause)
        let result15 = owned.macPlaybackObserved(paused, now: 1)
        #expect(result15 == nil)
    }

    @Test("A play pending while the Mac reconnects is sent once it reports, or dropped after the wait")
    func pendingPlayWaitsForTheMac() {
        var policy = yieldedWithMacPaused()
        _ = policy.appBecameActive(otherAudioPlaying: false)
        policy.startSucceeded()
        // The control connection is back only later.
        let result16 = policy.macPlaybackObserved(nil, now: 10)
        #expect(result16 == nil)
        #expect(policy.macPlayPending)
        let result17 = policy.macPlaybackObserved(paused, now: 12)
        #expect(result17 == .play)

        var late = yieldedWithMacPaused()
        _ = late.appBecameActive(otherAudioPlaying: false)
        late.startSucceeded()
        _ = late.macPlaybackObserved(nil, now: 10)
        _ = late.macPlaybackObserved(nil, now: 10 + AudioFocusPolicy.macPlayWait)
        #expect(late.pausedMacID == nil)
        let result18 = late.macPlaybackObserved(paused, now: 30)
        #expect(result18 == nil)
    }

    @Test("Another Mac's report does not play the paused one")
    func otherMacReportIsIgnored() {
        var policy = yieldedWithMacPaused()
        _ = policy.userRequestedPlayback()
        policy.startSucceeded()
        let other = AudioFocusPolicy.MacPlayback(id: "mac-2", isPlaying: false)
        let result19 = policy.macPlaybackObserved(other, now: 1)
        #expect(result19 == nil)
        #expect(policy.macPlayPending)
    }

    @Test("A phone call pauses the Mac and its end plays it again")
    func callPausesAndResumes() {
        var policy = AudioFocusPolicy()
        let result20 = policy.interruptionBegan(mac: playing)
        #expect(result20 == .pause)
        _ = policy.macPlaybackObserved(paused, now: 0)
        // The call ends with shouldResume.
        let result21 = policy.interruptionEnded(shouldResume: true)
        #expect(result21)
        policy.startSucceeded()
        let result22 = policy.macPlaybackObserved(paused, now: 1)
        #expect(result22 == .play)
    }

    @Test("Without a pause on yield the earlier one-tap behaviour stays")
    func oneTapUnchangedWhenUserPausedMac() {
        var policy = AudioFocusPolicy()
        _ = policy.interruptionBegan(mac: paused)
        let decision = policy.media(.togglePlayPause, macIsPlaying: false)
        #expect(decision == .init(resumeLocally: true, forward: .play))
        policy.startSucceeded()
        let result23 = policy.macPlaybackObserved(paused, now: 1)
        #expect(result23 == nil)
    }
}
