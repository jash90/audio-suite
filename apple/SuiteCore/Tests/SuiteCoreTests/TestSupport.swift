// Helpers of the SuiteCore simulator tests. The Rust side of the fake Mac and
// the test tone (`FakeMac`, `startTestTone`) exists only in the `testing`
// variant of the package (see Package.swift).

import Foundation
import SuiteCore
import XCTest

/// Polls `condition` until it holds or `timeout` seconds pass (the host may
/// be loaded; the M4.1 host test uses the same 20 s).
func eventually(
    _ what: String, timeout: TimeInterval = 20, file: StaticString = #filePath, line: UInt = #line,
    _ condition: () -> Bool
) {
    let deadline = Date().addingTimeInterval(timeout)
    while !condition() {
        if Date() >= deadline {
            XCTFail("timed out waiting for \(what)", file: file, line: line)
            return
        }
        Thread.sleep(forTimeInterval: 0.01)
    }
}

/// Records the session's events (called on the session's event thread).
final class Events: ReceiverListener, @unchecked Sendable {
    private let lock = NSLock()
    private var events: [ReceiverEvent] = []

    func onEvent(event: ReceiverEvent) {
        lock.lock()
        events.append(event)
        lock.unlock()
    }

    var all: [ReceiverEvent] {
        lock.lock()
        defer { lock.unlock() }
        return events
    }

    func any(_ match: (ReceiverEvent) -> Bool) -> Bool {
        all.contains(where: match)
    }
}

/// A receiver config on loopback: any UDP port, IPv4 only.
func loopbackConfig(_ id: String, source: SourceTarget = .none, watchdog: Bool = true) -> ReceiverConfig {
    var config = defaultReceiverConfig(receiverId: id, advertisedName: "Sim Phone \(id)")
    config.udpPort = 0
    config.ipv6 = false
    config.source = source
    config.connectOnStatus = true
    config.watchdog = watchdog
    return config
}

/// An audio thread in place of the AVAudioSourceNode render block: calls
/// `suite_ffi_render` for 240 frames every 5 ms into two channel buffers and
/// appends them to a preallocated capture, for `duration` seconds. No audio
/// device is involved. Each action runs on this thread before the first
/// callback at or after its time (fade-out, restart); the capture records
/// the time of every callback and the callback index of every action, so a
/// loaded host that wakes the thread late shifts the indices, not the
/// analysis.
final class CaptureThread: @unchecked Sendable {
    static let frames = 240

    let capacity: Int
    let left: UnsafeMutablePointer<Float>
    let right: UnsafeMutablePointer<Float>
    /// Seconds since the start, per callback.
    let times: UnsafeMutablePointer<Double>
    private(set) var callbacks = 0
    private(set) var written = 0
    /// Callback index each action ran before.
    private(set) var actionIndex: [Int]
    private let handle: UInt64
    private let duration: TimeInterval
    private let actions: [(at: TimeInterval, run: () -> Void)]
    private let done = DispatchSemaphore(value: 0)

    init(handle: UInt64, duration: TimeInterval, actions: [(at: TimeInterval, run: () -> Void)] = []) {
        self.handle = handle
        self.duration = duration
        self.actions = actions.sorted { $0.at < $1.at }
        actionIndex = Array(repeating: -1, count: actions.count)
        capacity = Int(duration * 200) + 1
        left = .allocate(capacity: capacity * Self.frames)
        right = .allocate(capacity: capacity * Self.frames)
        times = .allocate(capacity: capacity)
        left.initialize(repeating: .nan, count: capacity * Self.frames)
        right.initialize(repeating: .nan, count: capacity * Self.frames)
        times.initialize(repeating: .infinity, count: capacity)
    }

    deinit {
        left.deallocate()
        right.deallocate()
        times.deallocate()
    }

    func start() {
        let thread = Thread { [self] in
            let start = Date()
            var next = start
            var pending = 0
            for n in 0..<capacity {
                let now = Date().timeIntervalSince(start)
                if now >= duration { break }
                while pending < actions.count, actions[pending].at <= now {
                    actions[pending].run()
                    actionIndex[pending] = n
                    pending += 1
                }
                times[n] = now
                let offset = n * Self.frames
                written += Int(suite_ffi_render(handle, left + offset, right + offset, UInt32(Self.frames)))
                callbacks = n + 1
                // Like a device that missed its deadline: a late callback
                // moves the schedule instead of bursting to catch up (a burst
                // drains the jitter buffer in one go).
                next = max(next.addingTimeInterval(0.005), Date().addingTimeInterval(-0.005))
                let wait = next.timeIntervalSinceNow
                if wait > 0 { Thread.sleep(forTimeInterval: wait) }
            }
            done.signal()
        }
        thread.qualityOfService = .userInteractive
        thread.start()
    }

    func wait() -> Bool {
        done.wait(timeout: .now() + duration + 30) == .success
    }

    /// Indices of the callbacks made between `from` and `to` seconds.
    func callbacks(from: TimeInterval, to: TimeInterval) -> Range<Int> {
        let first = (0..<callbacks).first { times[$0] >= from } ?? callbacks
        let end = (0..<callbacks).first { times[$0] >= to } ?? callbacks
        return first..<max(first, end)
    }

    /// Samples of `channel` for the callbacks `range`.
    func samples(_ channel: UnsafeMutablePointer<Float>, callbacks range: Range<Int>) -> UnsafeBufferPointer<Float> {
        UnsafeBufferPointer(start: channel + range.lowerBound * Self.frames, count: range.count * Self.frames)
    }

    func samples(_ channel: UnsafeMutablePointer<Float>, _ range: Range<Int>) -> UnsafeBufferPointer<Float> {
        UnsafeBufferPointer(start: channel + range.lowerBound, count: range.count)
    }
}

/// The test tone of `crates/suite-ffi/src/test_support.rs` after the PCM16
/// round trip: a 440 Hz sine at 0.5, `(v * 32767) as i16` on the sender
/// (truncating), `i16 / 32768` in the playout reader. Exact sample `n` of
/// the stream.
func pcm16ToneSample(_ n: Int) -> Float {
    let v = Float(0.5 * sin(2.0 * Double.pi * 440.0 * Double(n) / 48_000.0))
    return Float(Int16(v * 32_767.0)) / 32_768.0
}

/// The sine repeats exactly every 1200 samples (440 / 48000 = 11 / 1200).
let tonePeriod = 1200

let pcm16Tone = (0..<tonePeriod).map(pcm16ToneSample)

/// Whether both channel windows equal the PCM16 tone at the same stream
/// offset, within `tolerance`.
func matchesPCM16Tone(
    _ left: UnsafeBufferPointer<Float>, _ right: UnsafeBufferPointer<Float>, tolerance: Float
) -> Bool {
    offsets: for k in 0..<tonePeriod {
        for i in 0..<left.count {
            let expected = pcm16Tone[(k + i) % tonePeriod]
            if abs(left[i] - expected) > tolerance || abs(right[i] - expected) > tolerance { continue offsets }
        }
        return true
    }
    return false
}

/// Goertzel power of `frequency` in `samples` at 48 kHz.
func goertzel(_ samples: UnsafeBufferPointer<Float>, frequency: Double) -> Double {
    let coefficient = 2 * cos(2 * Double.pi * frequency / 48_000)
    var s1 = 0.0
    var s2 = 0.0
    for x in samples {
        let s0 = Double(x) + coefficient * s1 - s2
        s2 = s1
        s1 = s0
    }
    return s1 * s1 + s2 * s2 - coefficient * s1 * s2
}

func rms(_ samples: UnsafeBufferPointer<Float>) -> Double {
    guard !samples.isEmpty else { return 0 }
    return (samples.reduce(0.0) { $0 + Double($1) * Double($1) } / Double(samples.count)).squareRoot()
}
