// Control path of `Receiver` against a fake Mac on loopback: events, control
// messages, stats and errors, through `import SuiteCore` only.

import Foundation
import SuiteCore
import XCTest

final class ReceiverControlTests: XCTestCase {
    func testHelpers() {
        XCTAssertFalse(engineVersion().isEmpty)
        XCTAssertEqual(receiverServiceName(deviceName: " Sim Phone ", suffix: "AB12"), "Sim Phone AB12")
        let config = defaultReceiverConfig(receiverId: "rid", advertisedName: "Phone AB12")
        XCTAssertEqual(config.udpPort, 49000)
        XCTAssertTrue(config.ipv6)
        XCTAssertTrue(config.watchdog)
        XCTAssertEqual(config.source, SourceTarget.none)
    }

    func testSessionAgainstFakeMac() throws {
        let mac = FakeMac.start(name: "Sim Mac")
        defer { mac.stop() }
        let events = Events()
        let receiver = try Receiver.start(
            config: loopbackConfig("control", source: .host(host: "127.0.0.1", port: mac.port())),
            listener: events)
        XCTAssertNotEqual(receiver.udpPort(), 0)

        eventually("control connected") {
            events.any { if case .controlConnected(_, .loopback) = $0 { return true }; return false }
        }
        eventually("status") {
            events.any { if case .sourceStatus(let status) = $0 { return status.name == "Sim Mac" }; return false }
        }
        eventually("hello, then connect on status") { mac.received().starts(with: ["hello"]) && mac.received().contains("connect") }
        XCTAssertTrue(receiver.isControlConnected())
        XCTAssertEqual(receiver.sourceStatus()?.name, "Sim Mac")
        XCTAssertEqual(receiver.sourceStatus()?.volume, 0.75)

        try receiver.setVolume(volume: 0.5)
        try receiver.setMuted(muted: true)
        try receiver.setQuality(quality: .opus96)
        try receiver.media(command: .togglePlayPause)
        let sent = ["setVolume", "setMuted", "setQuality", "media"]
        eventually("control actions") { sent.allSatisfy(mac.received().contains) }
        // In the order the app sent them.
        XCTAssertEqual(mac.received().filter(sent.contains), sent)

        let stats = receiver.stats()
        XCTAssertTrue(stats.controlConnected)
        XCTAssertEqual(stats.sourceName, "Sim Mac")
        XCTAssertEqual(stats.renderCalls, 0, "nothing rendered yet")
        XCTAssertEqual(stats.received, 0, "no audio yet")
        let line = receiver.statsJsonLine()
        XCTAssertTrue(line.contains("\"engine\":\"rust\""), line)

        receiver.stop()
        eventually("disconnect on stop") { mac.received().contains("disconnect") }
        XCTAssertThrowsError(try receiver.setVolume(volume: 1)) { error in
            guard case ReceiverError.Stopped = error else { return XCTFail("\(error)") }
        }
        receiver.stop() // idempotent
    }

    func testWithoutAMacControlCallsThrowNotConnected() throws {
        let receiver = try Receiver.start(config: loopbackConfig("idle"), listener: nil)
        defer { receiver.stop() }
        XCTAssertFalse(receiver.isControlConnected())
        XCTAssertNil(receiver.sourceStatus())
        XCTAssertThrowsError(try receiver.setVolume(volume: 1)) { error in
            guard case ReceiverError.NotConnected = error else { return XCTFail("\(error)") }
        }
        XCTAssertThrowsError(try receiver.media(command: .nextTrack)) { error in
            guard case ReceiverError.NotConnected = error else { return XCTFail("\(error)") }
        }
    }

    func testSwitchingTheSourceAtRuntime() throws {
        let first = FakeMac.start(name: "First Mac")
        let second = FakeMac.start(name: "Second Mac")
        defer {
            first.stop()
            second.stop()
        }
        let events = Events()
        let receiver = try Receiver.start(
            config: loopbackConfig("switch", source: .host(host: "127.0.0.1", port: first.port())), listener: events)
        defer { receiver.stop() }
        eventually("first Mac status") { receiver.sourceStatus()?.name == "First Mac" }

        try receiver.setSource(target: .host(host: "127.0.0.1", port: second.port()))
        eventually("disconnect to the first Mac (it had sent connect)") { first.received().contains("disconnect") }
        eventually("second Mac status") { receiver.sourceStatus()?.name == "Second Mac" }
        eventually("hello to the second Mac") { second.received().contains("hello") }
        try receiver.setVolume(volume: 0.25)
        eventually("volume reaches the second Mac") { second.received().contains("setVolume") }
        XCTAssertFalse(first.received().contains("setVolume"))
    }
}
