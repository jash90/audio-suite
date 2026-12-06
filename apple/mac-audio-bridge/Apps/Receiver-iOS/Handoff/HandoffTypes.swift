import Foundation

// The phone handoff's values as the app uses them. They mirror the Rust
// engine's (`crates/suite-ffi`, `HandoffClient`), which only
// `RustHandoffClient.swift` imports: SuiteCore shares type names with
// BridgeCore, so the rest of the app never sees it.

/// How the link to the paired Mac is.
enum HandoffLink: Equatable, Sendable {
    case notPaired
    /// The paired Mac was not found on the network.
    case notFound
    case connecting
    /// Below version 2 the Mac cannot list, release or connect devices.
    case online(version: UInt8)
    /// The Mac no longer knows this iPhone.
    case forgotten

    var isOnline: Bool {
        if case .online = self { return true }
        return false
    }

    /// True when the Mac speaks the version the phone handoff needs.
    var supportsHandoff: Bool {
        if case .online(let version) = self { return version >= 2 }
        return false
    }
}

struct HandoffMac: Equatable, Sendable, Identifiable {
    let id: String
    let name: String
}

/// A device as the Mac lists it: an opaque id and a name, never an address.
struct HandoffDevice: Equatable, Sendable, Identifiable {
    enum Kind: Equatable, Sendable {
        case audio, hid, other

        var label: String {
            switch self {
            case .audio: return "Audio"
            case .hid: return "Keyboard or mouse"
            case .other: return "Other"
            }
        }

        var symbol: String {
            switch self {
            case .audio: return "headphones"
            case .hid: return "keyboard"
            case .other: return "dot.radiowaves.left.and.right"
            }
        }
    }

    let id: String
    let name: String
    let kind: Kind
    /// Connected to the Mac when the list was made.
    var connected: Bool

    /// Audio devices first, then by name.
    static func sorted(_ devices: [HandoffDevice]) -> [HandoffDevice] {
        devices.sorted { a, b in
            let ka = a.kind == .audio
            let kb = b.kind == .audio
            if ka != kb { return ka }
            return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
        }
    }
}

/// Why the Mac refused or a request failed.
enum HandoffReason: Equatable, Sendable {
    case notHolder, busy, deviceError, timeout, conflict, notPaired, cancelled, versionMismatch, badCode
    case notPairing, protocolError, unknownDevice

    /// For a failed release or take-back.
    var text: String {
        switch self {
        case .notHolder: return "it is not connected on the Mac"
        case .busy: return "the Mac is busy with another move; try again in a moment"
        case .deviceError: return "the Mac's Bluetooth call failed"
        case .timeout: return "the Mac's Bluetooth call timed out"
        case .conflict: return "both sides started a move of the same device"
        case .notPaired: return "the device is not paired with the Mac"
        case .cancelled: return "it was cancelled"
        case .versionMismatch: return "the Mac speaks another protocol version"
        case .badCode: return "wrong code"
        case .notPairing: return "the Mac is not showing a code"
        case .protocolError: return "a protocol error"
        case .unknownDevice: return "the Mac no longer knows this device; read the list again"
        }
    }
}

/// What happened to a request on the Mac.
enum HandoffDeviceEvent: Equatable, Sendable {
    case released, keptAway, holdOffEnded, backOnMac, nowhere, connected, failed
}

/// A Mac found on the network whose Bonjour record is a peer of this app.
struct HandoffPeer: Equatable, Sendable, Identifiable {
    let id: String
    let name: String
    let version: UInt8
    /// The Mac shows a pairing code now.
    let pairing: Bool
    let addresses: [String]
    let port: UInt16
}

/// A browse result as the platform gives it, before its TXT record is read.
struct HandoffFoundMac: Equatable, Sendable {
    let instanceName: String
    let txt: [HandoffTxtEntry]
    let addresses: [String]
    let port: UInt16
}

struct HandoffTxtEntry: Equatable, Sendable {
    let key: String
    let value: String
}

struct HandoffSnapshot: Equatable, Sendable {
    let connection: HandoffLink
    let mac: HandoffMac?
    let devices: [HandoffDevice]
    let lastError: String?
}

/// What the client tells the app (on its own thread).
enum HandoffLinkEvent: Equatable, Sendable {
    case connection(HandoffLink)
    /// The Mac's device list. With a `problem` the Mac could not read its
    /// devices and `devices` is empty.
    case devices(problem: HandoffReason?, devices: [HandoffDevice])
    case deviceEvent(request: String, device: String, event: HandoffDeviceEvent, reason: HandoffReason?)
    /// The Mac did not answer a list in time.
    case listUnanswered
    /// The Mac did not answer a release or a take-back in time, or the
    /// link went down before its answer.
    case requestUnanswered(request: String, device: String)
}

enum HandoffFailure: Error, Equatable, Sendable {
    case stopped, notPaired, notConnected, timedOut, busy, badCodeText, badId, unsupported
    case needsUpdate(version: UInt8)
    case refused(HandoffReason)
    case unreachable(String)
    case store(String)

    /// What to show for a failed action.
    var text: String {
        switch self {
        case .stopped: return "The handoff was stopped."
        case .notPaired: return "Pair the iPhone with the Mac first."
        case .notConnected: return "The Mac is not reachable. Check that it is awake and Mac Audio Bridge is open."
        case .timedOut: return "The Mac did not answer in time; the request was not sent. Try again."
        case .busy: return "Too many requests at once; try again in a moment."
        case .badCodeText: return "The code is six digits."
        case .badId: return "That device is no longer known; read the list again."
        case .unsupported: return "The phone handoff is not supported on this device."
        case .needsUpdate(let version): return "The Mac's app speaks protocol version \(version); version 2 is needed. Update Mac Audio Bridge on the Mac."
        case .refused(let reason):
            switch reason {
            case .badCode: return "That code is wrong. The Mac shows a new one under “Pair a Mac or iPhone”."
            case .notPairing: return "The Mac is not showing a code. On the Mac, click “Pair a Mac or iPhone” first."
            case .notPaired: return "The Mac no longer knows this iPhone. Pair again."
            case .versionMismatch: return "The Mac speaks another protocol version; update Mac Audio Bridge on both."
            default: return "The Mac refused: \(reason.text)."
            }
        case .unreachable(let message): return "The Mac could not be reached. \(message)"
        case .store(let message): return "The keychain could not save the pairing. \(message)"
        }
    }
}

/// What the screen needs from the peer-link client. The app's client is
/// `RustHandoffClient`; the tests give the model a fake.
protocol HandoffClientProtocol: AnyObject, Sendable {
    /// Called on the client's own thread.
    var onEvent: (@Sendable (HandoffLinkEvent) -> Void)? { get set }
    func mac() -> HandoffMac?
    func snapshot() -> HandoffSnapshot
    /// What the browser finds; the paired Mac is dialed where it is.
    func setPeers(_ peers: [HandoffPeer])
    /// Blocks for the handshake; call off the main actor.
    func pair(_ peer: HandoffPeer, code: String) throws -> HandoffMac
    func forget() throws
    func list() throws
    /// Returns the request's id.
    func release(_ device: String) throws -> String
    func report(request: String, device: String, got: Bool) throws
    /// Returns the request's id.
    func takeBack(_ device: String) throws -> String
    /// The id the paired Mac gives the headphones at Bluetooth `address`
    /// ("aa:bb:cc:dd:ee:ff"); nil without a Mac.
    func deviceID(forAddress address: String) -> String?
    /// The app came back from the background.
    func wake()
    func stop()
}
