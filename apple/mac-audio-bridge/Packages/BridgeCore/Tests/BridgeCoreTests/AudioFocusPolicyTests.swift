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

    // MARK: - Background retry of a failed system resume

    /// Yielded, then a `.shouldResume` resume whose start failed.
    private func failedSystemResume() -> AudioFocusPolicy {
        var policy = yielded()
        _ = policy.interruptionEnded(shouldResume: true)
        policy.startFailed()
        return policy
    }

    @Test("Background retries are paced like the watchdog: 1, 2, 4, 8, 16, then 30 s")
    func retryDelays() {
        let delays = (1...7).map { AudioFocusPolicy.retryDelay(attempt: $0) }
        #expect(delays == [1, 2, 4, 8, 16, 30, 30])
    }

    @Test("A failed system resume in the background retries with growing delays until a start succeeds")
    func failedSystemResumeRetriesInBackground() {
        var policy = failedSystemResume()
        #expect(policy.retryPending)
        #expect(policy.state == .yielded)
        // The first check schedules the attempt 1 s later.
        let b1 = policy.backgroundRetryCheck(now: 100, appActive: false, otherAudioPlaying: false)
        #expect(!b1)
        let b2 = policy.backgroundRetryCheck(now: 100.5, appActive: false, otherAudioPlaying: false)
        #expect(!b2)
        let b3 = policy.backgroundRetryCheck(now: 101, appActive: false, otherAudioPlaying: false)
        #expect(b3)
        #expect(policy.allowsAutomaticStart)
        // Fails again: the next one waits 2 s.
        let b4 = policy.startFailed()
        #expect(b4)
        #expect(policy.failedResumeRetries == 2)
        let b5 = policy.backgroundRetryCheck(now: 102, appActive: false, otherAudioPlaying: false)
        #expect(!b5)
        let b6 = policy.backgroundRetryCheck(now: 103, appActive: false, otherAudioPlaying: false)
        #expect(!b6)
        let b7 = policy.backgroundRetryCheck(now: 104, appActive: false, otherAudioPlaying: false)
        #expect(b7)
        // Succeeds: the series ends.
        policy.startSucceeded()
        #expect(!policy.retryPending)
        #expect(policy.state == .owned)
        let b8 = policy.backgroundRetryCheck(now: 200, appActive: false, otherAudioPlaying: false)
        #expect(!b8)
    }

    @Test("Another app seen playing ends the retry series (it keeps the session)")
    func otherAudioEndsRetries() {
        var policy = failedSystemResume()
        let b9 = policy.backgroundRetryCheck(now: 0, appActive: false, otherAudioPlaying: false)
        #expect(!b9)
        let b10 = policy.backgroundRetryCheck(now: 1, appActive: false, otherAudioPlaying: true)
        #expect(!b10)
        #expect(!policy.retryPending)
        let b11 = policy.backgroundRetryCheck(now: 60, appActive: false, otherAudioPlaying: false)
        #expect(!b11)
        #expect(!policy.allowsAutomaticStart)
    }

    @Test("Any user command while yielded ends the retry series")
    func userCommandEndsRetries() {
        for command in MediaCommand.allCases {
            var policy = failedSystemResume()
            _ = policy.media(command)
            #expect(!policy.retryPending)
        }
        var policy = failedSystemResume()
        policy.userRequestedPlayback()
        #expect(!policy.retryPending)
        // The user's own resume failing does not start a series either.
        policy.startFailed()
        #expect(!policy.retryPending)
        let b12 = policy.backgroundRetryCheck(now: 60, appActive: false, otherAudioPlaying: false)
        #expect(!b12)
    }

    @Test("A call postpones a background retry; in the foreground the quiet-period check has it")
    func retryWaitsForCallAndForeground() {
        var policy = failedSystemResume()
        let b13 = policy.backgroundRetryCheck(now: 0, appActive: false, otherAudioPlaying: false)
        #expect(!b13)
        let b14 = policy.backgroundRetryCheck(
            now: 5, appActive: false, otherAudioPlaying: false, callInProgress: true)
        #expect(!b14)
        #expect(policy.retryPending)
        let b15 = policy.backgroundRetryCheck(now: 6, appActive: true, otherAudioPlaying: false)
        #expect(!b15)
        let b16 = policy.backgroundRetryCheck(now: 7, appActive: false, otherAudioPlaying: false)
        #expect(b16)
    }

    @Test("A new interruption ends the retry series")
    func interruptionEndsRetries() {
        var policy = failedSystemResume()
        policy.interruptionBegan()
        #expect(!policy.retryPending)
    }

    @Test("Only a system resume starts the series; a failed foreground resume continues one")
    func automaticFailureDoesNotStartRetries() {
        var policy = yielded()
        let b17 = policy.appBecameActive(otherAudioPlaying: false)
        #expect(b17)
        policy.startFailed()
        #expect(!policy.retryPending)
        var series = failedSystemResume()
        let b18 = series.appBecameActive(otherAudioPlaying: false)
        #expect(b18)
        series.startFailed()
        #expect(series.failedResumeRetries == 2)
    }

    // MARK: - Microphone re-arm after a failed resume

    @Test("A failed resume that dropped the mic re-arms it once resumed, in the foreground, with no call")
    func captureRearmAfterResume() {
        var policy = yielded()
        policy.userRequestedPlayback()
        policy.startFailed(captureDropped: true)
        #expect(policy.captureRearmPending)
        // Yielded, or the resume not yet confirmed: not yet.
        let b19 = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(!b19)
        policy.userRequestedPlayback()
        let b20 = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(!b20)
        policy.startSucceeded()
        // In the background or during a call: it waits.
        let b21 = policy.takeCaptureRearm(appActive: false, callInProgress: false)
        #expect(!b21)
        let b22 = policy.takeCaptureRearm(appActive: true, callInProgress: true)
        #expect(!b22)
        let b23 = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(b23)
        // Handed out once.
        let b24 = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(!b24)
    }

    @Test("No re-arm after a failed resume without the mic, or once the user changed the mic setting")
    func noCaptureRearm() {
        var policy = yielded()
        policy.userRequestedPlayback()
        policy.startFailed()
        #expect(!policy.captureRearmPending)
        var changed = yielded()
        changed.userRequestedPlayback()
        changed.startFailed(captureDropped: true)
        changed.captureSettingChangedByUser()
        changed.userRequestedPlayback()
        changed.startSucceeded()
        let b25 = changed.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(!b25)
    }

    // MARK: - A microphone arm while another app holds the audio

    @Test("An arm while owned arms; a user arm drops a pending re-arm, an automatic one keeps it")
    func captureArmWhileOwned() {
        var policy = AudioFocusPolicy()
        policy.captureArmRefused()
        let automatic = policy.captureArmRequested(byUser: false, appActive: true, otherAudioPlaying: false)
        #expect(automatic == .arm)
        #expect(policy.captureRearmPending)
        let user = policy.captureArmRequested(byUser: true, appActive: true, otherAudioPlaying: false)
        #expect(user == .arm)
        #expect(!policy.captureRearmPending)
    }

    @Test("An arm while yielded in the foreground with nothing else playing resumes, then arms")
    func captureArmResumesWhenQuiet() {
        var policy = failedSystemResume()
        let decision = policy.captureArmRequested(byUser: false, appActive: true, otherAudioPlaying: false)
        #expect(decision == .resumeAndArm)
        #expect(policy.allowsAutomaticStart)
        #expect(!policy.retryPending)
    }

    @Test("An arm while another app plays, in the background or during a call is refused and leaves a re-arm")
    func captureArmRefusedWhileYielded() {
        for (active, other, call) in [(true, true, false), (false, false, false), (true, false, true)] {
            var policy = yielded()
            let decision = policy.captureArmRequested(
                byUser: false, appActive: active, otherAudioPlaying: other, callInProgress: call)
            #expect(decision == .refuse)
            #expect(!policy.allowsAutomaticStart)
            #expect(policy.captureRearmPending)
        }
        // The user's own arm, refused the same way, still wants the mic.
        var policy = yielded()
        let decision = policy.captureArmRequested(byUser: true, appActive: true, otherAudioPlaying: true)
        #expect(decision == .refuse)
        #expect(policy.captureRearmPending)
    }

    @Test("A re-arm pending from a failed resume survives an automatic arm refused during a PiP video")
    func rearmSurvivesRefusedAutomaticArm() {
        // A failed background resume dropped the mic.
        var policy = failedSystemResume()
        policy.interruptionBegan()
        _ = policy.interruptionEnded(shouldResume: true)
        policy.startFailed(captureDropped: true)
        #expect(policy.captureRearmPending)
        // The user opens the app while a PiP video plays: the foreground
        // re-arm of the dropped mic is refused, the re-arm stays pending.
        let active = policy.appBecameActive(otherAudioPlaying: true)
        #expect(!active)
        let decision = policy.captureArmRequested(byUser: false, appActive: true, otherAudioPlaying: true)
        #expect(decision == .refuse)
        #expect(policy.captureRearmPending)
        // The video stops: the quiet-period check resumes, the engine starts
        // and the mic is handed back.
        let q1 = policy.foregroundCheck(now: 0, appActive: true, otherAudioPlaying: false)
        #expect(!q1)
        let q2 = policy.foregroundCheck(now: AudioFocusPolicy.foregroundQuietPeriod, appActive: true, otherAudioPlaying: false)
        #expect(q2)
        policy.startSucceeded()
        let rearm = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(rearm)
    }

    @Test("A handed-out re-arm refused again (another interruption meanwhile) is pending again")
    func handedOutRearmRefusedAgain() {
        var policy = yielded()
        policy.captureArmRefused()
        policy.userRequestedPlayback()
        policy.startSucceeded()
        let rearm = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(rearm)
        #expect(!policy.captureRearmPending)
        policy.interruptionBegan()
        let decision = policy.captureArmRequested(byUser: false, appActive: true, otherAudioPlaying: true)
        #expect(decision == .refuse)
        #expect(policy.captureRearmPending)
    }

    @Test("A running capture or the user's toggle clears the re-arm")
    func captureStartedClearsRearm() {
        var policy = AudioFocusPolicy()
        policy.captureArmRefused()
        policy.captureStarted()
        #expect(!policy.captureRearmPending)
        policy.captureArmRefused()
        policy.captureSettingChangedByUser()
        #expect(!policy.captureRearmPending)
    }

    // MARK: - Background time for the retry series

    @Test("Background time is wanted while a retry series is pending, including during an attempt")
    func backgroundTimeFollowsSeries() {
        var policy = yielded()
        #expect(!policy.needsBackgroundTime)
        _ = policy.interruptionEnded(shouldResume: true)
        #expect(!policy.needsBackgroundTime)
        policy.startFailed()
        #expect(policy.needsBackgroundTime)
        _ = policy.backgroundRetryCheck(now: 0, appActive: false, otherAudioPlaying: false)
        let attempt = policy.backgroundRetryCheck(now: 1, appActive: false, otherAudioPlaying: false)
        #expect(attempt)
        // The attempt is not settled yet: keep the time.
        #expect(policy.needsBackgroundTime)
        policy.startSucceeded()
        #expect(!policy.needsBackgroundTime)
    }

    @Test("Expired background time pauses the series without dropping it; no attempt until a wake-up")
    func expiryPausesSeries() {
        var policy = failedSystemResume()
        _ = policy.backgroundRetryCheck(now: 0, appActive: false, otherAudioPlaying: false)
        policy.backgroundTimeExpired()
        #expect(policy.retryPending)
        #expect(policy.retryPaused)
        #expect(!policy.needsBackgroundTime)
        let late = policy.backgroundRetryCheck(now: 100, appActive: false, otherAudioPlaying: false)
        #expect(!late)
        #expect(!policy.allowsAutomaticStart)
    }

    @Test("A route change or a foreground return wakes a paused series: the next attempt is due at once")
    func wakeUpContinuesPausedSeries() {
        var policy = failedSystemResume()
        policy.backgroundTimeExpired()
        policy.retryWakeUp(now: 500)
        #expect(!policy.retryPaused)
        #expect(policy.needsBackgroundTime)
        let attempt = policy.backgroundRetryCheck(now: 500, appActive: false, otherAudioPlaying: false)
        #expect(attempt)
        policy.startFailed()
        #expect(policy.failedResumeRetries == 2)
        #expect(policy.needsBackgroundTime)
    }

    @Test("A wake-up leaves a running series' schedule alone and does nothing without a series")
    func wakeUpWithoutPause() {
        var policy = failedSystemResume()
        _ = policy.backgroundRetryCheck(now: 10, appActive: false, otherAudioPlaying: false)
        policy.retryWakeUp(now: 10.5)
        let early = policy.backgroundRetryCheck(now: 10.5, appActive: false, otherAudioPlaying: false)
        #expect(!early)
        let due = policy.backgroundRetryCheck(now: 11, appActive: false, otherAudioPlaying: false)
        #expect(due)
        var idle = yielded()
        idle.retryWakeUp(now: 0)
        #expect(!idle.retryPending)
        #expect(!idle.needsBackgroundTime)
    }

    @Test("An interruption ending with shouldResume wakes a paused series and is its next attempt")
    func shouldResumeWakesPausedSeries() {
        var policy = failedSystemResume()
        policy.backgroundTimeExpired()
        let resume = policy.interruptionEnded(shouldResume: true)
        #expect(resume)
        #expect(policy.needsBackgroundTime)
        policy.startFailed()
        #expect(policy.failedResumeRetries == 2)
        #expect(!policy.retryPaused)
    }

    @Test("A paused series still ends on success, a user command, a new interruption or other audio")
    func pausedSeriesEnds() {
        var success = failedSystemResume()
        success.backgroundTimeExpired()
        success.userRequestedPlayback()
        success.startSucceeded()
        #expect(!success.retryPending && !success.retryPaused)
        var command = failedSystemResume()
        command.backgroundTimeExpired()
        _ = command.media(.pause)
        #expect(!command.retryPending && !command.retryPaused)
        var interrupted = failedSystemResume()
        interrupted.backgroundTimeExpired()
        interrupted.interruptionBegan()
        #expect(!interrupted.retryPending && !interrupted.retryPaused)
        var other = failedSystemResume()
        other.backgroundTimeExpired()
        other.retryWakeUp(now: 0)
        _ = other.backgroundRetryCheck(now: 0, appActive: false, otherAudioPlaying: true)
        #expect(!other.retryPending && !other.needsBackgroundTime)
    }

    @Test("Expiry without a series changes nothing")
    func expiryWithoutSeries() {
        var policy = yielded()
        policy.backgroundTimeExpired()
        #expect(!policy.retryPaused)
    }

    // MARK: - Toggle while yielded and the Mac paused

    @Test("Toggle while yielded and the Mac paused resumes locally and plays the Mac in one tap")
    func toggleWhileYieldedStartsPausedMac() {
        var paused = yielded()
        let decision = paused.media(.togglePlayPause, macIsPlaying: false)
        #expect(decision == AudioFocusPolicy.MediaDecision(resumeLocally: true, forward: .play))
        #expect(paused.allowsAutomaticStart)
        var playing = yielded()
        let consumed = playing.media(.togglePlayPause, macIsPlaying: true)
        #expect(consumed == AudioFocusPolicy.MediaDecision(resumeLocally: true, forward: nil))
        var unknown = yielded()
        let unknownDecision = unknown.media(.togglePlayPause, macIsPlaying: nil)
        #expect(unknownDecision == AudioFocusPolicy.MediaDecision(resumeLocally: true, forward: nil))
        // While owned the toggle goes to the Mac unchanged, whatever it reports.
        var owned = AudioFocusPolicy()
        let ownedDecision = owned.media(.togglePlayPause, macIsPlaying: false)
        #expect(ownedDecision == AudioFocusPolicy.MediaDecision(resumeLocally: false, forward: .togglePlayPause))
    }

    @Test("An arm that resumed, whose resume then failed, keeps the re-arm for the next successful resume")
    func armWhoseResumeFailedKeepsRearm() {
        var policy = yielded()
        let decision = policy.captureArmRequested(byUser: false, appActive: true, otherAudioPlaying: false)
        #expect(decision == .resumeAndArm)
        let reverted = policy.startFailed(captureDropped: true)
        #expect(reverted)
        policy.captureArmRefused()
        #expect(policy.captureRearmPending)
        let early = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(!early)
        policy.userRequestedPlayback()
        policy.startSucceeded()
        let rearm = policy.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(rearm)
    }
}
