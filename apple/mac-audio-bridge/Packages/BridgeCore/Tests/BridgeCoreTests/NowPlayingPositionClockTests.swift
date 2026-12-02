import Testing
@testable import BridgeCore

struct NowPlayingPositionClockTests {
    private func track(playing: Bool = true, elapsed: Double? = 30, duration: Double? = 200) -> NowPlayingInfo {
        NowPlayingInfo(title: "Song", isPlaying: playing, duration: duration, elapsed: elapsed)
    }

    @Test("A yield / resume republish of the same track shows the Mac's position now")
    func republishAdvancesWhilePlaying() {
        var clock = NowPlayingPositionClock()
        clock.observe(track(), now: 100)
        #expect(clock.position(now: 100) == 30)
        // Yield 12 s later: same track, the anchor stays.
        clock.observe(track(), now: 112)
        #expect(clock.position(now: 112) == 42)
        // Resume another 20 s later.
        clock.observe(track(), now: 132)
        #expect(clock.position(now: 132) == 62)
    }

    @Test("A paused Mac's position does not advance on a republish")
    func pausedDoesNotAdvance() {
        var clock = NowPlayingPositionClock()
        clock.observe(track(playing: false), now: 0)
        clock.observe(track(playing: false), now: 50)
        #expect(clock.position(now: 50) == 30)
    }

    @Test("The position is clamped to the track's duration")
    func clampedToDuration() {
        var clock = NowPlayingPositionClock()
        clock.observe(track(elapsed: 190, duration: 200), now: 0)
        #expect(clock.position(now: 60) == 200)
    }

    @Test("A live stream without a duration keeps advancing")
    func noDurationNoClamp() {
        var clock = NowPlayingPositionClock()
        clock.observe(track(elapsed: 10, duration: nil), now: 0)
        #expect(clock.position(now: 500) == 510)
    }

    @Test("No elapsed or no track: no position")
    func noPosition() {
        var clock = NowPlayingPositionClock()
        #expect(clock.position(now: 0) == nil)
        clock.observe(track(elapsed: nil), now: 0)
        #expect(clock.position(now: 10) == nil)
    }

    @Test("New track info (another track, or a seek / pause update) moves the anchor")
    func newTrackInfoResetsAnchor() {
        var clock = NowPlayingPositionClock()
        clock.observe(track(), now: 0)
        clock.observe(track(elapsed: 5), now: 40)
        #expect(clock.anchor == 40)
        #expect(clock.position(now: 45) == 10)
        // Removing the track and bringing it back counts as new info too.
        clock.observe(nil, now: 50)
        clock.observe(track(elapsed: 5), now: 60)
        #expect(clock.position(now: 60) == 5)
    }

    @Test("A clock that went back does not move the position backwards")
    func negativeSinceTrack() {
        #expect(NowPlayingPositionClock.position(
            elapsed: 30, isPlaying: true, duration: 200, sinceTrack: -5) == 30)
        #expect(NowPlayingPositionClock.position(
            elapsed: 30, isPlaying: true, duration: 200, sinceTrack: 4.5) == 34.5)
    }
}
