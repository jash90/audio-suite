import Testing
@testable import BridgeCore

struct AudioFocusPolicyTests {
    private func yielded() -> AudioFocusPolicy {
        var policy = AudioFocusPolicy()
        policy.interruptionBegan(appWasSuspended: false)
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

    @Test("The late app-was-suspended notice does not yield")
    func suspendedNoticeDoesNotYield() {
        var policy = AudioFocusPolicy()
        policy.interruptionBegan(appWasSuspended: true)
        #expect(policy.allowsAutomaticStart)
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

    @Test("An explicit user request takes the audio back")
    func userRequestResumes() {
        var policy = yielded()
        policy.userRequestedPlayback()
        #expect(policy.allowsAutomaticStart)
    }

    @Test("A second interruption after a resume yields again")
    func reYieldsAfterResume() {
        var policy = yielded()
        _ = policy.interruptionEnded(shouldResume: true)
        policy.interruptionBegan(appWasSuspended: false)
        #expect(!policy.allowsAutomaticStart)
    }
}
