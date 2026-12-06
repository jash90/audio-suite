import BridgeCore
import SwiftUI
import UIKit

/// "Move Bluetooth devices": the Mac's devices with Move to iPhone and
/// Back on the Mac, the pairing with the code the Mac shows, and what
/// became of each move, from the Mac's events and the audio route.
struct HandoffView: View {
    @ObservedObject var model: HandoffModel
    @State private var pairingPeer: HandoffPeer?
    @State private var linking: HandoffDevice?
    @State private var showsPairing = false

    var body: some View {
        List {
            if let notice = model.notice {
                Section {
                    Text(notice)
                        .font(.footnote)
                        .foregroundStyle(.orange)
                }
            }
            if let failure = model.startupFailure {
                Section {
                    Label(failure, systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                }
            } else {
                switch model.link {
                case .notPaired, .forgotten:
                    pairingSections
                default:
                    EmptyView()
                }
                if model.link != .notPaired {
                    linkSection
                }
                if model.link.supportsHandoff {
                    devicesSection
                    activeSection
                    routeSection
                }
            }
        }
        .listStyle(.insetGrouped)
        .navigationTitle("Bluetooth Devices")
        .toolbar {
            if model.link.supportsHandoff {
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        model.refresh()
                    } label: {
                        Label("Refresh", systemImage: "arrow.clockwise")
                    }
                    .disabled(model.sending || model.operation != nil)
                }
            }
        }
        .sheet(item: $pairingPeer) { peer in
            PairingSheet(model: model, peer: peer)
        }
        .sheet(item: $linking, onDismiss: { model.stopLinking() }) { device in
            HeadphoneLinkPicker(model: model, device: device)
        }
        .onAppear {
            model.refresh()
        }
        .animation(.snappy, value: model.outcomes)
    }

    // MARK: - Pairing

    @ViewBuilder
    private var pairingSections: some View {
        if model.link == .forgotten, !showsPairing {
            Section {
                Text("The Mac no longer knows this iPhone. Pair it again, or forget it here.")
                Button("Pair again") {
                    showsPairing = true
                }
                Button("Forget this Mac", role: .destructive) {
                    model.forget()
                }
            } header: {
                Text(model.mac?.name ?? "Mac")
            }
        } else {
            Section {
                Text("On the Mac, open Audio Suite, go to Devices and click “Pair a Mac or iPhone” to show a code.")
                ForEach(model.peers) { peer in
                    HStack(spacing: 12) {
                        Image(systemName: "laptopcomputer")
                            .foregroundStyle(.secondary)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(peer.name)
                            Text(peer.pairing ? "Showing a code" : "Not showing a code")
                                .font(.footnote)
                                .foregroundStyle(peer.pairing ? Color.secondary : Color.orange)
                        }
                        Spacer()
                        Button("Pair") {
                            pairingPeer = peer
                        }
                        .buttonStyle(.bordered)
                        .disabled(!peer.pairing)
                    }
                }
                if model.peers.isEmpty {
                    switch model.browserStatus {
                    case .localNetworkDenied:
                        Label("Allow Local Network access in Settings to find the Mac.", systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                        openSettingsButton
                    case .failed(let message):
                        Text("Looking for the Mac failed: \(message)")
                            .font(.footnote)
                            .foregroundStyle(.orange)
                    default:
                        Label("Looking for a Mac on this network…", systemImage: "dot.radiowaves.left.and.right")
                            .foregroundStyle(.secondary)
                    }
                }
            } header: {
                Text("Pair with a Mac")
            } footer: {
                Text("Pairing lets this iPhone list the Mac's Bluetooth devices and ask it to let go of them, or to connect them again.")
            }
        }
    }

    // MARK: - The link

    private var linkSection: some View {
        Section {
            if let mac = model.mac {
                LabeledContent("Mac", value: mac.name)
            }
            Label(HandoffModel.text(model.link), systemImage: linkSymbol)
                .foregroundStyle(model.link.isOnline ? Color.secondary : Color.primary)
            if model.link == .notFound {
                Text("The Mac is not on this network, is asleep, or Mac Audio Bridge is closed on it.")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            if !model.link.isOnline, model.link != .notPaired, model.browserStatus == .localNetworkDenied {
                openSettingsButton
            }
            if case .online(let version) = model.link, version < 2 {
                Text("This Mac speaks protocol version \(version). Update Mac Audio Bridge on the Mac to move its devices.")
                    .font(.footnote)
                    .foregroundStyle(.orange)
            }
        } footer: {
            if let error = model.lastError, !model.link.isOnline {
                Text("Last error: \(error)")
            }
        }
    }

    private var linkSymbol: String {
        switch model.link {
        case .notPaired: return "iphone"
        case .notFound: return "questionmark.circle"
        case .connecting: return "arrow.triangle.2.circlepath"
        case .online: return "checkmark.circle"
        case .forgotten: return "exclamationmark.triangle"
        }
    }

    // MARK: - Devices

    private var devicesSection: some View {
        Section {
            if let problem = model.devicesProblem {
                Text("The Mac could not read its Bluetooth devices: \(problem.text).")
                    .foregroundStyle(.orange)
            }
            ForEach(model.devices) { device in
                DeviceRow(model: model, device: device, busy: model.operation != nil || model.sending, linking: $linking)
            }
            if model.devices.isEmpty, model.devicesProblem == nil {
                Label("Reading the Mac's devices…", systemImage: "arrow.triangle.2.circlepath")
                    .foregroundStyle(.secondary)
            }
        } header: {
            Text("Devices on the Mac")
        } footer: {
            Text("Move to iPhone: the Mac lets the headphones go and keeps them from snapping back while they connect here. Back on the Mac connects them there again. Nothing changes until you tap.")
        }
    }

    // MARK: - The move in progress

    @ViewBuilder
    private var activeSection: some View {
        if let operation = model.operation {
            Section {
                VStack(alignment: .leading, spacing: 10) {
                    HStack(spacing: 12) {
                        ProgressView()
                        Text(model.statusText(operation))
                            .font(.subheadline)
                    }
                    linkLine
                    if case .move(let move) = operation, move.phase.canGiveUp {
                        HStack(spacing: 12) {
                            if move.phase == .hint {
                                Button {
                                    openSettings()
                                } label: {
                                    Label("Open Settings", systemImage: "gear")
                                }
                            }
                            Button("Give up", role: .destructive) {
                                model.giveUp()
                            }
                        }
                        .buttonStyle(.bordered)
                    }
                }
                .padding(.vertical, 4)
            } header: {
                Text("Moving")
            }
        }
    }

    @ViewBuilder
    private var linkLine: some View {
        switch model.headphoneLink {
        case .linking:
            Label("Linking over Bluetooth; iOS asks the headphones to connect.", systemImage: "antenna.radiowaves.left.and.right")
                .font(.footnote)
                .foregroundStyle(.secondary)
        case .linked:
            Label("Linked over Bluetooth.", systemImage: "antenna.radiowaves.left.and.right")
                .font(.footnote)
                .foregroundStyle(.secondary)
        case .failed(let message), .unavailable(let message):
            Label(message, systemImage: "exclamationmark.circle")
                .font(.footnote)
                .foregroundStyle(.orange)
        case .idle:
            EmptyView()
        }
    }

    // MARK: - The route

    private var routeSection: some View {
        Section {
            LabeledContent("Plays through") {
                Text(routeText)
                    .multilineTextAlignment(.trailing)
            }
        } header: {
            Text("This iPhone")
        } footer: {
            Text("A move ends as moved when the headphones show up here. If they do not come, connect them in Settings › Bluetooth: that counts too.")
        }
    }

    /// The system Settings app, at this app's page (Bluetooth is one level up).
    private func openSettings() {
        if let url = URL(string: UIApplication.openSettingsURLString) {
            UIApplication.shared.open(url)
        }
    }

    private var openSettingsButton: some View {
        Button {
            openSettings()
        } label: {
            Label("Open Settings", systemImage: "gear")
        }
    }

    private var routeText: String {
        let names = model.route.map(\.label)
        return names.isEmpty ? "Nothing yet" : names.joined(separator: ", ")
    }
}

/// One device of the Mac: its state there, the one action that state
/// allows (move it here, or back to the Mac), the Bluetooth link in a menu,
/// and how the last move ended.
private struct DeviceRow: View {
    @ObservedObject var model: HandoffModel
    let device: HandoffDevice
    let busy: Bool
    @Binding var linking: HandoffDevice?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                Image(systemName: device.kind.symbol)
                    .font(.title3)
                    .foregroundStyle(Brand.blue)
                    .frame(width: 30)
                VStack(alignment: .leading, spacing: 2) {
                    Text(device.name)
                    Text("\(device.kind.label) · \(device.connected ? "On the Mac" : "Not connected to the Mac")")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 8)
                if model.hasLink(device) {
                    Image(systemName: "antenna.radiowaves.left.and.right")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Linked over Bluetooth")
                }
                Menu {
                    Button {
                        linking = device
                        model.startLinking(device)
                    } label: {
                        Label(model.hasLink(device) ? "Link again over Bluetooth" : "Link over Bluetooth", systemImage: "antenna.radiowaves.left.and.right")
                    }
                    .disabled(busy)
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .font(.title3)
                }
                .accessibilityLabel("More for \(device.name)")
            }
            // One action: the one the device's place allows.
            Button {
                if device.connected {
                    model.move(device)
                } else {
                    model.takeBack(device)
                }
            } label: {
                Label(device.connected ? "Move to iPhone" : "Back on the Mac", systemImage: device.connected ? "iphone" : "laptopcomputer")
                    .lineLimit(1)
                    .minimumScaleFactor(0.7)
                    .frame(maxWidth: .infinity)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .disabled(busy)
            if let outcome = model.outcomes[device.id] {
                outcomeLine(outcome)
            }
        }
        .padding(.vertical, 4)
    }

    @ViewBuilder
    private func outcomeLine(_ outcome: HandoffOperation) -> some View {
        let over = outcome.isOver
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: over ? "checkmark.circle" : "clock")
                .font(.footnote)
                .foregroundStyle(over ? Color.secondary : Color.blue)
            Text(model.statusText(outcome))
                .font(.footnote)
                .foregroundStyle(over ? Color.secondary : Color.primary)
            Spacer()
            if over {
                Button {
                    model.dismissOutcome(device)
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(.tertiary)
                }
                .buttonStyle(.borderless)
                .accessibilityLabel("Dismiss")
            }
        }
    }
}

/// Types the six-digit code the Mac shows.
private struct PairingSheet: View {
    @ObservedObject var model: HandoffModel
    let peer: HandoffPeer
    @Environment(\.dismiss) private var dismiss
    @State private var code = ""
    @FocusState private var codeFocused: Bool

    /// The digits the user typed (spaces and dashes are decoration).
    private var digits: String {
        String(code.filter(\.isNumber))
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("123 456", text: $code)
                        .font(.title.monospaced())
                        .keyboardType(.numberPad)
                        .textContentType(.oneTimeCode)
                        .multilineTextAlignment(.center)
                        .focused($codeFocused)
                } header: {
                    Text("Pair with \(peer.name)")
                } footer: {
                    Text("The code is on the Mac, under Devices, after “Pair a Mac or iPhone”. It works once and for two minutes.")
                }
            }
            .navigationTitle("Pairing Code")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        dismiss()
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Pair") {
                        model.pair(peer, code: digits)
                        dismiss()
                    }
                    .disabled(digits.count != 6 || model.isPairing)
                }
            }
            .onAppear {
                codeFocused = true
            }
        }
    }
}

/// The one-time picker of the headphones' LE side (layer 2).
private struct HeadphoneLinkPicker: View {
    @ObservedObject var model: HandoffModel
    let device: HandoffDevice
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Text("Switch the headphones on and bring them close. Models that are connected to the Mac do not always show up here; the move works without the link, only slower.")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                switch model.headphoneLink {
                case .unavailable(let message):
                    Section {
                        Label(message, systemImage: "exclamationmark.circle")
                            .foregroundStyle(.orange)
                    }
                default:
                    Section("Found") {
                        ForEach(model.foundPeripherals) { peripheral in
                            Button {
                                model.chooseLink(peripheral)
                                dismiss()
                            } label: {
                                HStack(spacing: 12) {
                                    Image(systemName: "headphones")
                                        .foregroundStyle(Brand.blue)
                                    Text(peripheral.name)
                                        .foregroundStyle(.primary)
                                    Spacer()
                                    Text("\(peripheral.rssi) dBm")
                                        .font(.footnote)
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        if model.foundPeripherals.isEmpty {
                            Label("Looking for Bluetooth devices…", systemImage: "antenna.radiowaves.left.and.right")
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle("Link \(device.name)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") {
                        dismiss()
                    }
                }
            }
        }
    }
}
