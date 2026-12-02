import Testing

@testable import BridgeCore

@Suite("MicArmIntent")
struct MicArmIntentTests {
    @Test func toggleShowsOnWhilePendingRearm() {
        // Without this the toggle read off after a refusal and a tap could
        // only arm again.
        #expect(MicArmIntent.toggleIsOn(armed: false, arming: false, rearmPending: true))
    }

    @Test func toggleStatesOtherwise() {
        #expect(MicArmIntent.toggleIsOn(armed: true, arming: false, rearmPending: false))
        #expect(MicArmIntent.toggleIsOn(armed: false, arming: true, rearmPending: false))
        #expect(!MicArmIntent.toggleIsOn(armed: false, arming: false, rearmPending: false))
    }

    @Test func disarmInvalidatesAttemptsInFlight() {
        var intent = MicArmIntent()
        let rearm = intent.beginArm()
        #expect(intent.isCurrent(rearm))
        intent.disarm()
        #expect(!intent.isCurrent(rearm))
        let next = intent.beginArm()
        #expect(intent.isCurrent(next))
    }

    @Test func userDisarmOfPendingRearmNeverStartsCapture() {
        // The refused arm leaves a re-arm pending; the user taps the (on)
        // toggle; the re-arm the policy hands out later must find nothing.
        var focus = AudioFocusPolicy()
        focus.interruptionBegan()
        let decision = focus.captureArmRequested(
            byUser: true, appActive: true, otherAudioPlaying: true)
        #expect(decision == .refuse)
        #expect(focus.captureRearmPending)

        var intent = MicArmIntent()
        let attempt = intent.beginArm()
        intent.disarm()
        focus.captureSettingChangedByUser()

        #expect(!intent.isCurrent(attempt))
        #expect(!focus.captureRearmPending)
        _ = focus.interruptionEnded(shouldResume: true)
        focus.startSucceeded()
        let handedOut = focus.takeCaptureRearm(appActive: true, callInProgress: false)
        #expect(!handedOut)
    }
}
