import Testing
@testable import BridgeCore

struct AudioFocusPolicyTests {
    private func yielded() -> AudioFocusPolicy {
        var policy = AudioFocusPolicy()
        policy.interruptionBegan()
        return policy
    }

    @Test("Starts owned: automatic restarts are allowed")
    func startsOwned() {
        let policy = AudioFocusPolicy()
        #expect(policy.state == .owned)
        #expect(policy.allowsAutomaticStart)
    }

    @Test("An interruption (another app's video) yields: no automatic restart")
    func interruptionYields() {
        let policy = yielded()
        #expect(policy.state == .yielded)
        #expect(!policy.allowsAutomaticStart)
    }

    @Test("Interruption ended with shouldResume (call, Siri, video done) resumes")
    func endedWithShouldResumeResumes() {
        var policy = yielded()
        let result = policy.interruptionEnded(shouldResume: true)
        #expect(result)
        #expect(policy.allowsAutomaticStart)
    }

    @Test("Interruption ended without shouldResume stays yielded")
    func endedWithoutShouldResumeStaysYielded() {
        var policy = yielded()
        let result = policy.interruptionEnded(shouldResume: false)
        #expect(!result)
        #expect(!policy.allowsAutomaticStart)
    }

    @Test("Foreground while another app plays stays yielded")
    func foregroundWithOtherAudioStaysYielded() {
        var policy = yielded()
        let result = policy.appBecameActive(otherAudioPlaying: true)
        #expect(!result)
        #expect(!policy.allowsAutomaticStart)
    }

    @Test("Foreground with nothing else playing resumes")
    func foregroundWithoutOtherAudioResumes() {
        var policy = yielded()
        let result = policy.appBecameActive(otherAudioPlaying: false)
        #expect(result)
        #expect(policy.allowsAutomaticStart)
    }

    @Test("Foreground while owned keeps the old recovery, whatever else plays")
    func foregroundWhileOwnedRecovers() {
        var policy = AudioFocusPolicy()
        let result = policy.appBecameActive(otherAudioPlaying: true)
        #expect(result)
        #expect(policy.allowsAutomaticStart)
    }

    @Test("While owned every command goes to the Mac unchanged")
    func ownedForwardsEverything() {
        var policy = AudioFocusPolicy()
        for command in MediaCommand.allCases {
            let result = policy.media(command)
            #expect(result == .init(resumeLocally: false, forward: command))
        }
        #expect(policy.allowsAutomaticStart)
    }

    @Test("Play while yielded resumes locally and still plays the Mac")
    func playWhileYieldedResumes() {
        var policy = yielded()
        let result = policy.media(.play)
        #expect(result == .init(resumeLocally: true, forward: .play))
        #expect(policy.allowsAutomaticStart)
    }

    @Test("Toggle while yielded (AirPods, lock screen) resumes locally and is consumed")
    func toggleWhileYieldedResumesAndIsConsumed() {
        var policy = yielded()
        let result = policy.media(.togglePlayPause)
        #expect(result == .init(resumeLocally: true, forward: nil))
        #expect(policy.allowsAutomaticStart)
    }

    @Test("Pause, next and previous while yielded pass through and keep yielding")
    func otherCommandsWhileYieldedPassThrough() {
        for command in [MediaCommand.pause, .nextTrack, .previousTrack] {
            var policy = yielded()
            let result = policy.media(command)
            #expect(result == .init(resumeLocally: false, forward: command))
            #expect(!policy.allowsAutomaticStart)
        }
    }

    @Test("An explicit user request (in-app Resume) takes the audio back")
    func userRequestResumes() {
        var policy = yielded()
        let r1 = policy.userRequestedPlayback()
        #expect(r1)
        #expect(policy.allowsAutomaticStart)
    }

    @Test("An explicit user request while owned needs no restart")
    func userRequestWhileOwnedIsNoOp() {
        var policy = AudioFocusPolicy()
        let r2 = policy.userRequestedPlayback()
        #expect(!r2)
        #expect(policy.allowsAutomaticStart)
    }

    @Test("Secondary-audio hint ended: resumes only when yielded, active and nothing else plays")
    func hintEnded() {
        for appActive in [false, true] {
            for otherAudioPlaying in [false, true] {
                var policy = yielded()
                let result = policy.otherAudioHintEnded(appActive: appActive, otherAudioPlaying: otherAudioPlaying)
                let expected = appActive && !otherAudioPlaying
                #expect(result == expected)
                #expect(policy.allowsAutomaticStart == expected)
            }
        }
        var owned = AudioFocusPolicy()
        let r3 = owned.otherAudioHintEnded(appActive: true, otherAudioPlaying: false)
        #expect(!r3)
        #expect(owned.allowsAutomaticStart)
    }

    @Test("Foreground re-check: other audio stopped later (PiP closed) resumes after the quiet period")
    func foregroundCheckResumesAfterQuietPeriod() {
        var policy = yielded()
        let r4 = policy.foregroundCheck(now: 10, appActive: true, otherAudioPlaying: true)
        #expect(!r4)
        let r5 = policy.foregroundCheck(now: 11, appActive: true, otherAudioPlaying: false)
        #expect(!r5)
        let r6 = policy.foregroundCheck(now: 12.5, appActive: true, otherAudioPlaying: false)
        #expect(!r6)
        #expect(!policy.allowsAutomaticStart)
        let r7 = policy.foregroundCheck(now: 13, appActive: true, otherAudioPlaying: false)
        #expect(r7)
        #expect(policy.allowsAutomaticStart)
        // Owned: nothing more to do.
        let r8 = policy.foregroundCheck(now: 20, appActive: true, otherAudioPlaying: false)
        #expect(!r8)
    }

    @Test("Foreground re-check: a brief gap in the other app's audio does not resume")
    func foregroundCheckIgnoresBriefGap() {
        var policy = yielded()
        let r9 = policy.foregroundCheck(now: 0, appActive: true, otherAudioPlaying: false)
        #expect(!r9)
        let r10 = policy.foregroundCheck(now: 1.5, appActive: true, otherAudioPlaying: true)
        #expect(!r10)
        let r11 = policy.foregroundCheck(now: 2.5, appActive: true, otherAudioPlaying: false)
        #expect(!r11)
        let r12 = policy.foregroundCheck(now: 4, appActive: true, otherAudioPlaying: false)
        #expect(!r12)
        #expect(!policy.allowsAutomaticStart)
        let r13 = policy.foregroundCheck(now: 4.5, appActive: true, otherAudioPlaying: false)
        #expect(r13)
    }

    @Test("Foreground re-check: in the background nothing resumes and the quiet clock restarts")
    func foregroundCheckInBackground() {
        var policy = yielded()
        let r14 = policy.foregroundCheck(now: 0, appActive: true, otherAudioPlaying: false)
        #expect(!r14)
        let r15 = policy.foregroundCheck(now: 5, appActive: false, otherAudioPlaying: false)
        #expect(!r15)
        #expect(!policy.allowsAutomaticStart)
        let r16 = policy.foregroundCheck(now: 6, appActive: true, otherAudioPlaying: false)
        #expect(!r16)
        #expect(!policy.allowsAutomaticStart)
        let r17 = policy.foregroundCheck(now: 8, appActive: true, otherAudioPlaying: false)
        #expect(r17)
    }

    @Test("A new interruption restarts the quiet clock")
    func newInterruptionRestartsQuietClock() {
        var policy = yielded()
        let r18 = policy.foregroundCheck(now: 0, appActive: true, otherAudioPlaying: false)
        #expect(!r18)
        policy.interruptionBegan()
        let r19 = policy.foregroundCheck(now: 2, appActive: true, otherAudioPlaying: false)
        #expect(!r19)
        #expect(!policy.allowsAutomaticStart)
    }

    @Test("A call in progress is never overridden by the foreground re-check")
    func foregroundCheckWaitsOutCall() {
        var policy = yielded()
        let c1 = policy.foregroundCheck(now: 0, appActive: true, otherAudioPlaying: false)
        #expect(!c1)
        // A call rings 1 s into the quiet period and lasts well past it,
        // while `isOtherAudioPlaying` reports nothing.
        for now in stride(from: 1.0, through: 30.0, by: 1.0) {
            let during = policy.foregroundCheck(
                now: now, appActive: true, otherAudioPlaying: false, callInProgress: true)
            #expect(!during)
        }
        #expect(!policy.allowsAutomaticStart)
        // The call ended: a full fresh quiet period, not the pre-call clock.
        let c2 = policy.foregroundCheck(now: 31, appActive: true, otherAudioPlaying: false)
        #expect(!c2)
        let c3 = policy.foregroundCheck(now: 32, appActive: true, otherAudioPlaying: false)
        #expect(!c3)
        let c4 = policy.foregroundCheck(now: 33, appActive: true, otherAudioPlaying: false)
        #expect(c4)
        #expect(policy.allowsAutomaticStart)
    }

    @Test("Neither the secondary-audio hint nor activation resumes during a call")
    func hintAndActivationWaitOutCall() {
        var policy = yielded()
        let h = policy.otherAudioHintEnded(appActive: true, otherAudioPlaying: false, callInProgress: true)
        #expect(!h)
        let a = policy.appBecameActive(otherAudioPlaying: false, callInProgress: true)
        #expect(!a)
        #expect(!policy.allowsAutomaticStart)
        // The user's explicit Resume still wins.
        let first = policy.userRequestedPlayback()
        let second = policy.userRequestedPlayback()
        #expect(first)
        #expect(!second)
    }

    @Test("Lock screen shows paused while yielded, mirrors the Mac while owned")
    func nowPlayingState() {
        #expect(AudioFocusPolicy.isPlayingForNowPlaying(macIsPlaying: true, yielded: false))
        #expect(!AudioFocusPolicy.isPlayingForNowPlaying(macIsPlaying: false, yielded: false))
        #expect(!AudioFocusPolicy.isPlayingForNowPlaying(macIsPlaying: true, yielded: true))
        #expect(!AudioFocusPolicy.isPlayingForNowPlaying(macIsPlaying: false, yielded: true))
    }

    @Test("While shown paused, the first lock-screen / AirPods tap resumes without pausing the Mac")
    func firstTapWhileYieldedResumes() {
        for command in [MediaCommand.play, .togglePlayPause] {
            var policy = yielded()
            let decision = policy.media(command)
            #expect(decision.resumeLocally)
            #expect(decision.forward != .pause)
            #expect(decision.forward != .togglePlayPause)
            // Shown paused until the engine has started, then the Mac's state.
            #expect(!AudioFocusPolicy.isPlayingForNowPlaying(macIsPlaying: true, yielded: policy.showsYielded))
            policy.startSucceeded()
            #expect(AudioFocusPolicy.isPlayingForNowPlaying(macIsPlaying: true, yielded: policy.showsYielded))
        }
    }

    @Test("A second interruption after a resume yields again")
    func reYieldsAfterResume() {
        var policy = yielded()
        _ = policy.interruptionEnded(shouldResume: true)
        policy.interruptionBegan()
        #expect(!policy.allowsAutomaticStart)
    }

    // MARK: - Failed resume

    @Test("A resume is unconfirmed (still shown yielded) until the engine starts")
    func resumeUnconfirmedUntilStart() {
        var policy = yielded()
        _ = policy.interruptionEnded(shouldResume: true)
        #expect(policy.allowsAutomaticStart)
        #expect(policy.resumeUnconfirmed)
        #expect(policy.showsYielded)
        policy.startSucceeded()
        #expect(!policy.resumeUnconfirmed)
        #expect(!policy.showsYielded)
        let f1 = policy.startFailed()
        #expect(!f1)
        #expect(policy.state == .owned)
    }

    @Test("A failed automatic resume (polling) goes back to yielded and waits a whole new quiet period")
    func failedPollingResumeRevertsWithoutRetryBurst() {
        var policy = yielded()
        let f2 = policy.foregroundCheck(now: 0, appActive: true, otherAudioPlaying: false)
        #expect(!f2)
        let f3 = policy.foregroundCheck(now: 2, appActive: true, otherAudioPlaying: false)
        #expect(f3)
        let f4 = policy.startFailed()
        #expect(f4)
        #expect(policy.state == .yielded)
        #expect(!policy.allowsAutomaticStart)
        #expect(policy.showsYielded)
        #expect(!policy.resumeUnconfirmed)
        // No retry on the next ticks: the quiet window starts over.
        let f5 = policy.foregroundCheck(now: 3, appActive: true, otherAudioPlaying: false)
        #expect(!f5)
        let f6 = policy.foregroundCheck(now: 4, appActive: true, otherAudioPlaying: false)
        #expect(!f6)
        let f7 = policy.foregroundCheck(now: 5, appActive: true, otherAudioPlaying: false)
        #expect(f7)
    }

    @Test("A failed resume after the secondary-audio hint ends goes back to yielded")
    func failedHintResumeReverts() {
        var policy = yielded()
        let f8 = policy.otherAudioHintEnded(appActive: true, otherAudioPlaying: false)
        #expect(f8)
        let f9 = policy.startFailed()
        #expect(f9)
        #expect(policy.state == .yielded)
        let f10 = policy.foregroundCheck(now: 10, appActive: true, otherAudioPlaying: false)
        #expect(!f10)
    }

    @Test("A failed resume on foreground return goes back to yielded")
    func failedForegroundResumeReverts() {
        var policy = yielded()
        let f11 = policy.appBecameActive(otherAudioPlaying: false)
        #expect(f11)
        let f12 = policy.startFailed()
        #expect(f12)
        #expect(policy.state == .yielded)
        #expect(policy.showsYielded)
    }

    @Test("A failed manual Resume or lock-screen Play stays yielded; the next Play tries again")
    func failedManualResumeStaysYielded() {
        var policy = yielded()
        let f13 = policy.userRequestedPlayback()
        #expect(f13)
        let f14 = policy.startFailed()
        #expect(f14)
        #expect(policy.state == .yielded)
        let decision = policy.media(.play)
        #expect(decision.resumeLocally)
        let f15 = policy.startFailed()
        #expect(f15)
        #expect(policy.state == .yielded)
        let f16 = policy.media(.togglePlayPause).resumeLocally
        #expect(f16)
        policy.startSucceeded()
        #expect(policy.state == .owned)
        #expect(!policy.showsYielded)
    }

    @Test("A failed start while the audio is confirmed owned does not yield (the watchdog retries)")
    func failedStartWhileOwnedDoesNotYield() {
        var policy = AudioFocusPolicy()
        let f17 = policy.startFailed()
        #expect(!f17)
        #expect(policy.state == .owned)
        #expect(!policy.showsYielded)
    }

    @Test("An interruption during an unconfirmed resume yields and clears it")
    func interruptionDuringResumeClearsIt() {
        var policy = yielded()
        policy.userRequestedPlayback()
        policy.interruptionBegan()
        #expect(policy.state == .yielded)
        #expect(!policy.resumeUnconfirmed)
        let f18 = policy.startFailed()
        #expect(!f18)
    }
}

