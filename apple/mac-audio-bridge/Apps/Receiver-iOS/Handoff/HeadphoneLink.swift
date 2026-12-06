import AVFoundation
import CoreBluetooth
import Foundation
import os

// Core Bluetooth and the audio session behind the protocols of
// `HandoffProtocols.swift`. Neither is touched by a test: the test target
// does not compile this file.

/// `AVAudioSession.routeChangeNotification` and `currentRoute.outputs`.
final class AudioSessionRouteWatcher: AudioRouteWatching, @unchecked Sendable {
    private let lock = NSLock()
    private var handler: (@Sendable ([RoutePort]) -> Void)?
    /// Main-actor only.
    private var observer: NSObjectProtocol?

    var onChange: (@Sendable ([RoutePort]) -> Void)? {
        get { lock.withLock { handler } }
        set { lock.withLock { handler = newValue } }
    }

    func currentPorts() -> [RoutePort] {
        Self.ports()
    }

    func start() {
        guard observer == nil else { return }
        observer = NotificationCenter.default.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) { [weak self] _ in
            guard let self else { return }
            self.lock.withLock { self.handler }?(Self.ports())
        }
        lock.withLock { handler }?(Self.ports())
    }

    func stop() {
        if let observer {
            NotificationCenter.default.removeObserver(observer)
        }
        observer = nil
    }

    static func ports() -> [RoutePort] {
        AVAudioSession.sharedInstance().currentRoute.outputs.map { port in
            RoutePort(portName: port.portName, sourceName: port.dataSources?.first?.dataSourceName, kind: kind(of: port.portType), uid: port.uid)
        }
    }

    static func kind(of type: AVAudioSession.Port) -> RoutePortKind {
        switch type {
        case .bluetoothA2DP: return .bluetoothA2DP
        case .bluetoothHFP: return .bluetoothHFP
        case .bluetoothLE: return .bluetoothLE
        default: return .other
        }
    }
}

/// A `CBCentralManager` that connects the headphones the user linked, with
/// `CBConnectPeripheralOptionEnableTransportBridgingKey`. State is
/// confined to `queue`; the handlers hop to the main actor themselves.
final class CoreBluetoothHeadphoneLink: NSObject, HeadphoneLinking, @unchecked Sendable, CBCentralManagerDelegate {
    private static let scanSeconds: TimeInterval = 15

    private let queue = DispatchQueue(label: "dev.jash90.MacAudioBridge.headphone-link")
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "headphone-link")
    private let lock = NSLock()
    private var stateHandler: (@Sendable (HeadphoneLinkState) -> Void)?
    private var foundHandler: (@Sendable ([HeadphonePeripheral]) -> Void)?

    // Confined to `queue`:
    private var central: CBCentralManager?
    private var peripherals: [UUID: CBPeripheral] = [:]
    private var names: [UUID: String] = [:]
    private var signals: [UUID: Int] = [:]
    /// The peripheral a move wants.
    private var target: UUID?
    private var scanStop: DispatchWorkItem?
    /// A scan was asked for: it starts once Bluetooth is on.
    private var wantsScan = false

    var onState: (@Sendable (HeadphoneLinkState) -> Void)? {
        get { lock.withLock { stateHandler } }
        set { lock.withLock { stateHandler = newValue } }
    }

    var onFound: (@Sendable ([HeadphonePeripheral]) -> Void)? {
        get { lock.withLock { foundHandler } }
        set { lock.withLock { foundHandler = newValue } }
    }

    func prepare() {
        queue.async { [self] in
            if central == nil {
                central = CBCentralManager(delegate: self, queue: queue)
            }
        }
    }

    func connect(deviceID: String, to peripheralID: UUID) {
        queue.async { [self] in
            prepareOnQueue()
            guard let central else { return }
            let peripheral = peripherals[peripheralID] ?? central.retrievePeripherals(withIdentifiers: [peripheralID]).first
            guard let peripheral else {
                logger.notice("headphone link: the linked peripheral is not known to Bluetooth")
                emit(.failed("The headphones were not found over Bluetooth. They may still connect by themselves."))
                return
            }
            peripherals[peripheralID] = peripheral
            target = peripheralID
            if central.state == .poweredOn {
                emit(.linking)
                central.connect(peripheral, options: [CBConnectPeripheralOptionEnableTransportBridgingKey: true])
            }
        }
    }

    func cancel() {
        queue.async { [self] in
            if let target, let peripheral = peripherals[target] {
                central?.cancelPeripheralConnection(peripheral)
            }
            target = nil
            stopScanOnQueue()
        }
    }

    func startScan() {
        queue.async { [self] in
            prepareOnQueue()
            guard let central else { return }
            peripherals.removeAll(keepingCapacity: true)
            names.removeAll(keepingCapacity: true)
            signals.removeAll(keepingCapacity: true)
            emitFound()
            wantsScan = true
            guard central.state == .poweredOn else {
                if let unavailable = state(of: central.state) {
                    emit(unavailable)
                }
                return
            }
            scanOnQueue()
        }
    }

    func stopScan() {
        queue.async { [self] in
            stopScanOnQueue()
        }
    }

    // MARK: - Queue-confined

    private func prepareOnQueue() {
        if central == nil {
            central = CBCentralManager(delegate: self, queue: queue)
        }
    }

    private func scanOnQueue() {
        guard wantsScan, let central, central.state == .poweredOn else { return }
        central.scanForPeripherals(withServices: nil, options: nil)
        let stop = DispatchWorkItem { [weak self] in
            self?.stopScanOnQueue()
        }
        scanStop?.cancel()
        scanStop = stop
        queue.asyncAfter(deadline: .now() + Self.scanSeconds, execute: stop)
    }

    private func stopScanOnQueue() {
        wantsScan = false
        scanStop?.cancel()
        scanStop = nil
        central?.stopScan()
    }

    private func emit(_ state: HeadphoneLinkState) {
        lock.withLock { stateHandler }?(state)
    }

    private func emitFound() {
        let found = signals.keys.sorted { (signals[$0] ?? 0) > (signals[$1] ?? 0) }.map { id in
            HeadphonePeripheral(id: id, name: names[id] ?? "Bluetooth device", rssi: signals[id] ?? 0)
        }
        lock.withLock { foundHandler }?(found)
    }

    private func state(of state: CBManagerState) -> HeadphoneLinkState? {
        switch state {
        case .poweredOff: return .unavailable("Bluetooth is off on this iPhone.")
        case .unauthorized: return .unavailable("Allow Bluetooth access for Mac Audio Bridge in Settings.")
        case .unsupported: return .unavailable("Bluetooth is not available on this device.")
        default: return nil
        }
    }

    // MARK: - CBCentralManagerDelegate (on `queue`)

    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        if let unavailable = state(of: central.state) {
            emit(unavailable)
            return
        }
        guard central.state == .poweredOn else { return }
        if wantsScan {
            scanOnQueue()
        }
        if let target, let peripheral = peripherals[target] {
            emit(.linking)
            central.connect(peripheral, options: [CBConnectPeripheralOptionEnableTransportBridgingKey: true])
        }
    }

    func centralManager(_ central: CBCentralManager, didDiscover peripheral: CBPeripheral, advertisementData: [String: Any], rssi RSSI: NSNumber) {
        peripherals[peripheral.identifier] = peripheral
        let advertised = advertisementData[CBAdvertisementDataLocalNameKey] as? String
        names[peripheral.identifier] = peripheral.name ?? advertised ?? names[peripheral.identifier]
        signals[peripheral.identifier] = RSSI.intValue
        emitFound()
    }

    func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        guard peripheral.identifier == target else { return }
        logger.notice("headphone link: connected over LE, transport bridging requested")
        emit(.linked)
    }

    func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: (any Error)?) {
        guard peripheral.identifier == target else { return }
        target = nil
        logger.notice("headphone link: the connection failed (\(error?.localizedDescription ?? "no reason", privacy: .public))")
        emit(.failed("The Bluetooth link did not come up. The headphones may still connect by themselves."))
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: (any Error)?) {
        guard peripheral.identifier == target else { return }
        target = nil
        logger.notice("headphone link: disconnected (\(error?.localizedDescription ?? "by us", privacy: .public))")
        emit(.failed("The Bluetooth link dropped. The headphones may still connect by themselves."))
    }
}
