// Host test of the generated Swift bindings (macOS, plain swiftc; no Xcode
// project). Compiled together with the generated suite_ffi.swift by
// crates/suite-ffi/scripts/test-bindings.sh. Exits non-zero on failure.

import Foundation
import MallocProbe
import SuiteFFIRender

func check(_ condition: @autoclosure () -> Bool, _ message: String) {
    if !condition() {
        FileHandle.standardError.write("FAIL: \(message)\n".data(using: .utf8)!)
        exit(1)
    }
}

/// Polls `condition` until it holds or 20 s pass (the host may be loaded).
func eventually(_ what: String, _ condition: () -> Bool) {
    let deadline = Date().addingTimeInterval(20)
    while !condition() {
        check(Date() < deadline, "timed out waiting for \(what)")
        Thread.sleep(forTimeInterval: 0.01)
    }
}

final class Events: ReceiverListener, @unchecked Sendable {
    private let lock = NSLock()
    private var events: [ReceiverEvent] = []

    func onEvent(event: ReceiverEvent) {
        lock.lock()
        events.append(event)
        lock.unlock()
    }

    func any(_ match: (ReceiverEvent) -> Bool) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return events.contains(where: match)
    }
}

/// An audio thread like the AVAudioSourceNode render block: 240 frames
/// every 5 ms into two channel buffers, through the C entry point.
final class AudioThread: @unchecked Sendable {
    private let handle: UInt64
    private let left = UnsafeMutablePointer<Float>.allocate(capacity: 4096)
    private let right = UnsafeMutablePointer<Float>.allocate(capacity: 4096)
    private let lock = NSLock()
    private var running = true
    private var loudest: Float = 0
    private var thread: Thread?

    init(handle: UInt64) {
        self.handle = handle
    }

    var peak: Float {
        lock.lock()
        defer { lock.unlock() }
        return loudest
    }

    func start() {
        let thread = Thread { [self] in
            let start = Date()
            var n = 0.0
            while true {
                lock.lock()
                let keepGoing = running
                lock.unlock()
                if !keepGoing { break }
                let written = suite_ffi_render(handle, left, right, 240)
                var top: Float = 0
                for i in 0..<Int(written) { top = max(top, abs(left[i]), abs(right[i])) }
                lock.lock()
                loudest = max(loudest, top)
                lock.unlock()
                n += 1
                let wait = start.addingTimeInterval(n * 0.005).timeIntervalSinceNow
                if wait > 0 { Thread.sleep(forTimeInterval: wait) }
            }
        }
        self.thread = thread
        thread.start()
    }

    func stop() {
        lock.lock()
        running = false
        lock.unlock()
        Thread.sleep(forTimeInterval: 0.05)
    }

    /// Mallocs on a fresh thread while `body` runs `count` times, or nil when
    /// the probe cannot see allocations (its positive control fails).
    static func countAllocations(_ count: Int, _ body: @escaping @Sendable () -> Void) -> Int? {
        var result: Int?
        let done = DispatchSemaphore(value: 0)
        let thread = Thread {
            // Warm up (lazy one-time initialisation of the binding).
            body()
            malloc_probe_start()
            malloc_probe_control()
            let controlCount = malloc_probe_stop()
            if controlCount >= 1 {
                malloc_probe_start()
                for _ in 0..<count { body() }
                result = Int(malloc_probe_stop())
            }
            done.signal()
        }
        thread.start()
        done.wait()
        return result
    }
}

check(!engineVersion().isEmpty, "engine version")
check(receiverServiceName(deviceName: " Swift Phone ", suffix: "AB12") == "Swift Phone AB12", "service name")

// A session against the fake Mac.
let mac = FakeMac.start(name: "Swift Mac")
let events = Events()
var config = defaultReceiverConfig(receiverId: "rid-swift", advertisedName: "Swift Phone AB12")
config.udpPort = 0
config.ipv6 = false
config.source = .host(host: "127.0.0.1", port: mac.port())
config.connectOnStatus = true
let receiver = try Receiver.start(config: config, listener: events)
check(receiver.udpPort() != 0, "udp port")

eventually("control connected") { events.any { if case .controlConnected = $0 { return true }; return false } }
eventually("status") {
    events.any { if case .sourceStatus(let status) = $0 { return status.name == "Swift Mac" }; return false }
}
eventually("connect on status") { mac.received().contains("connect") }
try receiver.setVolume(volume: 0.5)
try receiver.setQuality(quality: .opus96)
try receiver.media(command: .togglePlayPause)
eventually("control actions") { ["setVolume", "setQuality", "media"].allSatisfy(mac.received().contains) }

// Audio through the C render function.
let renderer = receiver.renderer()
renderer.setOutputLatency(ioBufferMs: 5.0, outputLatencyMs: 2.5)
let audio = AudioThread(handle: renderer.renderHandle())
audio.start()
startTestTone(port: receiver.udpPort(), frames: 600, opusFrames: 300)
eventually("sender") { events.any { if case .senderChanged(let a) = $0 { return a != nil }; return false } }
eventually("opus") { events.any { if case .codecChanged(.opus, _, _) = $0 { return true }; return false } }
eventually("pcm16") { events.any { if case .codecChanged(.pcm16, 5, _) = $0 { return true }; return false } }
eventually("audible") { audio.peak > 0.3 }
let stats = receiver.stats()
check(stats.renderCalls > 100, "render calls \(stats.renderCalls)")
check(stats.outputMs == 7.5, "output ms \(stats.outputMs)")
check(stats.sourceName == "Swift Mac", "source name")
let line = receiver.statsJsonLine()
check(line.contains("\"engine\":\"rust\"") && line.contains("\"renderCalls\""), "stats line \(line)")
audio.stop()

// Allocation evidence on the calling thread: the C render function and a
// scalar UniFFI method call (handle clone + call), 2,000 calls each.
let handle = renderer.renderHandle()
let probeLeft = UnsafeMutablePointer<Float>.allocate(capacity: 512)
let probeRight = UnsafeMutablePointer<Float>.allocate(capacity: 512)
nonisolated(unsafe) let leftBuffer = probeLeft
nonisolated(unsafe) let rightBuffer = probeRight
let cRender = AudioThread.countAllocations(2_000) { _ = suite_ffi_render(handle, leftBuffer, rightBuffer, 256) }
let uniffiCall = AudioThread.countAllocations(2_000) { _ = renderer.renderCalls() }
// A call returning a String allocates (RustBuffer + Swift String): shows the
// probe sees allocations made inside a binding call, not only the control.
let uniffiString = AudioThread.countAllocations(2_000) { _ = engineVersion() }
func shown(_ count: Int?) -> String { count.map(String.init) ?? "not measurable" }
print("malloc probe (2000 calls each): C render \(shown(cRender)), UniFFI scalar method \(shown(uniffiCall)), UniFFI String function \(shown(uniffiString))")
if let cRender { check(cRender == 0, "C render allocated \(cRender) times") }
if let uniffiString { check(uniffiString >= 2_000, "probe missed the String allocations: \(uniffiString)") }

// Errors cross as Swift errors.
let idle = try Receiver.start(config: {
    var c = defaultReceiverConfig(receiverId: "rid-idle", advertisedName: "Idle AB12")
    c.udpPort = 0
    c.ipv6 = false
    return c
}(), listener: nil)
do {
    try idle.setVolume(volume: 1)
    check(false, "setVolume without a Mac must throw")
} catch ReceiverError.NotConnected {
}
idle.stop()

receiver.stop()
eventually("disconnect on stop") { mac.received().contains("disconnect") }
do {
    try receiver.setVolume(volume: 1)
    check(false, "setVolume after stop must throw")
} catch ReceiverError.Stopped {
}
mac.stop()
print("SWIFT BINDINGS OK")
