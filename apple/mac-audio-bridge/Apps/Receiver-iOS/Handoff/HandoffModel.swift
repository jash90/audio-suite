import Foundation
import os

/// The phone handoff as the app runs it (`docs/phone-handoff.md`,
/// section 3): the peer-link client to the paired Mac, the browse for the
/// Mac, and the three layers of a move, which `MoveCoordinator` decides
/// about and the platform objects carry out.
///
/// Layer 1 is the Mac's (the release and its hold-off). Layer 2 asks for
/// the headphones over the LE link the user picked once
/// (`HeadphoneLinking`). Layer 3 watches the audio route
/// (`AudioRouteWatching`): when the headphones are the route the Mac is
/// told (`report(got: true)`); when the user gives up, `got: false`.
///
/// Core Bluetooth, the audio session and the Rust engine sit behind
/// protocols; the tests give the model fakes. Blocking calls of the client
/// run off the main actor.
///
/// Everything it stores is `Sendable` (the platform objects are
/// thread-safe behind their protocols), so the tasks that run those calls
/// run off the main actor; only their results come back to it (see
/// `run(_:then:)`), so the model itself never leaves the main actor.
@MainActor
final class HandoffModel: ObservableObject, Sendable {
    /// Seconds after the Mac let go until the hint appears.
    static let hintDelay: TimeInterval = 8

    @Published private(set) var link: HandoffLink = .notPaired
    @Published private(set) var mac: HandoffMac?
    @Published private(set) var devices: [HandoffDevice] = []
    /// Why the Mac could not read its devices, as it said.
    @Published private(set) var devicesProblem: HandoffReason?
    /// The Macs found on the network.
    @Published private(set) var peers: [HandoffPeer] = []
    @Published private(set) var browserStatus: HandoffBrowseStatus = .starting
    /// The move or take-back in progress.
    @Published private(set) var operation: HandoffOperation?
    /// The last one that ended, per device id.
    @Published private(set) var outcomes: [String: HandoffOperation] = [:]
    /// This iPhone's audio outputs: what plays now.
    @Published private(set) var route: [RoutePort] = []
    @Published private(set) var headphoneLink: HeadphoneLinkState = .idle
    /// The LE picker: the device being linked and what was found.
    @Published private(set) var linkingDevice: HandoffDevice?
    @Published private(set) var foundPeripherals: [HeadphonePeripheral] = []
    /// A request is being sent.
    @Published private(set) var sending = false
    @Published private(set) var isPairing = false
    /// The client could not start (the keychain failed): nothing works.
    @Published private(set) var startupFailure: String?
    /// What the last dial or session failed with, for the details.
    @Published private(set) var lastError: String?
    /// A line the screen shows: an action that failed, a list not answered.
    @Published var notice: String?

    private let client: any HandoffClientProtocol
    private let linking: any HeadphoneLinking
    private let routes: any AudioRouteWatching
    private let linkStore: HeadphoneLinkStore
    private let parsePeers: @Sendable ([HandoffFoundMac]) -> [HandoffPeer]
    private let serviceType: String
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "handoff")
    private var browser: (any PeerBrowsing)?
    private let makeBrowser: @Sendable (_ serviceType: String, _ onFound: @escaping @Sendable ([HandoffFoundMac]) -> Void, _ onStatus: @escaping @Sendable (HandoffBrowseStatus) -> Void) -> any PeerBrowsing
    private var coordinator = MoveCoordinator(hintDelay: HandoffModel.hintDelay)
    private var tick: Task<Void, Never>?
    private var started = false
    private var watchingRoute = false
    /// The link dropped since the last session: the Mac's next list then
    /// tells where a moved device is.
    private var dropped = false
    private var freshListPending = false
    /// The Mac's answer to a request reached the model before the call
    /// that sent the request returned (the Mac can refuse at once): kept
    /// until the operation exists. Bounded; an answer nobody claims is
    /// dropped after a minute.
    private var earlyEvents: [(at: Date, event: HandoffLinkEvent)] = []

    /// How long an answer waits for the call it belongs to.
    nonisolated static let earlyEventLifetime: TimeInterval = 60

    /// - Parameters:
    ///   - parsePeers: reads browse results (`RustHandoffClient.peers(from:)`).
    ///   - serviceType: the Bonjour service type of a Mac's peer-link node.
    init(
        client: any HandoffClientProtocol, linking: any HeadphoneLinking, routes: any AudioRouteWatching,
        linkStore: HeadphoneLinkStore = HeadphoneLinkStore(), serviceType: String, hintDelay: TimeInterval = HandoffModel.hintDelay,
        parsePeers: @escaping @Sendable ([HandoffFoundMac]) -> [HandoffPeer],
        makeBrowser: @escaping @Sendable (_ serviceType: String, _ onFound: @escaping @Sendable ([HandoffFoundMac]) -> Void, _ onStatus: @escaping @Sendable (HandoffBrowseStatus) -> Void) -> any PeerBrowsing
    ) {
        self.makeBrowser = makeBrowser
        self.client = client
        self.linking = linking
        self.routes = routes
        self.linkStore = linkStore
        self.serviceType = serviceType
        self.parsePeers = parsePeers
        coordinator = MoveCoordinator(hintDelay: hintDelay)
    }

    /// The model when the client could not start: it shows why and does nothing.
    init(startupFailure: String, linking: any HeadphoneLinking, routes: any AudioRouteWatching) {
        client = UnavailableHandoffClient()
        self.startupFailure = startupFailure
        self.linking = linking
        self.routes = routes
        linkStore = HeadphoneLinkStore()
        serviceType = ""
        parsePeers = { _ in [] }
        makeBrowser = { _, _, _ in NoBrowsing() }
    }

    /// Starts (call once, at launch): takes over the client's events and
    /// browses for the paired Mac.
    func start() {
        guard !started else { return }
        started = true
        client.onEvent = Self.makeEventHandler(model: self)
        linking.onState = Self.makeLinkStateHandler(model: self)
        linking.onFound = Self.makeFoundHandler(model: self)
        let snapshot = client.snapshot()
        link = snapshot.connection
        lastError = snapshot.lastError
        mac = client.mac()
        // The browse serves the pairing too: it lists the Macs on the air.
        startBrowsing()
        if link.isOnline {
            refresh()
        }
        tick = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(400))
                self?.tickNow()
            }
        }
    }

    deinit {
        tick?.cancel()
    }

    // MARK: - What the user does

    /// Pairs with `peer` using the code the Mac shows.
    func pair(_ peer: HandoffPeer, code: String) {
        guard !isPairing else { return }
        isPairing = true
        notice = nil
        let client = client
        run({
            let result: Result<HandoffMac, HandoffFailure>
            do {
                result = .success(try client.pair(peer, code: code))
            } catch {
                result = .failure(HandoffModel.failure(from: error))
            }
            return (result, client.snapshot().connection)
        }, then: { model, outcome in model.paired(outcome.0, connection: outcome.1) })
    }

    /// Forgets the Mac on this iPhone (the Mac keeps its record until it
    /// forgets the iPhone).
    func forget() {
        let client = client
        run({
            let result: Result<Void, HandoffFailure>
            do {
                try client.forget()
                result = .success(())
            } catch {
                result = .failure(HandoffModel.failure(from: error))
            }
            return (result, client.snapshot().connection)
        }, then: { model, outcome in model.forgotten(outcome.0, connection: outcome.1) })
    }

    /// Reads the Mac's devices again.
    func refresh() {
        guard link.isOnline else { return }
        send { try $0.list() }
    }

    /// "Move to iPhone".
    func move(_ device: HandoffDevice) {
        guard operation == nil, !sending else { return }
        notice = nil
        coordinator.clearOutcome(deviceID: device.id)
        sending = true
        let client = client
        run({
            let result: Result<String, HandoffFailure>
            do {
                result = .success(try client.release(device.id))
            } catch {
                result = .failure(HandoffModel.failure(from: error))
            }
            return result
        }, then: { model, result in model.started(request: result, device: device, takeBack: false) })
    }

    /// The headphones did not come: the Mac connects them again.
    func giveUp() {
        apply(coordinator.giveUp())
    }

    /// "Back on the Mac".
    func takeBack(_ device: HandoffDevice) {
        guard operation == nil, !sending else { return }
        notice = nil
        coordinator.clearOutcome(deviceID: device.id)
        sending = true
        let client = client
        run({
            let result: Result<String, HandoffFailure>
            do {
                result = .success(try client.takeBack(device.id))
            } catch {
                result = .failure(HandoffModel.failure(from: error))
            }
            return result
        }, then: { model, result in model.started(request: result, device: device, takeBack: true) })
    }

    /// Opens the picker for `device`: scans for its LE side.
    func startLinking(_ device: HandoffDevice) {
        linkingDevice = device
        foundPeripherals = []
        headphoneLink = .idle
        linking.prepare()
        linking.startScan()
    }

    func stopLinking() {
        linking.stopScan()
        linkingDevice = nil
    }

    /// The user picked the headphones' LE peripheral: remembered for the app.
    func chooseLink(_ peripheral: HeadphonePeripheral) {
        guard let device = linkingDevice else { return }
        linkStore.set(peripheralID: peripheral.id, forDevice: device.id)
        stopLinking()
        logger.notice("handoff: LE link picked for a device")
        // A move that waits for them can use the link right away.
        if case .move(let move)? = coordinator.active, move.deviceID == device.id, move.phase == .waiting || move.phase == .hint {
            headphoneLink = .linking
            linking.connect(deviceID: device.id, to: peripheral.id)
        }
    }

    /// Whether the headphones' LE side was linked once.
    func hasLink(_ device: HandoffDevice) -> Bool {
        linkStore.peripheralID(forDevice: device.id) != nil
    }

    /// The app came back from the background (the link may have been
    /// closed, and the headphones may have arrived meanwhile).
    func appBecameActive() {
        client.wake()
        route = routes.currentPorts()
        routeChanged(route)
    }

    /// Forgets the status line under a device.
    func dismissOutcome(_ device: HandoffDevice) {
        coordinator.clearOutcome(deviceID: device.id)
        publish()
    }

    /// The move's status line.
    func statusText(_ operation: HandoffOperation) -> String {
        switch operation {
        case .move(let move):
            return Self.text(move)
        case .takeBack(let back):
            return Self.text(back)
        }
    }

    // MARK: - Nonisolated factories (framework queues → main actor, FIFO)

    nonisolated private static func makeEventHandler(model: HandoffModel) -> @Sendable (HandoffLinkEvent) -> Void {
        { [weak model] event in
            DispatchQueue.main.async {
                MainActor.assumeIsolated { model?.clientEvent(event) }
            }
        }
    }

    nonisolated private static func makeLinkStateHandler(model: HandoffModel) -> @Sendable (HeadphoneLinkState) -> Void {
        { [weak model] state in
            DispatchQueue.main.async {
                MainActor.assumeIsolated { model?.headphoneLinkChanged(state) }
            }
        }
    }

    nonisolated private static func makeFoundHandler(model: HandoffModel) -> @Sendable ([HeadphonePeripheral]) -> Void {
        { [weak model] found in
            DispatchQueue.main.async {
                MainActor.assumeIsolated { model?.foundPeripherals = found }
            }
        }
    }

    nonisolated static func failure(from error: any Error) -> HandoffFailure {
        (error as? HandoffFailure) ?? .unreachable(error.localizedDescription)
    }

    // MARK: - Main actor

    private func paired(_ result: Result<HandoffMac, HandoffFailure>, connection: HandoffLink) {
        isPairing = false
        switch result {
        case .success(let mac):
            notice = nil
            self.mac = mac
            link = connection
            startBrowsing()
            refresh()
        case .failure(let failure):
            notice = failure.text
        }
    }

    private func forgotten(_ result: Result<Void, HandoffFailure>, connection: HandoffLink) {
        switch result {
        case .success:
            notice = nil
            mac = nil
            link = connection
            devices = []
            outcomes = [:]
            earlyEvents = []
        case .failure(let failure):
            notice = failure.text
        }
    }

    /// A request was sent (`Ok`: its id) or refused.
    private func started(request: Result<String, HandoffFailure>, device: HandoffDevice, takeBack: Bool) {
        sending = false
        switch request {
        case .success(let id):
            logger.notice("handoff: \(takeBack ? "back on the Mac" : "move to iPhone", privacy: .public) asked of the Mac")
            apply(
                takeBack
                    ? coordinator.startTakeBack(request: id, deviceID: device.id, deviceName: device.name)
                    : coordinator.startMove(request: id, deviceID: device.id, deviceName: device.name))
            // The Mac may have answered before this ran: now it counts.
            let early = earlyEvents.filter { Self.names($0.event, request: id) }
            earlyEvents.removeAll { Self.names($0.event, request: id) }
            for entry in early {
                clientEvent(entry.event)
            }
        case .failure(let failure):
            logger.error("handoff: the Mac refused the request (\(failure.text, privacy: .public))")
            notice = failure.text
        }
    }

    /// Whether an event is the Mac's answer to `request`.
    nonisolated static func names(_ event: HandoffLinkEvent, request: String) -> Bool {
        switch event {
        case .deviceEvent(let r, _, _, _), .requestUnanswered(let r, _):
            return r == request
        default:
            return false
        }
    }

    /// Runs a client call that returns nothing off the main actor.
    private func send(_ call: @escaping @Sendable (any HandoffClientProtocol) throws -> Void) {
        let client = client
        run({ () -> String? in
            do {
                try call(client)
                return nil
            } catch {
                return HandoffModel.failure(from: error).text
            }
        }, then: { model, text in
            if let text { model.notice = text }
        })
    }

    /// Runs a blocking client call off the main actor and hands its result
    /// to `done` back on the main actor, unless the model is gone by then.
    /// Only the result crosses actors, never the model.
    private func run<T: Sendable>(
        _ work: @escaping @Sendable () -> T,
        then done: @escaping @MainActor (HandoffModel, T) -> Void
    ) {
        Task { [weak self] in
            let value = await Task.detached(priority: .userInitiated, operation: work).value
            guard let self else { return }
            done(self, value)
        }
    }

    private func tickNow() {
        apply(coordinator.tick(now: Date()))
    }

    private func clientEvent(_ event: HandoffLinkEvent) {
        switch event {
        case .connection(let state):
            link = state
            mac = client.mac()
            lastError = client.snapshot().lastError
            if state == .notPaired {
                devices = []
                devicesProblem = nil
                earlyEvents = []
            }
            switch state {
            case .online:
                // A link that came back: the Mac's hold-off ran without us.
                freshListPending = dropped
                dropped = false
                refresh()
            case .connecting, .notFound:
                dropped = true
            case .forgotten:
                notice = "The Mac no longer knows this iPhone. Pair again."
            default:
                break
            }
        case .devices(let problem, let list):
            devices = HandoffDevice.sorted(list)
            devicesProblem = problem
            if freshListPending {
                freshListPending = false
                apply(coordinator.reconnected(devices: list))
            }
        case .deviceEvent(let request, let device, let event, let reason):
            logger.notice("handoff: the Mac says \(String(describing: event), privacy: .public) (\(reason.map { String(describing: $0) } ?? "no reason", privacy: .public))")
            guard coordinator.has(request: request) else {
                if coordinator.lateEvent(request: request, event: event, reason: reason) {
                    publish()
                    return
                }
                return keep(.deviceEvent(request: request, device: device, event: event, reason: reason))
            }
            apply(coordinator.deviceEvent(request: request, event: event, reason: reason))
        case .listUnanswered:
            notice = "The Mac did not answer. It may not be able to read its Bluetooth devices; try again."
        case .requestUnanswered(let request, _):
            guard coordinator.has(request: request) else { return keep(event) }
            apply(coordinator.requestUnanswered(request: request))
        }
    }

    /// An answer to a request that has not started yet: the call that
    /// sends it has not returned to the main actor.
    private func keep(_ event: HandoffLinkEvent) {
        let now = Date()
        earlyEvents.removeAll { now.timeIntervalSince($0.at) > Self.earlyEventLifetime }
        earlyEvents.append((now, event))
        while earlyEvents.count > 32 {
            earlyEvents.removeFirst()
        }
    }

    /// Carries out what the coordinator decided.
    private func apply(_ effects: [MoveEffect]) {
        for effect in effects {
            switch effect {
            case .watchRoute:
                startRouteWatch()
            case .unwatchRoute:
                stopRouteWatch()
            case .connectLink(let deviceID):
                if let peripheral = linkStore.peripheralID(forDevice: deviceID) {
                    headphoneLink = .linking
                    linking.connect(deviceID: deviceID, to: peripheral)
                } else {
                    // No LE link picked: layer 3 alone watches for them.
                    headphoneLink = .idle
                }
            case .cancelLink:
                linking.cancel()
                if headphoneLink == .linking || headphoneLink == .linked {
                    headphoneLink = .idle
                }
            case .report(let request, let deviceID, let got):
                send { try $0.report(request: request, device: deviceID, got: got) }
            }
        }
        publish()
    }

    /// Shows the coordinator's state. Assigns only what changed (the tick
    /// calls this every 400 ms), and reads the list again once an operation
    /// ended: the Mac sends its devices only when asked.
    private func publish() {
        let ended = operation != nil && coordinator.active == nil
        if operation != coordinator.active {
            operation = coordinator.active
            if let active = coordinator.active {
                logger.notice("handoff: \(self.statusText(active), privacy: .public)")
            }
        }
        if outcomes != coordinator.lastOutcome {
            outcomes = coordinator.lastOutcome
        }
        if ended {
            refresh()
        }
    }

    private func startRouteWatch() {
        guard !watchingRoute else { return }
        watchingRoute = true
        routes.onChange = { [weak self] ports in
            DispatchQueue.main.async {
                MainActor.assumeIsolated { self?.routeChanged(ports) }
            }
        }
        // Reports the route now, then every change.
        routes.start()
    }

    private func stopRouteWatch() {
        guard watchingRoute else { return }
        watchingRoute = false
        routes.onChange = nil
        routes.stop()
    }

    private func routeChanged(_ ports: [RoutePort]) {
        route = ports
        guard case .move(let move)? = coordinator.active else { return }
        logger.notice("handoff: the route is now \(ports.map { "\($0.portName) (\($0.kind))" }.joined(separator: ", "), privacy: .public)")
        let client = client
        if RouteNameMatcher.routeHas(deviceNamed: move.deviceName, deviceID: move.deviceID, ports: ports, idOf: { client.deviceID(forAddress: $0) }) {
            apply(coordinator.routeAppeared())
        }
    }

    private func headphoneLinkChanged(_ state: HeadphoneLinkState) {
        headphoneLink = state
    }

    private func startBrowsing() {
        guard browser == nil, !serviceType.isEmpty else { return }
        let browser = makeBrowser(
            serviceType,
            { [weak self] found in
                DispatchQueue.main.async {
                    MainActor.assumeIsolated { self?.found(found) }
                }
            },
            { [weak self] status in
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        guard let self else { return }
                        self.browserStatus = status
                    }
                }
            })
        self.browser = browser
        browser.start()
    }

    private func stopBrowsing() {
        browser?.stop()
        browser = nil
        peers = []
    }

    /// What the browser found (`PeerBrowser` calls it): read as peers,
    /// shown for pairing, and given to the client as the paired Mac's
    /// whereabouts.
    func found(_ found: [HandoffFoundMac]) {
        let parsed = parsePeers(found)
        if parsed != peers {
            peers = parsed
        }
        client.setPeers(parsed)
    }

    // MARK: - Status lines

    nonisolated static func text(_ move: HandoffMove) -> String {
        let name = "“\(move.deviceName)”"
        switch move.phase {
        case .asking:
            return "Asking the Mac to let go of \(name)…"
        case .waiting:
            return "The Mac let go of \(name). Waiting for it to connect to this iPhone…"
        case .hint:
            return "\(name) is not connected to this iPhone yet. The Mac keeps it away for a while longer: turn it on, or connect it under Settings › Bluetooth."
        case .gaveUp:
            return "Asking the Mac to connect \(name) again…"
        case .moved:
            return "\(name) is on this iPhone."
        case .holdOffEnded:
            return "\(name) did not come, and the Mac no longer keeps it away."
        case .backOnMac:
            return "\(name) is back on the Mac."
        case .nowhere:
            return "\(name) is connected nowhere. Pick the Mac on the headphones, or switch them off and on."
        case .failed(let reason):
            return "The Mac could not move \(name): \(reason.text)."
        case .unanswered:
            return "The Mac did not answer the request for \(name)."
        }
    }

    nonisolated static func text(_ back: HandoffTakeBack) -> String {
        let name = "“\(back.deviceName)”"
        switch back.phase {
        case .asking:
            return "Asking the Mac to connect \(name)…"
        case .connected:
            return "\(name) is connected on the Mac."
        case .failed(let reason):
            if reason == .deviceError {
                return "The headphones did not answer the Mac. Pick the Mac on \(name), or switch them off and on, and try again."
            }
            return "The Mac could not connect \(name): \(reason.text)."
        case .unanswered:
            return "The Mac did not answer the request for \(name)."
        }
    }

    /// The link line under the screen's title.
    nonisolated static func text(_ link: HandoffLink) -> String {
        switch link {
        case .notPaired: return "Not paired with a Mac."
        case .notFound: return "Looking for the Mac on this network…"
        case .connecting: return "Connecting to the Mac…"
        case .online(let version):
            return version >= 2 ? "Connected to the Mac." : "The Mac's app needs an update (protocol version \(version))."
        case .forgotten: return "The Mac no longer knows this iPhone."
        }
    }
}

/// The browser of a model that cannot browse.
private final class NoBrowsing: PeerBrowsing, @unchecked Sendable {
    func start() {}
    func stop() {}
}

/// The client of a model whose real client could not start.
private final class UnavailableHandoffClient: HandoffClientProtocol, @unchecked Sendable {
    var onEvent: (@Sendable (HandoffLinkEvent) -> Void)?

    func mac() -> HandoffMac? { nil }
    func snapshot() -> HandoffSnapshot {
        HandoffSnapshot(connection: .notPaired, mac: nil, devices: [], lastError: nil)
    }
    func setPeers(_ peers: [HandoffPeer]) {}
    func pair(_ peer: HandoffPeer, code: String) throws -> HandoffMac { throw HandoffFailure.unsupported }
    func forget() throws { throw HandoffFailure.unsupported }
    func list() throws { throw HandoffFailure.unsupported }
    func release(_ device: String) throws -> String { throw HandoffFailure.unsupported }
    func report(request: String, device: String, got: Bool) throws { throw HandoffFailure.unsupported }
    func takeBack(_ device: String) throws -> String { throw HandoffFailure.unsupported }
    func deviceID(forAddress address: String) -> String? { nil }
    func wake() {}
    func stop() {}
}
