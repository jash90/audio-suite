import dnssd
import Foundation
import Network
import os

/// Finds the Macs that advertise the peer-link service and where to reach
/// them.
///
/// Browsing goes through `NWBrowser` (the system's Bonjour daemon). The
/// Rust crate's own browser sends mDNS from raw multicast sockets, which
/// iOS allows only with the multicast entitlement. A browse result carries
/// the TXT record but no address, so each result is resolved with
/// `DNSServiceResolve` (host and port) and `DNSServiceGetAddrInfo` (its
/// addresses), and reported as a `HandoffFoundMac`. The record is a hint
/// only: the session proves who the Mac is.
///
/// Owned by `HandoffModel`; restarts itself after a failure. State is
/// confined to `queue` (the `dns_sd` callbacks are delivered there too);
/// results go out through `@Sendable` callbacks the owner hops to the
/// main actor.
final class PeerBrowser: PeerBrowsing, @unchecked Sendable {
    private static let restartDelay: TimeInterval = 2
    /// How long an address lookup may take before the Mac is reported with
    /// what was found so far (more is reported when it arrives).
    private static let addressWindow: TimeInterval = 1

    private let queue = DispatchQueue(label: "dev.jash90.MacAudioBridge.peer-browser")
    private let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "peer-browser")
    /// The service type as `dns_sd.h` wants it (`_audiosuite-peer._tcp`).
    private let serviceType: String
    private let onFound: @Sendable ([HandoffFoundMac]) -> Void
    private let onStatus: @Sendable (HandoffBrowseStatus) -> Void

    // Confined to `queue`:
    private var browser: NWBrowser?
    private var generation: UInt64 = 0
    /// The TXT record of each instance on the air, by instance name.
    private var advertised: [String: [HandoffTxtEntry]] = [:]
    /// The resolutions in progress, by instance name.
    private var resolutions: [String: Resolution] = [:]
    /// Where each instance was resolved to, by instance name.
    private var located: [String: Located] = [:]

    /// What a resolution found.
    private struct Located: Equatable {
        var port: UInt16
        var addresses: [String]
    }

    init(serviceType: String, onFound: @escaping @Sendable ([HandoffFoundMac]) -> Void, onStatus: @escaping @Sendable (HandoffBrowseStatus) -> Void) {
        self.serviceType = serviceType
        self.onFound = onFound
        self.onStatus = onStatus
    }

    func start() {
        queue.async { [self] in
            startOnQueue()
        }
    }

    func stop() {
        queue.async { [self] in
            generation &+= 1
            browser?.cancel()
            browser = nil
            for resolution in resolutions.values {
                resolution.cancel()
            }
            resolutions.removeAll()
            advertised.removeAll()
            located.removeAll()
        }
    }

    // MARK: - Queue-confined

    private func startOnQueue() {
        browser?.cancel()
        generation &+= 1
        let descriptor = NWBrowser.Descriptor.bonjourWithTXTRecord(type: serviceType, domain: "local.")
        let newBrowser = NWBrowser(for: descriptor, using: NWParameters())
        newBrowser.stateUpdateHandler = Self.makeStateHandler(browser: self, generation: generation)
        newBrowser.browseResultsChangedHandler = Self.makeResultsHandler(browser: self, generation: generation)
        browser = newBrowser
        onStatus(.starting)
        newBrowser.start(queue: queue)
    }

    private func handleState(_ state: NWBrowser.State, generation: UInt64) {
        guard generation == self.generation else { return }
        switch state {
        case .ready:
            onStatus(.browsing)
        case .waiting(let error):
            onStatus(Self.isPolicyDenied(error) ? .localNetworkDenied : .failed(error.localizedDescription))
        case .failed(let error):
            logger.error("Peer browser failed: \(error.localizedDescription, privacy: .public)")
            onStatus(Self.isPolicyDenied(error) ? .localNetworkDenied : .failed(error.localizedDescription))
            browser?.cancel()
            browser = nil
            queue.asyncAfter(deadline: .now() + Self.restartDelay) { [self] in
                guard generation == self.generation, browser == nil else { return }
                startOnQueue()
            }
        default:
            break
        }
    }

    private func handleResults(_ found: Set<NWBrowser.Result>, generation: UInt64) {
        guard generation == self.generation else { return }
        // A Mac seen on several interfaces is one.
        var seen: [String: (txt: [HandoffTxtEntry], interface: UInt32)] = [:]
        for result in found {
            guard case .service(let name, _, _, _) = result.endpoint, case .bonjour(let txt) = result.metadata else { continue }
            if seen[name] == nil {
                seen[name] = (Self.entries(txt), Self.interface(of: result.endpoint))
            }
        }
        // Gone: stop resolving and forget where it was.
        for name in advertised.keys where seen[name] == nil {
            resolutions.removeValue(forKey: name)?.cancel()
            located[name] = nil
        }
        for (name, result) in seen where advertised[name] != result.txt {
            resolutions.removeValue(forKey: name)?.cancel()
            let resolution = Resolution(
                name: name, serviceType: serviceType, interface: result.interface, queue: queue,
                window: Self.addressWindow
            ) { [weak self] port, addresses in
                guard let self else { return }
                self.resolved(name, port: port, addresses: addresses)
            }
            resolutions[name] = resolution
        }
        advertised = seen.mapValues(\.txt)
        report()
    }

    private func resolved(_ name: String, port: UInt16, addresses: [String]) {
        guard advertised[name] != nil else { return }
        located[name] = Located(port: port, addresses: addresses)
        report()
    }

    private func report() {
        let found = advertised.keys.sorted().map { name in
            HandoffFoundMac(
                instanceName: name, txt: advertised[name] ?? [], addresses: located[name]?.addresses ?? [],
                port: located[name]?.port ?? 0)
        }
        onFound(found)
    }

    // MARK: - Nonisolated factories

    nonisolated private static func makeStateHandler(browser: PeerBrowser, generation: UInt64) -> @Sendable (NWBrowser.State) -> Void {
        { [weak browser] state in
            browser?.handleState(state, generation: generation)
        }
    }

    nonisolated private static func makeResultsHandler(
        browser: PeerBrowser, generation: UInt64
    ) -> @Sendable (Set<NWBrowser.Result>, Set<NWBrowser.Result.Change>) -> Void {
        { [weak browser] results, _ in
            browser?.handleResults(results, generation: generation)
        }
    }

    private static func isPolicyDenied(_ error: NWError) -> Bool {
        if case .dns(let code) = error {
            return code == DNSServiceErrorType(kDNSServiceErr_PolicyDenied)
        }
        return false
    }

    private static func entries(_ txt: NWTXTRecord) -> [HandoffTxtEntry] {
        var out: [HandoffTxtEntry] = []
        for entry in txt {
            out.append(HandoffTxtEntry(key: entry.key, value: entry.value.data.map { String(decoding: $0, as: UTF8.self) } ?? ""))
        }
        return out.sorted { $0.key < $1.key }
    }

    /// The interface a browse result was seen on, for the resolution.
    private static func interface(of endpoint: NWEndpoint) -> UInt32 {
        if case .service(_, _, _, let interface) = endpoint, let index = interface?.index {
            return UInt32(index)
        }
        return 0
    }

    /// `DNSServiceResolve` then `DNSServiceGetAddrInfo` for one instance.
    /// The `dns_sd` callbacks are delivered on `queue` (the dispatch queue
    /// set on each service reference), which is also where this object is
    /// used: nothing needs a lock.
    private final class Resolution: @unchecked Sendable {
        private let queue: DispatchQueue
        private let window: TimeInterval
        /// Called each time more is known (once the first answers are in).
        private let onLocated: @Sendable (_ port: UInt16, _ addresses: [String]) -> Void
        private var resolveRef: DNSServiceRef?
        private var addressRef: DNSServiceRef?
        private var port: UInt16 = 0
        private var addresses: Set<String> = []
        private var cancelled = false

        init(
            name: String, serviceType: String, interface: UInt32, queue: DispatchQueue, window: TimeInterval,
            onLocated: @escaping @Sendable (_ port: UInt16, _ addresses: [String]) -> Void
        ) {
            self.queue = queue
            self.window = window
            self.onLocated = onLocated
            var resolveRef: DNSServiceRef?
            let error = DNSServiceResolve(
                &resolveRef, 0, interface, name, serviceType, "local.",
                { _, _, _, errorCode, _, host, port, _, _, context in
                    guard let context else { return }
                    let resolution = Unmanaged<Resolution>.fromOpaque(context).takeUnretainedValue()
                    let host = host.map { String(cString: $0) } ?? ""
                    resolution.resolved(errorCode: errorCode, host: host, port: UInt16(bigEndian: port))
                }, Unmanaged.passUnretained(self).toOpaque())
            guard error == kDNSServiceErr_NoError, let resolveRef else { return }
            self.resolveRef = resolveRef
            DNSServiceSetDispatchQueue(resolveRef, queue)
        }

        func cancel() {
            cancelled = true
            if let resolveRef {
                DNSServiceRefDeallocate(resolveRef)
            }
            if let addressRef {
                DNSServiceRefDeallocate(addressRef)
            }
            resolveRef = nil
            addressRef = nil
        }

        /// The service resolved to a host and a port: ask for the host's
        /// addresses.
        private func resolved(errorCode: DNSServiceErrorType, host: String, port: UInt16) {
            guard !cancelled, errorCode == kDNSServiceErr_NoError, !host.isEmpty else { return }
            self.port = port
            // A resolve answers again (another interface, a new host): the
            // previous address query ends here. Left running, it would call
            // back into this object after `cancel()` and its release, as
            // `cancel()` only ends the query it knows.
            if let previous = self.addressRef {
                DNSServiceRefDeallocate(previous)
                self.addressRef = nil
            }
            var addressRef: DNSServiceRef?
            let error = DNSServiceGetAddrInfo(
                &addressRef, 0, 0, DNSServiceProtocol(kDNSServiceProtocol_IPv4 | kDNSServiceProtocol_IPv6), host,
                { _, flags, _, errorCode, _, address, _, context in
                    guard let context else { return }
                    let resolution = Unmanaged<Resolution>.fromOpaque(context).takeUnretainedValue()
                    let text = (errorCode == kDNSServiceErr_NoError) ? address.flatMap(PeerBrowser.addressText) : nil
                    resolution.addressed(text, moreComing: flags & kDNSServiceFlagsMoreComing != 0)
                }, Unmanaged.passUnretained(self).toOpaque())
            guard error == kDNSServiceErr_NoError, let addressRef else {
                locate()
                return
            }
            self.addressRef = addressRef
            DNSServiceSetDispatchQueue(addressRef, queue)
            // The answers may be slow or never say "that is all": report
            // what there is after a moment, and again when more arrives.
            queue.asyncAfter(deadline: .now() + window) { [weak self] in
                self?.locate()
            }
        }

        /// One address of the host; the last of a batch comes without `moreComing`.
        private func addressed(_ address: String?, moreComing: Bool) {
            guard !cancelled else { return }
            if let address {
                addresses.insert(address)
            }
            if !moreComing {
                locate()
            }
        }

        private func locate() {
            guard !cancelled else { return }
            onLocated(port, addresses.sorted(by: PeerBrowser.ipv4First))
        }

    }

    /// `sockaddr` → IP literal.
    private static func addressText(_ sockaddr: UnsafePointer<sockaddr>) -> String? {
        var buffer: [CChar] = Array(repeating: 0, count: Int(NI_MAXHOST))
        let result = getnameinfo(sockaddr, socklen_t(sockaddr.pointee.sa_len), &buffer, socklen_t(buffer.count), nil, 0, NI_NUMERICHOST)
        guard result == 0 else { return nil }
        buffer[buffer.count - 1] = 0
        return String(cString: buffer)
    }

    private static func ipv4First(_ a: String, _ b: String) -> Bool {
        (a.contains(":") ? 1 : 0) < (b.contains(":") ? 1 : 0)
    }
}
