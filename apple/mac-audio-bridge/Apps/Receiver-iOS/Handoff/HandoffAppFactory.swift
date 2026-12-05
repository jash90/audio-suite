import Foundation
import os
import SuiteCore

// How the app builds the phone handoff: the engine's client with the
// system's Bluetooth, audio session and Bonjour. Not part of the test
// target, which gives `HandoffModel` fakes instead.

extension HandoffModel {
    /// The model as the app runs it: the engine's client, the system's
    /// Bluetooth, audio session and Bonjour. When the client cannot start
    /// (the keychain failed), the model only shows why.
    ///
    /// SwiftUI evaluates a `@StateObject`'s value outside the main actor's
    /// knowledge, although on the main thread; this says so.
    nonisolated static func makeDefault() -> HandoffModel {
        MainActor.assumeIsolated { Self.makeOnMainActor() }
    }

    @MainActor
    private static func makeOnMainActor() -> HandoffModel {
        let linking = CoreBluetoothHeadphoneLink()
        let routes = AudioSessionRouteWatcher()
        do {
            let client = try RustHandoffClient(name: ReceiverIdentity.serviceName())
            return HandoffModel(
                client: client, linking: linking, routes: routes, serviceType: RustHandoffClient.serviceType,
                parsePeers: { RustHandoffClient.peers(from: $0) },
                makeBrowser: { PeerBrowser(serviceType: $0, onFound: $1, onStatus: $2) })
        } catch {
            let logger = Logger(subsystem: "dev.jash90.MacAudioBridge", category: "handoff")
            logger.error("handoff: the engine's client did not start (\(HandoffModel.failure(from: error).text, privacy: .public))")
            return HandoffModel(startupFailure: HandoffModel.failure(from: error).text, linking: linking, routes: routes)
        }
    }
}
