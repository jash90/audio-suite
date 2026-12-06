import BridgeCore
import SwiftUI

/// The bottom tab bar's tabs.
enum AppTab: Hashable {
    case now, sources, devices, details, settings
}

/// The app: Now · Sources · Devices · Details · Settings in the system tab bar
/// (Liquid Glass on iOS 26). Owns the receiver model and the phone
/// handoff, and starts them.
struct RootView: View {
    @StateObject private var model = ReceiverModel()
    @StateObject private var handoff: HandoffModel
    @AppStorage("latencyMode") private var latencyMode: JitterLatencyMode = .balanced
    @State private var tab: AppTab = .now
    @Environment(\.scenePhase) private var scenePhase

    init() {
        // The engine's log records reach the app's log from the start.
        DiagnosticLog.shared.start()
        // Built here, on the main thread, rather than in the property's
        // initializer: the handoff's client starts with the app.
        let handoff = HandoffModel.makeDefault()
        _handoff = StateObject(wrappedValue: handoff)
    }

    var body: some View {
        TabView(selection: $tab) {
            Tab("Now", systemImage: "play.circle.fill", value: AppTab.now) {
                NowView(model: model, sources: model.sources, tab: $tab)
            }
            Tab("Sources", systemImage: "laptopcomputer.and.iphone", value: AppTab.sources) {
                NavigationStack {
                    SourcesList(sources: model.sources)
                        .navigationTitle("Sources")
                }
            }
            // Moving the Mac's headphones here and back (as Magic Switch
            // does between Macs): a tab of its own, not a page in Settings.
            Tab("Devices", systemImage: "headphones", value: AppTab.devices) {
                NavigationStack {
                    HandoffView(model: handoff)
                }
            }
            Tab("Details", systemImage: "waveform.path.ecg", value: AppTab.details) {
                NavigationStack {
                    DetailsView(model: model, sources: model.sources)
                }
            }
            Tab("Settings", systemImage: "gearshape", value: AppTab.settings) {
                NavigationStack {
                    SettingsView(model: model, sources: model.sources, latencyMode: $latencyMode)
                }
            }
        }
        .tint(Brand.blue)
        .task {
            model.setLatencyMode(latencyMode)
            model.start()
            handoff.start()
        }
        .onChange(of: latencyMode) { _, mode in
            model.setLatencyMode(mode)
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active {
                model.mic.appBecameActive()
                handoff.appBecameActive()
            } else if phase == .background {
                DiagnosticLog.shared.appWentToBackground()
            }
        }
    }
}
