import Foundation
import SuiteCore

/// The peer-link client of the Rust engine (`crates/suite-ffi`,
/// `HandoffClient`) behind [`HandoffClientProtocol`]: it keeps the link to
/// the paired Mac up and answers the Mac's pings on a thread of its own.
/// The only file of the handoff that imports SuiteCore.
final class RustHandoffClient: HandoffClientProtocol, @unchecked Sendable {
    /// The Bonjour service type a Mac's peer-link node advertises.
    static var serviceType: String { handoffServiceType() }

    /// Reads browse results: those with a peer record, one per Mac.
    static func peers(from found: [HandoffFoundMac]) -> [HandoffPeer] {
        handoffPeers(found: found.map(Self.lower)).map(Self.lift)
    }

    private let client: SuiteCore.HandoffClient
    private let relay: HandoffEventRelay

    /// Starts the client with this phone's identity and pairing keys in
    /// the keychain. `name` is what the Mac lists this phone under.
    init(name: String) throws {
        relay = HandoffEventRelay()
        do {
            client = try SuiteCore.HandoffClient.start(name: name, listener: relay)
        } catch let error as HandoffError {
            throw Self.lift(error)
        }
    }

    deinit {
        client.stop()
    }

    var onEvent: (@Sendable (HandoffLinkEvent) -> Void)? {
        get { relay.onLinkEvent }
        set { relay.onLinkEvent = newValue }
    }

    func mac() -> HandoffMac? {
        client.mac().map(Self.lift)
    }

    func snapshot() -> HandoffSnapshot {
        Self.lift(client.snapshot())
    }

    func setPeers(_ peers: [HandoffPeer]) {
        client.setPeers(peers: peers.map(Self.lower))
    }

    func pair(_ peer: HandoffPeer, code: String) throws -> HandoffMac {
        Self.lift(try call { try client.pair(peer: Self.lower(peer), code: code) })
    }

    func forget() throws {
        try call { try client.forget() }
    }

    func list() throws {
        try call { try client.list() }
    }

    func release(_ device: String) throws -> String {
        try call { try client.release(device: device) }
    }

    func report(request: String, device: String, got: Bool) throws {
        try call { try client.report(request: request, device: device, got: got) }
    }

    func takeBack(_ device: String) throws -> String {
        try call { try client.takeBack(device: device) }
    }

    func deviceID(forAddress address: String) -> String? {
        client.deviceIdFor(address: address)
    }

    func wake() {
        client.wake()
    }

    func stop() {
        client.stop()
    }

    /// Runs an engine call and maps its error.
    private func call<T>(_ body: () throws -> T) throws -> T {
        do {
            return try body()
        } catch let error as HandoffError {
            throw Self.lift(error)
        }
    }

    // MARK: - Conversions (SuiteCore → the app's types)

    private static func lift(_ link: HandoffConnection) -> HandoffLink {
        switch link {
        case .notPaired: return .notPaired
        case .notFound: return .notFound
        case .connecting: return .connecting
        case .online(let version): return .online(version: version)
        case .forgotten: return .forgotten
        }
    }

    private static func lift(_ reason: SuiteCore.HandoffReason) -> HandoffReason {
        switch reason {
        case .notHolder: return .notHolder
        case .busy: return .busy
        case .deviceError: return .deviceError
        case .timeout: return .timeout
        case .conflict: return .conflict
        case .notPaired: return .notPaired
        case .cancelled: return .cancelled
        case .versionMismatch: return .versionMismatch
        case .badCode: return .badCode
        case .notPairing: return .notPairing
        case .protocolError: return .protocolError
        case .unknownDevice: return .unknownDevice
        }
    }

    private static func lift(_ error: HandoffError) -> HandoffFailure {
        switch error {
        case .Stopped: return .stopped
        case .NotPaired: return .notPaired
        case .NotConnected: return .notConnected
        case .TimedOut: return .timedOut
        case .Busy: return .busy
        case .BadCodeText: return .badCodeText
        case .BadId: return .badId
        case .Unsupported: return .unsupported
        case .NeedsUpdate(let version): return .needsUpdate(version: version)
        case .Refused(let reason): return .refused(lift(reason))
        case .Unreachable(let message): return .unreachable(message)
        case .Store(let message): return .store(message)
        }
    }

    private static func lift(_ event: SuiteCore.HandoffDeviceEvent) -> HandoffDeviceEvent {
        switch event {
        case .released: return .released
        case .keptAway: return .keptAway
        case .holdOffEnded: return .holdOffEnded
        case .backOnMac: return .backOnMac
        case .nowhere: return .nowhere
        case .connected: return .connected
        case .failed: return .failed
        }
    }

    private static func lift(_ device: SuiteCore.HandoffDevice) -> HandoffDevice {
        let kind: HandoffDevice.Kind
        switch device.kind {
        case .audio: kind = .audio
        case .hid: kind = .hid
        case .other: kind = .other
        }
        return HandoffDevice(id: device.id, name: device.name, kind: kind, connected: device.connected)
    }

    private static func lift(_ mac: SuiteCore.HandoffMac) -> HandoffMac {
        HandoffMac(id: mac.id, name: mac.name)
    }

    private static func lift(_ peer: SuiteCore.HandoffPeer) -> HandoffPeer {
        HandoffPeer(id: peer.id, name: peer.name, version: peer.version, pairing: peer.pairing, addresses: peer.addresses, port: peer.port)
    }

    private static func lift(_ snapshot: SuiteCore.HandoffSnapshot) -> HandoffSnapshot {
        HandoffSnapshot(
            connection: lift(snapshot.connection),
            mac: snapshot.mac.map(lift),
            devices: snapshot.devices.map(lift),
            lastError: snapshot.lastError)
    }

    private static func lower(_ peer: HandoffPeer) -> SuiteCore.HandoffPeer {
        SuiteCore.HandoffPeer(
            id: peer.id, name: peer.name, version: peer.version, pairing: peer.pairing, addresses: peer.addresses,
            port: peer.port)
    }

    private static func lower(_ found: HandoffFoundMac) -> SuiteCore.HandoffFoundMac {
        SuiteCore.HandoffFoundMac(
            instanceName: found.instanceName,
            txt: found.txt.map { SuiteCore.HandoffTxtEntry(key: $0.key, value: $0.value) },
            addresses: found.addresses,
            port: found.port)
    }

    fileprivate static func lift(_ event: HandoffEvent) -> HandoffLinkEvent {
        switch event {
        case .connection(let state):
            return .connection(lift(state))
        case .devices(let problem, let devices):
            return .devices(problem: problem.map(lift), devices: devices.map(lift))
        case .deviceEvent(let request, let device, let event, let reason):
            return .deviceEvent(request: request, device: device, event: lift(event), reason: reason.map(lift))
        case .listUnanswered:
            return .listUnanswered
        case .requestUnanswered(let request, let device):
            return .requestUnanswered(request: request, device: device)
        }
    }
}

/// Forwards the engine's events (its own thread) to the model.
private final class HandoffEventRelay: HandoffListener, @unchecked Sendable {
    private let lock = NSLock()
    private var handler: (@Sendable (HandoffLinkEvent) -> Void)?

    var onLinkEvent: (@Sendable (HandoffLinkEvent) -> Void)? {
        get { lock.withLock { handler } }
        set { lock.withLock { handler = newValue } }
    }

    func onEvent(event: HandoffEvent) {
        let mapped = RustHandoffClient.lift(event)
        lock.withLock { handler }?(mapped)
    }
}
