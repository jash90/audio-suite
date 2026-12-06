// The phone handoff's logic without Bluetooth, the audio session or the
// engine: the route-name match, the move coordinator's transitions (with
// the give-up path), and the model over fakes of the client, Core
// Bluetooth and the route watch. Hostless unit tests of the `Receiver`
// scheme (iOS simulator).

import Foundation
import Testing

// MARK: - Fakes

/// Records what the model asks of the peer-link client and answers lists
/// at once; the test fires the Mac's events through `emit`.
final class FakeHandoffClient: HandoffClientProtocol, @unchecked Sendable {
    private let lock = NSLock()
    private var calls: [String] = []
    private var requestCount = 0
    /// The Mac answers the next release at once, before the call returns.
    private var failsAtOnce = false
    /// The ids `deviceID(forAddress:)` gives, by address.
    var addressIDs: [String: String] = [:]
    private var state: HandoffLink
    private var devices: [HandoffDevice]

    init(link: HandoffLink = .online(version: 2), devices: [HandoffDevice] = []) {
        state = link
        self.devices = devices
    }

    var onEvent: (@Sendable (HandoffLinkEvent) -> Void)?

    private func record(_ call: String) {
        lock.withLock { calls.append(call) }
    }

    var recorded: [String] {
        lock.withLock { calls }
    }

    func emit(_ event: HandoffLinkEvent) {
        onEvent?(event)
    }

    func setLink(_ link: HandoffLink) {
        lock.withLock { state = link }
    }

    func failNextReleaseAtOnce() {
        lock.withLock { failsAtOnce = true }
    }

    func setDevices(_ devices: [HandoffDevice]) {
        lock.withLock { self.devices = devices }
    }

    func mac() -> HandoffMac? {
        state == .notPaired ? nil : HandoffMac(id: "mac", name: "Laptop")
    }

    func snapshot() -> HandoffSnapshot {
        let (state, devices) = lock.withLock { (self.state, self.devices) }
        return HandoffSnapshot(connection: state, mac: state == .notPaired ? nil : HandoffMac(id: "mac", name: "Laptop"), devices: devices, lastError: nil)
    }

    func setPeers(_ peers: [HandoffPeer]) {
        record("peers \(peers.count)")
    }

    func pair(_ peer: HandoffPeer, code: String) throws -> HandoffMac {
        record("pair \(code)")
        // The pairing connection is the first session.
        setLink(.online(version: 2))
        return HandoffMac(id: peer.id, name: peer.name)
    }

    func forget() throws {
        record("forget")
        setLink(.notPaired)
    }

    /// What the real client answers when the link cannot carry a request.
    private func check() throws {
        if lock.withLock({ state }) == .notPaired {
            throw HandoffFailure.notPaired
        }
        if lock.withLock({ state }).isOnline == false {
            throw HandoffFailure.notConnected
        }
    }

    func list() throws {
        try check()
        record("list")
        let devices = lock.withLock { self.devices }
        onEvent?(.devices(problem: nil, devices: devices))
    }

    func release(_ device: String) throws -> String {
        try check()
        record("release \(device)")
        let request = "request\(next())"
        if lock.withLock({ failsAtOnce }) {
            lock.withLock { failsAtOnce = false }
            onEvent?(.deviceEvent(request: request, device: device, event: .failed, reason: .busy))
        }
        return request
    }

    func report(request: String, device: String, got: Bool) throws {
        try check()
        record("report \(got) \(request) \(device)")
    }

    func takeBack(_ device: String) throws -> String {
        try check()
        record("takeBack \(device)")
        return "back\(next())"
    }

    func deviceID(forAddress address: String) -> String? {
        lock.withLock { addressIDs[address] }
    }

    func wake() {
        record("wake")
    }

    func stop() {
        record("stop")
    }

    private func next() -> Int {
        lock.withLock {
            requestCount += 1
            return requestCount
        }
    }
}

/// Records what the model asks of Core Bluetooth.
final class FakeHeadphoneLink: HeadphoneLinking, @unchecked Sendable {
    private let lock = NSLock()
    private var calls: [String] = []
    var onState: (@Sendable (HeadphoneLinkState) -> Void)?
    var onFound: (@Sendable ([HeadphonePeripheral]) -> Void)?

    var recorded: [String] {
        lock.withLock { calls }
    }

    private func record(_ call: String) {
        lock.withLock { calls.append(call) }
    }

    func prepare() {
        record("prepare")
    }

    func connect(deviceID: String, to peripheralID: UUID) {
        record("connect \(deviceID) \(peripheralID.uuidString)")
    }

    func cancel() {
        record("cancel")
    }

    func startScan() {
        record("scan")
        onFound?([HeadphonePeripheral(id: UUID(), name: "Test Headphones", rssi: -50)])
    }

    func stopScan() {
        record("stopScan")
    }
}

/// The browse for the Mac, as the test records it.
final class FakeBrowsing: PeerBrowsing, @unchecked Sendable {
    private let lock = NSLock()
    private var started = 0
    var startCount: Int {
        lock.withLock { started }
    }

    func start() {
        lock.withLock { started += 1 }
    }

    func stop() {}
}

/// The audio route as the test sets it.
final class FakeRouteWatch: AudioRouteWatching, @unchecked Sendable {
    private let lock = NSLock()
    private var calls: [String] = []
    private var ports: [RoutePort] = []
    var onChange: (@Sendable ([RoutePort]) -> Void)?

    var recorded: [String] {
        lock.withLock { calls }
    }

    func setPorts(_ ports: [RoutePort]) {
        lock.withLock { self.ports = ports }
    }

    func currentPorts() -> [RoutePort] {
        lock.withLock { ports }
    }

    /// What the system does on a route change.
    func fire(_ ports: [RoutePort]) {
        setPorts(ports)
        onChange?(ports)
    }

    func start() {
        lock.withLock { calls.append("start") }
        onChange?(currentPorts())
    }

    func stop() {
        lock.withLock { calls.append("stop") }
    }
}

private let headphones = HandoffDevice(id: "a".padding(toLength: 32, withPad: "0", startingAt: 0), name: "Test Headphones", kind: .audio, connected: true)
private let speaker = HandoffDevice(id: "b".padding(toLength: 32, withPad: "0", startingAt: 0), name: "Test Speaker", kind: .audio, connected: false)
private let mac = HandoffMac(id: "c".padding(toLength: 32, withPad: "0", startingAt: 0), name: "Laptop")

private func bluetoothPort(_ name: String, kind: RoutePortKind = .bluetoothA2DP, source: String? = nil) -> RoutePort {
    RoutePort(portName: name, sourceName: source, kind: kind)
}

private let origin = Date(timeIntervalSince1970: 1_700_000_000)

/// Polls `condition` until it holds (the model's calls run off the main actor).
@MainActor
private func eventually(_ what: String, _ condition: @MainActor () -> Bool) async {
    let deadline = ContinuousClock.now + .seconds(5)
    while !condition() {
        if ContinuousClock.now > deadline {
            Issue.record("timed out waiting for \(what)")
            return
        }
        try? await Task.sleep(for: .milliseconds(10))
    }
}

// MARK: - The route-name match

@Suite struct RouteNameMatcherTests {
    @Test func matchesTheDeviceNameIgnoringCaseSpacesAndPunctuation() {
        let ports = [bluetoothPort("iPhone Speaker", kind: .other), bluetoothPort("WH-1000XM5")]
        #expect(RouteNameMatcher.routeHas(deviceNamed: "Test Headphones", ports: ports) == false)
        #expect(RouteNameMatcher.routeHas(deviceNamed: "wh 1000xm5", ports: ports))
        #expect(RouteNameMatcher.routeHas(deviceNamed: "WH_1000XM5", ports: ports))
        #expect(RouteNameMatcher.routeHas(deviceNamed: "WH-1000XM5", ports: [bluetoothPort("WH-1000XM5", kind: .bluetoothHFP)]))
        #expect(RouteNameMatcher.routeHas(deviceNamed: "WH-1000XM5", ports: [bluetoothPort("WH-1000XM5", kind: .bluetoothLE)]))
    }

    @Test func matchesTheNameOfTheDataSource() {
        let port = RoutePort(portName: "Bluetooth Headset", sourceName: "Test Headphones", kind: .bluetoothHFP)
        #expect(RouteNameMatcher.routeHas(deviceNamed: "Test Headphones", ports: [port]))
    }

    @Test func aGenericPortOrADeviceWithASimilarNameIsNotTheDevice() {
        // "Bluetooth Headset" is what iOS calls any headset whose name it does not pass on.
        #expect(RouteNameMatcher.routeHas(deviceNamed: "Test Headphones", ports: [bluetoothPort("Bluetooth Headset")]) == false)
        // Another model of the same family.
        #expect(RouteNameMatcher.routeHas(deviceNamed: "AirPods Pro", ports: [bluetoothPort("AirPods Pro (2)")]) == false)
        #expect(RouteNameMatcher.routeHas(deviceNamed: "AirPods Pro", ports: [bluetoothPort("AirPods Pro 2")]) == false)
        // The same name on something that is not Bluetooth.
        #expect(RouteNameMatcher.routeHas(deviceNamed: "Test Headphones", ports: [bluetoothPort("Test Headphones", kind: .other)]) == false)
        #expect(RouteNameMatcher.routeHas(deviceNamed: "Test Headphones", ports: []) == false)
    }

    @Test func theNameTheMacShowsForADeviceItCannotNameNeverMatches() {
        #expect(RouteNameMatcher.routeHas(deviceNamed: RouteNameMatcher.placeholder, ports: [bluetoothPort("Bluetooth Device")]) == false)
        #expect(RouteNameMatcher.routeHas(deviceNamed: "", ports: [bluetoothPort("")]) == false)
        #expect(RouteNameMatcher.normalized("  Élan-vital  42! ") == "élanvital42")
    }

    @Test func theAddressMatchesWhateverThePhoneCallsThem() {
        // The Mac's id of the headphones: derived from their address and the pairing key.
        let idOf: (String) -> String? = { $0 == "a0:b1:c2:d3:e4:f5" ? "0123456789abcdef0123456789abcdef" : "ffffffffffffffffffffffffffffffff" }
        let id = "0123456789abcdef0123456789abcdef"
        let here = RoutePort(portName: "AirPods", sourceName: nil, kind: .bluetoothA2DP, uid: "A0:B1:C2:D3:E4:F5-tacl")
        #expect(RouteNameMatcher.routeHas(deviceNamed: "AirPods 4 (ANC)", deviceID: id, ports: [here], idOf: idOf))
        // Another pair, or a port that is not Bluetooth, is not them.
        let other = RoutePort(portName: "AirPods", sourceName: nil, kind: .bluetoothA2DP, uid: "A0:B1:C2:D3:E4:F6-tacl")
        #expect(RouteNameMatcher.routeHas(deviceNamed: "AirPods 4 (ANC)", deviceID: id, ports: [other], idOf: idOf) == false)
        let wired = RoutePort(portName: "Headphones", sourceName: nil, kind: .other, uid: "A0:B1:C2:D3:E4:F5-tacl")
        #expect(RouteNameMatcher.routeHas(deviceNamed: "AirPods 4 (ANC)", deviceID: id, ports: [wired], idOf: idOf) == false)
        // Without a Mac (no ids), the name decides as before.
        #expect(RouteNameMatcher.routeHas(deviceNamed: "AirPods", deviceID: id, ports: [here], idOf: { _ in nil }))
        #expect(RouteNameMatcher.address(ofPortUID: "A0:B1:C2:D3:E4:F5-tsco") == "a0:b1:c2:d3:e4:f5")
        #expect(RouteNameMatcher.address(ofPortUID: "Speaker") == nil)
    }
}

// MARK: - The move coordinator

@Suite struct MoveCoordinatorTests {
    private func waiting(hintDelay: TimeInterval = 8) -> MoveCoordinator {
        var coordinator = MoveCoordinator(hintDelay: hintDelay)
        _ = coordinator.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name)
        _ = coordinator.deviceEvent(request: "r1", event: .released, reason: nil, now: origin)
        return coordinator
    }

    private func phase(_ coordinator: MoveCoordinator) -> MovePhase? {
        if case .move(let move)? = coordinator.active { return move.phase }
        return nil
    }

    @Test func aMoveRunsFromTheRequestToMoved() {
        var coordinator = MoveCoordinator()
        #expect(coordinator.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name) == [.watchRoute])
        #expect(phase(coordinator) == .asking)
        // The Mac lets go: layer 2 starts, the hint clock runs.
        #expect(coordinator.deviceEvent(request: "r1", event: .released, reason: nil, now: origin) == [.connectLink(deviceID: headphones.id)])
        #expect(phase(coordinator) == .waiting)
        // The headphones are the route: the Mac is told, everything stops.
        #expect(coordinator.routeAppeared() == [.report(request: "r1", deviceID: headphones.id, got: true), .cancelLink, .unwatchRoute])
        #expect(coordinator.active == nil)
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .moved)
            #expect(move.linkTried)
        } else {
            Issue.record("no outcome")
        }
        // What the Mac says about it later changes nothing.
        #expect(coordinator.deviceEvent(request: "r1", event: .holdOffEnded, reason: nil) == [])
        #expect(coordinator.lastOutcome[headphones.id]?.isOver == true)
    }

    @Test func theRouteBeforeTheReleaseIsReportedOnceTheMacLetGo() {
        var coordinator = MoveCoordinator()
        _ = coordinator.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name)
        #expect(coordinator.routeAppeared() == [], "the Mac would ignore a report for a request it did not accept")
        #expect(phase(coordinator) == .asking)
        #expect(
            coordinator.deviceEvent(request: "r1", event: .released, reason: nil, now: origin)
                == [.connectLink(deviceID: headphones.id), .report(request: "r1", deviceID: headphones.id, got: true), .cancelLink, .unwatchRoute])
        #expect(coordinator.active == nil)
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .moved)
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func keptAwayDoesNotStartTheLinkTwiceAndLeavesTheClock() {
        var coordinator = waiting()
        #expect(coordinator.deviceEvent(request: "r1", event: .keptAway, reason: nil, now: origin.addingTimeInterval(1)) == [])
        #expect(phase(coordinator) == .waiting)
        #expect(coordinator.tick(now: origin.addingTimeInterval(7.9)) == [])
        #expect(phase(coordinator) == .waiting, "the hint waits a few seconds after the Mac let go")
        #expect(coordinator.tick(now: origin.addingTimeInterval(8)) == [])
        #expect(phase(coordinator) == .hint)
    }

    @Test func givingUpAfterTheReleaseAsksTheMacToConnectThemAgain() {
        var coordinator = waiting()
        #expect(coordinator.giveUp() == [.cancelLink, .report(request: "r1", deviceID: headphones.id, got: false)])
        #expect(phase(coordinator) == .gaveUp)
        // The headphones arrive after all: the give-up stands.
        #expect(coordinator.routeAppeared() == [])
        #expect(coordinator.deviceEvent(request: "r1", event: .keptAway, reason: nil, now: origin) == [])
        #expect(phase(coordinator) == .gaveUp)
        #expect(coordinator.deviceEvent(request: "r1", event: .backOnMac, reason: nil) == [.cancelLink, .unwatchRoute])
    }

    @Test func theGiveUpEndsWhereTheMacPutsThem() {
        var coordinator = waiting()
        _ = coordinator.giveUp()
        #expect(coordinator.deviceEvent(request: "r1", event: .backOnMac, reason: nil) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .backOnMac)
        } else {
            Issue.record("no outcome")
        }
        #expect(coordinator.active == nil)

        var nowhere = waiting()
        _ = nowhere.giveUp()
        #expect(nowhere.deviceEvent(request: "r1", event: .nowhere, reason: nil) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = nowhere.lastOutcome[headphones.id] {
            #expect(move.phase == .nowhere)
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func givingUpBeforeTheMacAnsweredWaitsForItsAnswer() {
        var coordinator = MoveCoordinator()
        _ = coordinator.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name)
        #expect(coordinator.giveUp() == [.cancelLink])
        #expect(phase(coordinator) == .gaveUp)
        #expect(coordinator.giveUp() == [], "once is enough")
        // The Mac lets go after the user gave up: no link is tried, the
        // device is asked back at once.
        #expect(
            coordinator.deviceEvent(request: "r1", event: .released, reason: nil, now: origin)
                == [.report(request: "r1", deviceID: headphones.id, got: false)])
        #expect(coordinator.deviceEvent(request: "r1", event: .backOnMac, reason: nil) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .backOnMac)
            #expect(move.linkTried == false)
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func aWindowThatEndsWithoutThemEndsTheMove() {
        var coordinator = waiting()
        #expect(coordinator.deviceEvent(request: "r1", event: .holdOffEnded, reason: nil) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .holdOffEnded)
        } else {
            Issue.record("no outcome")
        }
        #expect(coordinator.routeAppeared() == [])
    }

    @Test func refusalsAndSilenceEndTheMoveWithTheirReason() {
        var coordinator = MoveCoordinator()
        _ = coordinator.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name)
        #expect(coordinator.deviceEvent(request: "r1", event: .failed, reason: .notHolder) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .failed(.notHolder))
        } else {
            Issue.record("no outcome")
        }

        var silent = MoveCoordinator()
        _ = silent.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name)
        #expect(silent.requestUnanswered(request: "r1") == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = silent.lastOutcome[headphones.id] {
            #expect(move.phase == .unanswered)
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func oneOperationAtATimeAndOnlyItsOwnEvents() {
        var coordinator = MoveCoordinator()
        _ = coordinator.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name)
        #expect(coordinator.startMove(request: "r2", deviceID: speaker.id, deviceName: speaker.name) == [])
        #expect(coordinator.startTakeBack(request: "r3", deviceID: speaker.id, deviceName: speaker.name) == [])
        // Another request's event (an older move of the same device).
        #expect(coordinator.deviceEvent(request: "old", event: .backOnMac, reason: nil) == [])
        #expect(phase(coordinator) == .asking)
        #expect(coordinator.busy)
        #expect(coordinator.has(request: "r1"))
        #expect(coordinator.has(request: "old") == false)
        coordinator.clearOutcome(deviceID: headphones.id)
        #expect(coordinator.lastOutcome[headphones.id] == nil)
    }

    @Test func aTakeBackEndsConnectedOrFailed() {
        var coordinator = MoveCoordinator()
        #expect(coordinator.startTakeBack(request: "b1", deviceID: speaker.id, deviceName: speaker.name) == [])
        #expect(coordinator.deviceEvent(request: "b1", event: .released, reason: nil) == [], "not a release")
        #expect(coordinator.deviceEvent(request: "b1", event: .connected, reason: nil) == [])
        #expect(coordinator.active == nil)
        if case .takeBack(let back)? = coordinator.lastOutcome[speaker.id] {
            #expect(back.phase == .connected)
        } else {
            Issue.record("no outcome")
        }

        var refused = MoveCoordinator()
        _ = refused.startTakeBack(request: "b2", deviceID: speaker.id, deviceName: speaker.name)
        _ = refused.deviceEvent(request: "b2", event: .failed, reason: .notPaired)
        if case .takeBack(let back)? = refused.lastOutcome[speaker.id] {
            #expect(back.phase == .failed(.notPaired))
        } else {
            Issue.record("no outcome")
        }

        var silent = MoveCoordinator()
        _ = silent.startTakeBack(request: "b3", deviceID: speaker.id, deviceName: speaker.name)
        _ = silent.requestUnanswered(request: "b3")
        if case .takeBack(let back)? = silent.lastOutcome[speaker.id] {
            #expect(back.phase == .unanswered)
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func afterADroppedLinkTheListTellsWhereTheyAre() {
        var coordinator = waiting()
        // Still gone from the Mac: keep waiting (the hold-off may run on).
        #expect(coordinator.reconnected(devices: [HandoffDevice(id: headphones.id, name: headphones.name, kind: .audio, connected: false)]) == [])
        #expect(phase(coordinator) == .waiting)
        // Back on the Mac: they will not come here.
        #expect(coordinator.reconnected(devices: [headphones]) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .backOnMac)
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func aMoveWhoseLastWordWasLostEndsOnceTheMacsHoldOffIsOver() {
        // Waiting (or the hint): the window's end was lost with the link.
        var coordinator = waiting()
        #expect(coordinator.tick(now: origin.addingTimeInterval(129)) == [])
        #expect(phase(coordinator) == .hint)
        #expect(coordinator.tick(now: origin.addingTimeInterval(130)) == [.cancelLink, .unwatchRoute])
        #expect(coordinator.active == nil)
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .holdOffEnded)
        } else {
            Issue.record("no outcome")
        }

        // Gave up, and the Mac's answer to the report never came.
        var gaveUp = waiting()
        _ = gaveUp.giveUp()
        #expect(gaveUp.tick(now: origin.addingTimeInterval(130)) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = gaveUp.lastOutcome[headphones.id] {
            #expect(move.phase == .unanswered)
        } else {
            Issue.record("no outcome")
        }

        // Before the Mac let go the client's own wait ends the request.
        var asking = MoveCoordinator()
        _ = asking.startMove(request: "r1", deviceID: headphones.id, deviceName: headphones.name)
        #expect(asking.tick(now: origin.addingTimeInterval(1_000)) == [])
        #expect(phase(asking) == .asking)
    }

    @Test func aGiveUpEndsWhenTheListShowsThemOnTheMacAgain() {
        var coordinator = waiting()
        _ = coordinator.giveUp()
        #expect(coordinator.reconnected(devices: [headphones]) == [.cancelLink, .unwatchRoute])
        if case .move(let move)? = coordinator.lastOutcome[headphones.id] {
            #expect(move.phase == .backOnMac)
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func aLateAnswerAfterATimedOutCallIsTheOneThatCounts() {
        var coordinator = MoveCoordinator()
        _ = coordinator.startTakeBack(request: "b1", deviceID: speaker.id, deviceName: speaker.name)
        _ = coordinator.deviceEvent(request: "b1", event: .failed, reason: .timeout)
        let counted = coordinator.lateEvent(request: "b1", event: .connected, reason: nil)
        #expect(counted)
        if case .takeBack(let back)? = coordinator.lastOutcome[speaker.id] {
            #expect(back.phase == .connected)
        } else {
            Issue.record("no outcome")
        }
        // Only after a timeout, and only for that request.
        let again = coordinator.lateEvent(request: "b1", event: .failed, reason: .busy)
        let other = coordinator.lateEvent(request: "other", event: .connected, reason: nil)
        #expect(!again)
        #expect(!other)

        var refused = MoveCoordinator()
        _ = refused.startTakeBack(request: "b2", deviceID: speaker.id, deviceName: speaker.name)
        _ = refused.deviceEvent(request: "b2", event: .failed, reason: .notPaired)
        let afterRefusal = refused.lateEvent(request: "b2", event: .connected, reason: nil)
        #expect(!afterRefusal)
    }

    @Test func theStatusLinesNameTheDeviceAndTheReason() {
        let move = HandoffMove(request: "r", deviceID: headphones.id, deviceName: headphones.name, phase: .failed(.notHolder))
        #expect(HandoffModel.text(move) == "The Mac could not move “Test Headphones”: it is not connected on the Mac.")
        let hint = HandoffMove(request: "r", deviceID: headphones.id, deviceName: headphones.name, phase: .hint)
        #expect(HandoffModel.text(hint).contains("not connected to this iPhone"))
        #expect(HandoffModel.text(HandoffLink.online(version: 1)).contains("update"))
        #expect(HandoffFailure.refused(.badCode).text.contains("wrong"))
    }
}

// MARK: - The model over fakes

@Suite(.serialized) @MainActor struct HandoffModelTests {
    private var defaults: UserDefaults {
        let name = "dev.jash90.MacAudioBridge.tests.handoff"
        let defaults = UserDefaults(suiteName: name)!
        defaults.removePersistentDomain(forName: name)
        return defaults
    }

    private func make(
        hintDelay: TimeInterval = 8, devices: [HandoffDevice] = [headphones]
    ) -> (HandoffModel, FakeHandoffClient, FakeHeadphoneLink, FakeRouteWatch) {
        let client = FakeHandoffClient(devices: devices)
        let linking = FakeHeadphoneLink()
        let routes = FakeRouteWatch()
        let model = HandoffModel(
            client: client, linking: linking, routes: routes, linkStore: HeadphoneLinkStore(defaults: defaults),
            serviceType: "_audiosuite-peer._tcp", hintDelay: hintDelay, parsePeers: { _ in [] },
            makeBrowser: { _, _, _ in FakeBrowsing() })
        model.start()
        return (model, client, linking, routes)
    }

    @Test func headphonesTheIPhoneNamesOtherwiseAreKnownByTheirAddress() async {
        let (model, client, _, routes) = make()
        client.addressIDs["a0:b1:c2:d3:e4:f5"] = headphones.id
        await eventually("the list on start") { model.devices == [headphones] }
        model.move(headphones)
        await eventually("the move") { client.recorded.contains { $0 == "release \(headphones.id)" } }
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .released, reason: nil))
        await eventually("waiting") { model.operation.map { model.statusText($0).contains("Waiting") } == true }
        // The phone calls them "AirPods"; the Mac "Test Headphones".
        routes.fire([RoutePort(portName: "AirPods", sourceName: nil, kind: .bluetoothA2DP, uid: "A0:B1:C2:D3:E4:F5-tacl")])
        await eventually("reported moved") { client.recorded.contains { $0 == "report true request1 \(headphones.id)" } }
    }

    @Test func aMoveSendsTheReleaseWatchesTheRouteAndReportsMoved() async {
        let (model, client, linking, routes) = make()
        #expect(model.link == .online(version: 2))
        await eventually("the list on start") { model.devices == [headphones] }
        await eventually("the list was asked") { client.recorded.contains { $0 == "list" } }
        #expect(routes.recorded.isEmpty, "the route is watched only during a move")
        #expect(model.route == [], "nothing plays through anything yet")

        model.move(headphones)
        await eventually("the move") { model.operation != nil && client.recorded.contains { $0 == "release \(headphones.id)" } }
        #expect(routes.recorded == ["start"], "watched from the request")
        #expect(linking.recorded.isEmpty, "layer 2 waits for the Mac")
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .released, reason: nil))
        await eventually("waiting") {
            model.operation?.isOver == false && model.statusText(model.operation!).contains("Waiting")
        }
        #expect(linking.recorded.isEmpty, "no LE link picked: layer 3 alone")
        #expect(model.outcomes.isEmpty)

        // The headphones are the route: the Mac is told and the watch ends.
        routes.fire([bluetoothPort("iPhone Speaker", kind: .other), bluetoothPort("Test Headphones")])
        await eventually("reported moved") { client.recorded.contains { $0 == "report true request1 \(headphones.id)" } }
        #expect(model.route.count == 2)
        #expect(routes.recorded == ["start", "stop"])
        #expect(linking.recorded == ["cancel"], "the link attempt ends with the move")
        await eventually("the outcome") { model.outcomes[headphones.id] != nil }
        if let outcome = model.outcomes[headphones.id] {
            #expect(model.statusText(outcome) == "“Test Headphones” is on this iPhone.")
            #expect(outcome.isOver)
        } else {
            Issue.record("no outcome")
        }
        #expect(model.operation == nil)
        // The Mac sends its devices only when asked: the list is read again.
        await eventually("the list after the move") { client.recorded.filter { $0 == "list" }.count == 2 }
    }

    @Test func anAnswerThatArrivesBeforeTheCallReturnsStillEndsTheMove() async {
        let (model, client, _, routes) = make()
        client.failNextReleaseAtOnce()
        model.move(headphones)
        // The Mac refused at once: the event hops to the main actor before
        // the call that sent the request returns with its id.
        await eventually("the refusal counted") { model.outcomes[headphones.id] != nil }
        if let outcome = model.outcomes[headphones.id] {
            #expect(model.statusText(outcome) == "The Mac could not move “Test Headphones”: the Mac is busy with another move; try again in a moment.")
        } else {
            Issue.record("no outcome")
        }
        #expect(model.operation == nil, "not stuck asking")
        #expect(model.sending == false)
        #expect(routes.recorded == ["start", "stop"], "watched from the request, and no longer")
        // The screen is free again: the next move is not refused.
        model.move(headphones)
        await eventually("a second move") { model.operation != nil }
        client.emit(.deviceEvent(request: "request2", device: headphones.id, event: .released, reason: nil))
        await eventually("waiting") {
            if case .move(let move)? = model.operation { return move.phase == .waiting }
            return false
        }
    }

    @Test func theHintAppearsAndTheUserGivesUp() async {
        let (model, client, _, routes) = make(hintDelay: 0.2)
        routes.setPorts([bluetoothPort("iPhone Speaker", kind: .other)])
        model.move(headphones)
        await eventually("the release sent") { client.recorded.contains { $0.hasPrefix("release") } }
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .released, reason: nil))
        await eventually("the hint") {
            if case .move(let move)? = model.operation { return move.phase == .hint }
            return false
        }
        #expect(model.route.map(\.portName) == ["iPhone Speaker"])
        #expect(model.statusText(model.operation!).contains("Settings"))
        model.giveUp()
        await eventually("the give-up report") {
            client.recorded.contains { $0 == "report false request1 \(headphones.id)" }
        }
        if case .move(let move)? = model.operation {
            #expect(move.phase == .gaveUp)
            #expect(HandoffModel.text(move).contains("Asking the Mac to connect"))
        } else {
            Issue.record("the give-up waits for the Mac")
        }
        #expect(routes.recorded == ["start"], "the route stays watched until the Mac answered")

        // The Mac connected them again: over.
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .backOnMac, reason: nil))
        await eventually("back on the Mac") { model.outcomes[headphones.id] != nil }
        #expect(routes.recorded == ["start", "stop"])
        if let outcome = model.outcomes[headphones.id] {
            #expect(model.statusText(outcome) == "“Test Headphones” is back on the Mac.")
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func givingUpBeforeTheMacAnsweredReportsOnceItDid() async {
        let (model, client, linking, _) = make()
        model.move(headphones)
        await eventually("the move") { model.operation != nil }
        model.giveUp()
        #expect(client.recorded.contains { $0.hasPrefix("report") } == false, "nothing to report yet")
        #expect(linking.recorded == ["cancel"], "the LE link is not tried for a move that was given up")
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .released, reason: nil))
        await eventually("the report") { client.recorded.contains { $0.hasPrefix("report false") } }
        #expect(linking.recorded == ["cancel"], "and not when the Mac lets go after all")
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .nowhere, reason: nil))
        await eventually("nowhere") { model.outcomes[headphones.id] != nil }
        if let outcome = model.outcomes[headphones.id] {
            #expect(model.statusText(outcome).contains("connected nowhere"))
        } else {
            Issue.record("no outcome")
        }
    }

    @Test func aLinkedPeripheralIsAskedForOnceTheMacLetGo() async {
        let (model, client, linking, _) = make()
        #expect(model.hasLink(headphones) == false)
        model.startLinking(headphones)
        #expect(linking.recorded == ["prepare", "scan"])
        let peripheral = HeadphonePeripheral(id: UUID(uuidString: "11111111-2222-3333-4444-555555555555")!, name: "Test Headphones", rssi: -40)
        model.chooseLink(peripheral)
        #expect(model.hasLink(headphones))
        #expect(model.linkingDevice == nil)
        #expect(linking.recorded.last == "stopScan")

        model.move(headphones)
        await eventually("the release sent") { client.recorded.contains { $0.hasPrefix("release") } }
        #expect(model.headphoneLink == .idle, "layer 2 waits for the Mac")
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .released, reason: nil))
        await eventually("the link") { model.headphoneLink == .linking }
        #expect(linking.recorded.contains { $0 == "connect \(headphones.id) \(peripheral.id.uuidString)" })
        // The route arrives: done, and the link attempt ends.
        client.emit(.connection(.online(version: 2)))
        model.appBecameActive()
        #expect(client.recorded.contains { $0 == "wake" })
    }

    @Test func aReconnectReadsTheListAndEndsAMoveWhoseDeviceIsBackOnTheMac() async {
        let (model, client, _, routes) = make()
        model.move(headphones)
        await eventually("the release sent") { client.recorded.contains { $0.hasPrefix("release") } }
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .released, reason: nil))
        await eventually("waiting") {
            if case .move(let move)? = model.operation { return move.phase == .waiting }
            return false
        }
        // The app was suspended and returns to a new session.
        client.emit(.connection(.connecting))
        client.emit(.connection(.online(version: 2)))
        await eventually("the fresh list") { model.outcomes[headphones.id] != nil }
        if let outcome = model.outcomes[headphones.id] {
            #expect(model.statusText(outcome) == "“Test Headphones” is back on the Mac.")
        } else {
            Issue.record("no outcome")
        }
        #expect(routes.recorded == ["start", "stop"])
    }

    @Test func theRouteIsWatchedOnlyWhileAMoveRunsAndMayCatchAManualConnection() async {
        let (model, client, _, routes) = make()
        model.move(headphones)
        await eventually("watching") { routes.recorded == ["start"] }
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .released, reason: nil))
        // The user connects the headphones by hand in Settings.
        routes.fire([bluetoothPort("Test Headphones", kind: .bluetoothHFP)])
        await eventually("reported moved") { client.recorded.contains { $0.hasPrefix("report true") } }
        #expect(model.route.map(\.portName) == ["Test Headphones"])
        #expect(model.outcomes[headphones.id]?.isOver == true)
        #expect(routes.recorded == ["start", "stop"])
    }

    @Test func failuresAndRefusalsAreLinesNotStuckMoves() async {
        let (model, client, _, _) = make()
        model.move(headphones)
        await eventually("the release sent") { client.recorded.contains { $0.hasPrefix("release") } }
        // The Mac refuses the request: its event ends the move.
        client.emit(.deviceEvent(request: "request1", device: headphones.id, event: .failed, reason: .busy))
        await eventually("failed") { model.outcomes[headphones.id] != nil }
        if let outcome = model.outcomes[headphones.id] {
            #expect(model.statusText(outcome) == "The Mac could not move “Test Headphones”: the Mac is busy with another move; try again in a moment.")
        } else {
            Issue.record("no outcome")
        }
        #expect(model.operation == nil, "the screen is free again")
        model.dismissOutcome(headphones)
        #expect(model.outcomes[headphones.id] == nil)

        // A list the Mac did not answer, and a Mac that forgot the phone.
        client.emit(.listUnanswered)
        await eventually("the notice") { model.notice?.contains("did not answer") == true }
        client.emit(.connection(.forgotten))
        await eventually("forgotten") { model.link == .forgotten && model.notice?.contains("no longer knows") == true }

        // Without a session the client refuses at once: a line, no move.
        let (offline, offlineClient, _, offlineRoutes) = make()
        offlineClient.setLink(.connecting)
        offlineClient.emit(.connection(.connecting))
        offline.move(headphones)
        await eventually("refused") { offline.notice != nil }
        #expect(offline.notice?.contains("not reachable") == true)
        #expect(offline.operation == nil)
        #expect(offlineRoutes.recorded.isEmpty, "nothing to watch for")
        offlineClient.setLink(.notPaired)
        offlineClient.emit(.connection(.notPaired))
        offline.takeBack(headphones)
        await eventually("not paired") { offline.notice?.contains("Pair the iPhone") == true }
    }

    @Test func devicesAreShownAudioFirstAndFoundMacsGoToTheClient() async {
        let keyboard = HandoffDevice(id: "d".padding(toLength: 32, withPad: "0", startingAt: 0), name: "A Keyboard", kind: .hid, connected: true)
        let client = FakeHandoffClient(devices: [keyboard, headphones, speaker])
        let model = HandoffModel(
            client: client, linking: FakeHeadphoneLink(), routes: FakeRouteWatch(), linkStore: HeadphoneLinkStore(defaults: defaults),
            serviceType: "_audiosuite-peer._tcp", parsePeers: { found in
                found.map { HandoffPeer(id: $0.instanceName, name: $0.instanceName, version: 2, pairing: false, addresses: $0.addresses, port: $0.port) }
            }, makeBrowser: { _, _, _ in FakeBrowsing() })
        model.start()
        await eventually("the list") { model.devices.count == 3 }
        #expect(model.devices.map(\.name) == ["Test Headphones", "Test Speaker", "A Keyboard"])

        // A browse result, resolved to an address.
        model.found([HandoffFoundMac(instanceName: "Laptop", txt: [], addresses: ["127.0.0.1"], port: 50500)])
        await eventually("the peers") { client.recorded.contains { $0 == "peers 1" } }
        #expect(model.peers.first?.port == 50500)
    }

    @Test func forgettingTheMacClearsTheScreenAndKeepsBrowsingForPairing() async {
        let (model, client, _, routes) = make()
        await eventually("the list on start") { model.devices == [headphones] }
        model.forget()
        await eventually("forgotten here") { model.mac == nil && model.link == .notPaired }
        #expect(client.recorded.contains { $0 == "forget" })
        #expect(model.devices.isEmpty)
        #expect(model.operation == nil)
        #expect(routes.recorded.isEmpty, "the route was never watched")
    }

    @Test func anUnpairedPhonePairsWithTheCodeAndStartsBrowsing() async {
        let client = FakeHandoffClient(link: .notPaired)
        let linking = FakeHeadphoneLink()
        let routes = FakeRouteWatch()
        let model = HandoffModel(
            client: client, linking: linking, routes: routes, linkStore: HeadphoneLinkStore(defaults: defaults),
            serviceType: "_audiosuite-peer._tcp", parsePeers: { _ in [] }, makeBrowser: { _, _, _ in FakeBrowsing() })
        model.start()
        #expect(model.link == .notPaired)
        model.move(headphones)
        await eventually("refused") { model.notice != nil }
        #expect(model.notice == "Pair the iPhone with the Mac first.")
        let peer = HandoffPeer(id: mac.id, name: "Laptop", version: 2, pairing: true, addresses: ["127.0.0.1"], port: 50500)
        model.pair(peer, code: "123456")
        await eventually("paired") { model.mac != nil && model.link == .online(version: 2) }
        #expect(client.recorded.contains { $0 == "pair 123456" })
        #expect(model.mac?.name == "Laptop")
                await eventually("the list after pairing") { client.recorded.contains { $0 == "list" } }
    }
}
