import Foundation

// The logic of one move, without the platform: the audio route, Core
// Bluetooth and the peer-link client stay behind `AudioRouteWatching`,
// `HeadphoneLinking` and `HandoffClientProtocol`; `MoveCoordinator` decides
// what each event means and returns what to do. Tested with fakes.

/// One output of this iPhone's audio route.
enum RoutePortKind: Equatable, Sendable {
    case bluetoothA2DP, bluetoothHFP, bluetoothLE, other
}

struct RoutePort: Equatable, Sendable {
    let portName: String
    /// The name of the port's data source, when the system gives one.
    let sourceName: String?
    let kind: RoutePortKind
    /// The port's UID: for Bluetooth, the device address and a suffix
    /// ("AA:BB:CC:DD:EE:FF-tacl").
    var uid: String = ""

    var isBluetooth: Bool { kind != .other }

    /// What the route line shows.
    var label: String {
        if let sourceName, !sourceName.isEmpty, sourceName != portName {
            return "\(portName) (\(sourceName))"
        }
        return portName
    }
}

/// Whether the audio route is the headphones the Mac named.
enum RouteNameMatcher {
    /// The name the Mac shows for a device it has no name for: never a match.
    static let placeholder = "Bluetooth device"

    /// The Bluetooth address a port's UID begins with
    /// ("A0:B1:C2:D3:E4:F5-tacl" → "a0:b1:c2:d3:e4:f5"), or nil.
    static func address(ofPortUID uid: String) -> String? {
        let hex = uid.prefix(17).lowercased().filter { $0 != ":" }
        guard uid.count >= 17, hex.count == 12, hex.allSatisfy(\.isHexDigit) else { return nil }
        return stride(from: 0, to: 12, by: 2).map { i -> String in
            let start = hex.index(hex.startIndex, offsetBy: i)
            return String(hex[start..<hex.index(start, offsetBy: 2)])
        }.joined(separator: ":")
    }

    /// Lower case, letters and digits only: "WH-1000XM5" and "wh-1000xm5",
    /// "AirPods Pro" and "airpods pro" are the same.
    static func normalized(_ name: String) -> String {
        String(name.lowercased().filter { $0.isLetter || $0.isNumber })
    }

    /// True when a Bluetooth port of `ports` carries exactly the device's
    /// name (as its port name or its data source's). A generic port name
    /// ("Bluetooth Headset") is not the device: the move waits rather than
    /// reporting a guess.
    static func routeHas(deviceNamed deviceName: String, ports: [RoutePort]) -> Bool {
        routeHas(deviceNamed: deviceName, deviceID: nil, ports: ports, idOf: { _ in nil })
    }

    /// The same, and first by the Bluetooth address: the phone may name
    /// the headphones otherwise than the Mac ("AirPods" here, "AirPods 4
    /// (ANC)" there). The Mac names a device by an id derived from its
    /// address and the pairing key; `idOf` derives it from a port's address.
    static func routeHas(deviceNamed deviceName: String, deviceID: String?, ports: [RoutePort], idOf: (String) -> String?) -> Bool {
        if let deviceID {
            let ids = ports.filter(\.isBluetooth).compactMap { address(ofPortUID: $0.uid) }.compactMap(idOf)
            if ids.contains(deviceID.lowercased()) {
                return true
            }
        }
        let wanted = normalized(deviceName)
        guard !wanted.isEmpty, wanted != normalized(placeholder) else { return false }
        return ports.contains { port in
            guard port.isBluetooth else { return false }
            return normalized(port.portName) == wanted || port.sourceName.map { normalized($0) == wanted } == true
        }
    }
}

/// What the coordinator asks the model to do.
enum MoveEffect: Equatable {
    /// Watch the audio route until the move is over (layer 3).
    case watchRoute
    case unwatchRoute
    /// Ask for the headphones over the LE link (layer 2).
    case connectLink(deviceID: String)
    case cancelLink
    /// Tell the Mac how the release ended.
    case report(request: String, deviceID: String, got: Bool)
}

/// Where a move stands.
enum MovePhase: Equatable {
    /// The request was sent; the Mac has not answered.
    case asking
    /// The Mac let the device go and keeps it away: it should come here.
    case waiting
    /// It has not come for a while: the hint is shown.
    case hint
    /// The user gave up; the Mac is asked to connect it again.
    case gaveUp
    /// It is this iPhone's audio route, and the Mac was told.
    case moved
    /// Over: the Mac's window ended before it came.
    case holdOffEnded
    /// Over: back on the Mac (after a give-up, or seen there after a
    /// dropped link).
    case backOnMac
    /// Over: the Mac could not reconnect it after a give-up.
    case nowhere
    /// Over: the Mac could not do it.
    case failed(HandoffReason)
    /// Over: the Mac did not answer.
    case unanswered

    var isOver: Bool {
        switch self {
        case .asking, .waiting, .hint, .gaveUp: return false
        default: return true
        }
    }

    /// The user can still give up.
    var canGiveUp: Bool {
        self == .asking || self == .waiting || self == .hint
    }
}

struct HandoffMove: Equatable, Identifiable {
    let request: String
    let deviceID: String
    let deviceName: String
    var phase: MovePhase
    /// When the hint is due: a few seconds after the Mac let go.
    var hintDueAt: Date?
    /// When the Mac's hold-off is over whatever happened (it never lasts
    /// longer than four windows): a move still open then lost the Mac's
    /// last word with the link, and ends here.
    var overAt: Date?
    /// Layer 2 was started for this move.
    var linkTried = false
    /// The headphones became the route before the Mac confirmed the
    /// release: report them once it does.
    var arrivedEarly = false
    /// The give-up report was sent.
    var gaveUpReported = false

    var id: String { request }
}

enum TakeBackPhase: Equatable {
    case asking, connected
    case failed(HandoffReason)
    case unanswered

    var isOver: Bool {
        self != .asking
    }
}

/// "Back on the Mac": the Mac connects the device there.
struct HandoffTakeBack: Equatable, Identifiable {
    let request: String
    let deviceID: String
    let deviceName: String
    var phase: TakeBackPhase

    var id: String { request }
}

enum HandoffOperation: Equatable {
    case move(HandoffMove)
    case takeBack(HandoffTakeBack)

    var request: String {
        switch self {
        case .move(let move): return move.request
        case .takeBack(let back): return back.request
        }
    }

    var deviceID: String {
        switch self {
        case .move(let move): return move.deviceID
        case .takeBack(let back): return back.deviceID
        }
    }

    var deviceName: String {
        switch self {
        case .move(let move): return move.deviceName
        case .takeBack(let back): return back.deviceName
        }
    }

    var isOver: Bool {
        switch self {
        case .move(let move): return move.phase.isOver
        case .takeBack(let back): return back.phase.isOver
        }
    }
}

/// One move or take-back at a time, what its events mean, and what the
/// screen shows of the ones that ended.
struct MoveCoordinator {
    /// Seconds after the Mac let go until the hint appears.
    var hintDelay: TimeInterval
    /// Seconds after the Mac let go until a move that heard nothing more
    /// ends anyway: the Mac's longest hold-off (four 30 s windows, see
    /// `HOLD_OFF_MAX_WINDOWS` in `peer-link`) and a margin.
    var holdOffLimit: TimeInterval

    /// The operation in progress.
    private(set) var active: HandoffOperation?
    /// The last operation that ended, per device: the status line under
    /// the device.
    private(set) var lastOutcome: [String: HandoffOperation] = [:]

    init(hintDelay: TimeInterval = 8, holdOffLimit: TimeInterval = 130) {
        self.hintDelay = hintDelay
        self.holdOffLimit = holdOffLimit
    }

    var busy: Bool { active != nil }

    /// Whether `request` is the one in progress (events of any other are
    /// not this coordinator's: an older move, or one that has not started
    /// yet because the call that sends it has not returned).
    func has(request: String) -> Bool {
        active?.request == request
    }

    /// "Move to iPhone": the request was sent under `request`.
    mutating func startMove(request: String, deviceID: String, deviceName: String) -> [MoveEffect] {
        guard active == nil else { return [] }
        active = .move(HandoffMove(request: request, deviceID: deviceID, deviceName: deviceName, phase: .asking))
        return [.watchRoute]
    }

    /// "Back on the Mac".
    mutating func startTakeBack(request: String, deviceID: String, deviceName: String) -> [MoveEffect] {
        guard active == nil else { return [] }
        active = .takeBack(HandoffTakeBack(request: request, deviceID: deviceID, deviceName: deviceName, phase: .asking))
        return []
    }

    /// The headphones are an output of this iPhone's audio route (the
    /// caller matched the name).
    mutating func routeAppeared() -> [MoveEffect] {
        guard case .move(var move) = active, !move.phase.isOver, move.phase != .gaveUp else { return [] }
        // Before the Mac confirmed the release its answer would be ignored:
        // report once it does.
        guard move.phase != .asking else {
            move.arrivedEarly = true
            active = .move(move)
            return []
        }
        return end(move, phase: .moved, effects: [.report(request: move.request, deviceID: move.deviceID, got: true)])
    }

    /// The user gives up: the Mac connects the device again.
    mutating func giveUp() -> [MoveEffect] {
        guard case .move(var move) = active, move.phase.canGiveUp else { return [] }
        var effects: [MoveEffect] = [.cancelLink]
        move.phase = .gaveUp
        if move.hintDueAt != nil {
            // The Mac let go already; ask for it back.
            move.gaveUpReported = true
            effects.append(.report(request: move.request, deviceID: move.deviceID, got: false))
        }
        active = .move(move)
        return effects
    }

    /// The hint is due, or the Mac's hold-off is over by now.
    mutating func tick(now: Date) -> [MoveEffect] {
        guard case .move(var move) = active else { return [] }
        if let over = move.overAt, now >= over, !move.phase.isOver {
            // The Mac's last word (window over, back on the Mac) was lost
            // with the link: the move cannot be open any more.
            return end(move, phase: move.phase == .gaveUp ? .unanswered : .holdOffEnded)
        }
        guard move.phase == .waiting, let due = move.hintDueAt, now >= due else { return [] }
        move.phase = .hint
        active = .move(move)
        return []
    }

    /// What the Mac says about a request.
    mutating func deviceEvent(request: String, event: HandoffDeviceEvent, reason: HandoffReason?, now: Date = Date()) -> [MoveEffect] {
        switch active {
        case .move(var move) where move.request == request:
            switch event {
            case .released, .keptAway:
                var effects: [MoveEffect] = []
                if move.phase == .asking {
                    move.phase = .waiting
                    move.hintDueAt = now.addingTimeInterval(hintDelay)
                }
                if move.overAt == nil {
                    move.overAt = now.addingTimeInterval(holdOffLimit)
                }
                // Layer 2 runs from the moment the Mac let go, for a move
                // that still wants the headphones.
                if !move.linkTried, move.phase.canGiveUp {
                    move.linkTried = true
                    effects.append(.connectLink(deviceID: move.deviceID))
                }
                if move.phase == .gaveUp, !move.gaveUpReported {
                    move.gaveUpReported = true
                    effects.append(.report(request: move.request, deviceID: move.deviceID, got: false))
                }
                if move.arrivedEarly, move.phase == .waiting || move.phase == .hint {
                    return end(move, phase: .moved, effects: effects + [.report(request: move.request, deviceID: move.deviceID, got: true)])
                }
                active = .move(move)
                return effects
            case .holdOffEnded:
                return end(move, phase: .holdOffEnded)
            case .backOnMac:
                return end(move, phase: .backOnMac)
            case .nowhere:
                return end(move, phase: .nowhere)
            case .failed:
                return end(move, phase: .failed(reason ?? .deviceError))
            case .connected:
                return []
            }
        case .takeBack(var back) where back.request == request:
            switch event {
            case .connected:
                back.phase = .connected
            case .failed:
                back.phase = .failed(reason ?? .deviceError)
            default:
                return []
            }
            return finish(.takeBack(back), effects: [])
        default:
            // An event for a request that is over, or none: nothing to do.
            return []
        }
    }

    /// The Mac did not answer a request, or the link went down before its answer.
    mutating func requestUnanswered(request: String) -> [MoveEffect] {
        switch active {
        case .move(var move) where move.request == request:
            return end(move, phase: .unanswered)
        case .takeBack(var back) where back.request == request:
            back.phase = .unanswered
            return finish(.takeBack(back), effects: [])
        default:
            return []
        }
    }

    /// The link came back and the Mac's fresh list says where things are:
    /// the device is on the Mac again, so it will not come here.
    mutating func reconnected(devices: [HandoffDevice]) -> [MoveEffect] {
        guard case .move(let move) = active, move.phase == .waiting || move.phase == .hint || move.phase == .gaveUp else { return [] }
        guard devices.first(where: { $0.id == move.deviceID })?.connected == true else { return [] }
        return end(move, phase: .backOnMac)
    }

    /// A final answer to a request that already ended with a timed-out
    /// call: the Mac's call returned late, and the last event of a request
    /// is the one that counts. True when it changed that status line.
    mutating func lateEvent(request: String, event: HandoffDeviceEvent, reason: HandoffReason?) -> Bool {
        guard let (deviceID, operation) = lastOutcome.first(where: { $0.value.request == request }) else { return false }
        switch operation {
        case .takeBack(var back) where back.phase == .failed(.timeout):
            switch event {
            case .connected: back.phase = .connected
            case .failed: back.phase = .failed(reason ?? .deviceError)
            default: return false
            }
            lastOutcome[deviceID] = .takeBack(back)
        case .move(var move) where move.phase == .failed(.timeout):
            switch event {
            case .holdOffEnded: move.phase = .holdOffEnded
            case .backOnMac: move.phase = .backOnMac
            case .nowhere: move.phase = .nowhere
            case .failed: move.phase = .failed(reason ?? .deviceError)
            default: return false
            }
            lastOutcome[deviceID] = .move(move)
        default:
            return false
        }
        return true
    }

    /// Forgets the status line of a device.
    mutating func clearOutcome(deviceID: String) {
        lastOutcome[deviceID] = nil
    }

    /// A move ends: its link attempts stop and the route is no longer watched.
    private mutating func end(_ move: HandoffMove, phase: MovePhase, effects: [MoveEffect] = []) -> [MoveEffect] {
        var move = move
        move.phase = phase
        return finish(.move(move), effects: effects + [.cancelLink, .unwatchRoute])
    }

    private mutating func finish(_ operation: HandoffOperation, effects: [MoveEffect]) -> [MoveEffect] {
        active = nil
        lastOutcome[operation.deviceID] = operation
        return effects
    }
}
