// The realtime render entry point `suite_ffi_render`, driven from Swift into
// plain memory buffers: no AVAudioEngine, no audio device, nothing audible.
// The stream comes from the Rust test tone over loopback UDP.

import Foundation
import SuiteCore
import XCTest

final class RenderPathTests: XCTestCase {
    /// Exact results with no stream: argument checks, silence, both layouts.
    func testRenderWithoutAStream() throws {
        let receiver = try Receiver.start(config: loopbackConfig("silence"), listener: nil)
        defer { receiver.stop() }
        let renderer = receiver.renderer()
        XCTAssertEqual(renderer.sampleRate(), 48_000)
        let handle = renderer.renderHandle()
        XCTAssertNotEqual(handle, 0)

        var left = [Float](repeating: 1, count: 2048)
        var right = [Float](repeating: 1, count: 2048)
        // A null handle zeroes the buffers and reports 0 frames.
        XCTAssertEqual(suite_ffi_render(0, &left, &right, 512), 0)
        XCTAssertTrue(left[..<512].allSatisfy { $0 == 0 } && right[..<512].allSatisfy { $0 == 0 })
        XCTAssertEqual(left[512], 1, "nothing past the frame count is touched")
        // Zero frames and a null buffer are rejected.
        XCTAssertEqual(suite_ffi_render(handle, &left, &right, 0), 0)
        XCTAssertEqual(suite_ffi_render(handle, nil, &right, 240), 0)
        XCTAssertEqual(renderer.renderCalls(), 0, "rejected calls are not render calls")

        // Before any audio: exact silence, any size (one chunk and several).
        for frames in [1, 240, 1024, 2048] {
            left.withUnsafeMutableBufferPointer { $0.update(repeating: 1) }
            right.withUnsafeMutableBufferPointer { $0.update(repeating: 1) }
            XCTAssertEqual(suite_ffi_render(handle, &left, &right, UInt32(frames)), UInt32(frames))
            XCTAssertTrue(left[..<frames].allSatisfy { $0 == 0 }, "left, \(frames) frames")
            XCTAssertTrue(right[..<frames].allSatisfy { $0 == 0 }, "right, \(frames) frames")
        }
        // Interleaved: `right` NULL, 2 * frames samples in `left`.
        left.withUnsafeMutableBufferPointer { $0.update(repeating: 1) }
        XCTAssertEqual(suite_ffi_render(handle, &left, nil, 1000), 1000)
        XCTAssertTrue(left[..<2000].allSatisfy { $0 == 0 })
        XCTAssertEqual(left[2000], 1)

        let stats = receiver.stats()
        XCTAssertEqual(stats.renderCalls, 5)
        XCTAssertEqual(stats.renderedFrames, 1 + 240 + 1024 + 2048 + 1000)
        XCTAssertEqual(renderer.renderCalls(), 5)
        XCTAssertEqual(stats.received, 0)
    }

    /// The test tone through the jitter buffer and the playout reader:
    /// Opus for 1.5 s, then PCM16; a fade-out and a restart while it plays.
    func testRenderPathPlaysTheTestTone() throws {
        let events = Events()
        // Watchdog off: the fade-out below silences the output on purpose.
        let receiver = try Receiver.start(config: loopbackConfig("tone", watchdog: false), listener: events)
        defer { receiver.stop() }
        let renderer = receiver.renderer()
        renderer.setOutputLatency(ioBufferMs: 5, outputLatencyMs: 2.5)

        // Wall time follows stream time (the sender is paced too): Opus
        // 0-1.5 s, PCM16 1.5-5 s; fade-out at 3 s, restart at 3.3 s, capture
        // until 4.6 s.
        let capture = CaptureThread(
            handle: renderer.renderHandle(), duration: 4.6,
            actions: [(at: 3.0, run: { renderer.beginFadeOut() }), (at: 3.3, run: { renderer.restart() })])
        capture.start()
        startTestTone(port: receiver.udpPort(), frames: 1000, opusFrames: 300)
        XCTAssertTrue(capture.wait(), "capture thread finished")
        let callbacks = capture.callbacks
        let frames = CaptureThread.frames
        XCTAssertEqual(capture.written, callbacks * frames, "every callback filled")
        let (fadeAt, restartAt) = (capture.actionIndex[0], capture.actionIndex[1])
        XCTAssertGreaterThan(fadeAt, 0, "fade-out ran")
        XCTAssertGreaterThanOrEqual(restartAt - fadeAt, 3, "at least 15 ms of callbacks between fade-out and restart")
        guard fadeAt > 0, restartAt - fadeAt >= 3 else { return }

        // Events: the sender, then Opus, then PCM16 at 5 ms frames.
        XCTAssertTrue(events.any { if case .senderChanged(let address) = $0 { return address != nil }; return false })
        let codecs = events.all.compactMap { event -> Codec? in
            if case .codecChanged(let codec, 5, _) = event { return codec }
            return nil
        }
        XCTAssertEqual(codecs.first, .opus, "\(codecs)")
        XCTAssertTrue(codecs.contains(.pcm16), "\(codecs)")

        let left = capture.samples(capture.left, callbacks: 0..<callbacks)
        let right = capture.samples(capture.right, callbacks: 0..<callbacks)
        XCTAssertTrue(left.allSatisfy { $0.isFinite && abs($0) <= 1 }, "finite, in range")
        // The tone is the same on both channels. Opus codes stereo jointly,
        // so there they differ by coding noise; PCM16 windows are compared
        // per channel below.
        let stereoError = zip(left, right).reduce(Float(0)) { max($0, abs($1.0 - $1.1)) }
        XCTAssertLessThan(stereoError, 0.05, "max |left - right|")
        // Nothing plays before the first packet: the first callback is exact silence.
        XCTAssertTrue(capture.samples(capture.left, callbacks: 0..<1).allSatisfy { $0 == 0 })

        // Opus part (0.25-1.25 s): a 440 Hz sine at about 0.5.
        let opusCallbacks = capture.callbacks(from: 0.25, to: 1.25)
        let opus = capture.samples(capture.left, callbacks: opusCallbacks)
        let peak = opus.reduce(Float(0)) { max($0, abs($1)) }
        XCTAssertGreaterThan(peak, 0.4, "Opus peak")
        XCTAssertLessThan(peak, 0.6, "Opus peak")
        let opusWindows = stride(from: 0, to: opus.count - 960, by: 960).map {
            UnsafeBufferPointer(rebasing: opus[$0..<($0 + 960)])
        }
        let tonal = opusWindows.filter { window in
            let at440 = goertzel(window, frequency: 440)
            return rms(window) > 0.3 && at440 > 100 * goertzel(window, frequency: 1000)
                && at440 > 100 * goertzel(window, frequency: 220)
        }.count
        XCTAssertGreaterThanOrEqual(tonal, 10, "Opus windows dominated by 440 Hz (of \(opusWindows.count))")

        // PCM16 part: bit-exact against the analytic tone. Count 5 ms
        // windows (one packet) whose two channels equal the sine at some
        // stream offset within a quarter LSB, anywhere outside the fade.
        // Under host load the loopback sender and this thread wake late and
        // the jitter buffer conceals and crossfades, so 100 ms is required,
        // not every window.
        let exactWindow = { (start: Int) in
            matchesPCM16Tone(capture.samples(capture.left, start..<(start + frames)),
                             capture.samples(capture.right, start..<(start + frames)), tolerance: 0.25 / 32_768)
        }
        let pcmCallbacks = Array(capture.callbacks(from: 1.5, to: 3.0).lowerBound..<fadeAt) + Array(restartAt..<callbacks)
        let exact = pcmCallbacks.filter { exactWindow($0 * frames) }.count
        XCTAssertGreaterThanOrEqual(exact, 20, "bit-exact PCM16 windows (of \(pcmCallbacks.count))")
        // Control: the lossy Opus part never passes that comparison.
        let opusExact = opusCallbacks.filter { exactWindow($0 * frames) }.count
        XCTAssertEqual(opusExact, 0, "Opus windows matching the PCM16 tone exactly")

        // Fade-out: a 10 ms linear ramp (gain -1/480 per frame) down to
        // exact silence until the restart.
        let fade = capture.samples(capture.left, callbacks: fadeAt..<restartAt)
        for (i, sample) in fade.enumerated() {
            let bound = i < 480 ? 0.5 * max(0, 1 - Float(i - 1) / 480) + 0.002 : 0
            if abs(sample) > bound {
                XCTFail("fade-out frame \(i): \(sample) above \(bound)")
                break
            }
        }

        // Restart: the buffer refills and the tone returns.
        let resumed = capture.samples(capture.left, callbacks: restartAt..<callbacks)
        XCTAssertGreaterThan(resumed.reduce(Float(0)) { max($0, abs($1)) }, 0.4, "tone after restart")

        let stats = receiver.stats()
        XCTAssertEqual(stats.renderCalls, UInt64(callbacks))
        XCTAssertEqual(stats.renderedFrames, UInt64(callbacks * frames))
        XCTAssertGreaterThanOrEqual(stats.datagrams, 600, "datagrams of the about 920 sent so far")
        XCTAssertGreaterThan(stats.received, 0)
        XCTAssertEqual(stats.codec, .pcm16)
        XCTAssertEqual(stats.outputMs, 7.5)
        XCTAssertNotNil(stats.sender)
        XCTAssertEqual(stats.senderNetwork, .loopback)
        print("render path: \(callbacks) callbacks, \(exact)/\(pcmCallbacks.count) bit-exact PCM16 windows,",
              "\(tonal)/\(opusWindows.count) tonal Opus windows, max |L - R| \(stereoError),",
              "lost \(stats.lost), underruns \(stats.underruns), concealed \(stats.concealedFrames),",
              "trimmed \(stats.trimmed), overflow dropped \(stats.overflowDropped), crossfades \(stats.crossfades),",
              "rebuffers \(stats.rebuffers), max callback gap \(stats.maxCallbackGapMs) ms")
    }
}
