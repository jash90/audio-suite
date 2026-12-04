import Foundation

// What the phone handoff needs from the platform, as protocols and plain
// values, so that `HandoffModel` and its tests do not touch Core
// Bluetooth, the audio session or Bonjour. The app's implementations are
// `CoreBluetoothHeadphoneLink`, `AudioSessionRouteWatcher` and
// `PeerBrowser`.

/// The audio route of this iPhone's session (layer 3): what plays now,
/// and a call when it changes.
protocol AudioRouteWatching: AnyObject, Sendable {
    /// Called on a system thread when the route changes, and once at `start`.
    var onChange: (@Sendable ([RoutePort]) -> Void)? { get set }
    func currentPorts() -> [RoutePort]
    func start()
    func stop()
}

/// How the LE link to the headphones (layer 2) stands.
enum HeadphoneLinkState: Equatable, Sendable {
    case idle
    case linking
    /// Connected over LE: iOS pages the headphones and brings up the audio profiles.
    case linked
    case failed(String)
    /// Bluetooth is off, or the app may not use it.
    case unavailable(String)
}

/// A Bluetooth LE peripheral the picker found.
struct HeadphonePeripheral: Equatable, Sendable, Identifiable {
    let id: UUID
    let name: String
    let rssi: Int
}

/// Core Bluetooth for layer 2, behind a protocol so the model can be
/// tested without it.
protocol HeadphoneLinking: AnyObject, Sendable {
    var onState: (@Sendable (HeadphoneLinkState) -> Void)? { get set }
    /// The peripherals found while scanning (the newest list each time).
    var onFound: (@Sendable ([HeadphonePeripheral]) -> Void)? { get set }
    /// Creates the central manager: iOS asks for Bluetooth access the first time.
    func prepare()
    /// Connects the peripheral and asks iOS to bridge to the classic profiles.
    func connect(deviceID: String, to peripheralID: UUID)
    func cancel()
    func startScan()
    func stopScan()
}

/// Which LE peripheral is which of the Mac's devices: picked once by the
/// user, kept for the app.
/// `UserDefaults` is thread-safe; the store has no other state.
struct HeadphoneLinkStore: @unchecked Sendable {
    private static let key = "handoffHeadphoneLinks"
    private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    func peripheralID(forDevice deviceID: String) -> UUID? {
        let links = defaults.dictionary(forKey: Self.key) as? [String: String]
        return links?[deviceID].flatMap(UUID.init(uuidString:))
    }

    func set(peripheralID: UUID, forDevice deviceID: String) {
        var links = (defaults.dictionary(forKey: Self.key) as? [String: String]) ?? [:]
        links[deviceID] = peripheralID.uuidString
        defaults.set(links, forKey: Self.key)
    }
}


/// How the browse for the Mac is going.
enum HandoffBrowseStatus: Equatable, Sendable {
    case starting
    case browsing
    case localNetworkDenied
    case failed(String)
}

/// Finds the Macs that advertise the peer-link service (`PeerBrowser`).
protocol PeerBrowsing: AnyObject, Sendable {
    func start()
    func stop()
}
