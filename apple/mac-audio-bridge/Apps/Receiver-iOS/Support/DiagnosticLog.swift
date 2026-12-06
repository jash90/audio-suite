import Foundation
import OSLog
import SuiteCore
import UIKit

/// "Detailed logs" in Settings and "Export logs".
///
/// The app logs with `Logger` (subsystem `dev.jash90.MacAudioBridge`); the
/// Rust engine's records come in through `RustLogBridge`. While detailed
/// logs are on, this process's records are copied from the system log
/// (`OSLogStore`) to `DiagnosticLogFile` every 30 seconds and when the app
/// goes to the background, so they outlive the process. An export also
/// copies what this run logged so far, with or without the switch.
@MainActor
final class DiagnosticLog: ObservableObject {
    static let shared = DiagnosticLog()
    static let enabledKey = "diagnosticLogs"
    nonisolated static let subsystem = "dev.jash90.MacAudioBridge"

    @Published private(set) var enabled: Bool
    let file: DiagnosticLogFile
    private var timer: Timer?
    private var collectedUntil = Date.distantPast
    private var started = false

    private init() {
        enabled = UserDefaults.standard.bool(forKey: Self.enabledKey)
        let documents = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        file = DiagnosticLogFile(directory: documents.appendingPathComponent("diagnostics"))
    }

    /// At launch, before the engine starts.
    func start() {
        guard !started else { return }
        started = true
        installLogSink(sink: RustLogBridge(), verbose: enabled)
        if enabled {
            schedule()
        }
    }

    func setEnabled(_ on: Bool) {
        enabled = on
        UserDefaults.standard.set(on, forKey: Self.enabledKey)
        setLogVerbose(verbose: on)
        Logger(subsystem: Self.subsystem, category: "diagnostics").notice("detailed logs turned \(on ? "on" : "off", privacy: .public)")
        if on {
            schedule()
        } else {
            timer?.invalidate()
            timer = nil
        }
        Task { await collect() }
    }

    /// The app went to the background: keep what it logged.
    func appWentToBackground() {
        guard enabled else { return }
        Task { await collect() }
    }

    private func schedule() {
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { _ in
            Task { @MainActor in await DiagnosticLog.shared.collect() }
        }
    }

    /// Copies the records logged since the last copy to the file.
    func collect() async {
        let since = collectedUntil
        let records = await Task.detached(priority: .utility) { Self.read(since: since) }.value
        if let last = records.last?.date {
            collectedUntil = last
        }
        file.append(lines: records.map(\.line))
    }

    nonisolated private static func read(since: Date) -> [(date: Date, line: String)] {
        guard let store = try? OSLogStore(scope: .currentProcessIdentifier) else { return [] }
        let position = store.position(date: since == .distantPast ? Date(timeIntervalSinceNow: -24 * 3600) : since)
        let predicate = NSPredicate(format: "subsystem == %@", subsystem)
        guard let entries = try? store.getEntries(at: position, matching: predicate) else { return [] }
        return entries.compactMap { $0 as? OSLogEntryLog }
            .filter { $0.date > since }
            .map { entry in
                (entry.date, DiagnosticLogFile.line(date: entry.date, level: levelName(entry.level), category: entry.category, message: entry.composedMessage))
            }
    }

    nonisolated private static func levelName(_ level: OSLogEntryLog.Level) -> String {
        switch level {
        case .debug: "debug"
        case .info: "info"
        case .notice: "notice"
        case .error: "error"
        case .fault: "fault"
        default: "log"
        }
    }

    /// A ZIP of the log files, the stats log and the versions, for the
    /// share sheet.
    func exportArchive(statsFile: URL) async throws -> URL {
        await collect()
        let file = self.file
        let info = Self.info(enabled: enabled)
        return try await Task.detached(priority: .userInitiated) {
            file.sync()
            let formatter = DateFormatter()
            formatter.locale = Locale(identifier: "en_US_POSIX")
            formatter.dateFormat = "yyyy-MM-dd HH.mm"
            let name = "Audio Suite iPhone logs \(formatter.string(from: Date()))"
            let manager = FileManager.default
            let scratch = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            let folder = scratch.appendingPathComponent(name)
            try manager.createDirectory(at: folder, withIntermediateDirectories: true)
            for url in [file.olderURL, file.fileURL, statsFile] where manager.fileExists(atPath: url.path) {
                try manager.copyItem(at: url, to: folder.appendingPathComponent(url.lastPathComponent))
            }
            try info.write(to: folder.appendingPathComponent("info.txt"), atomically: true, encoding: .utf8)
            return try Self.zip(folder, into: scratch.appendingPathComponent("\(name).zip"))
        }.value
    }

    nonisolated private static func zip(_ folder: URL, into destination: URL) throws -> URL {
        // A coordinated read "for uploading" hands out a ZIP of a folder.
        var coordinationError: NSError?
        var copyError: Error?
        NSFileCoordinator().coordinate(readingItemAt: folder, options: .forUploading, error: &coordinationError) { zipped in
            do {
                try FileManager.default.copyItem(at: zipped, to: destination)
            } catch {
                copyError = error
            }
        }
        if let error = coordinationError ?? copyError {
            throw error
        }
        return destination
    }

    private static func info(enabled: Bool) -> String {
        let bundle = Bundle.main.infoDictionary
        let version = bundle?["CFBundleShortVersionString"] as? String ?? "—"
        let build = bundle?["CFBundleVersion"] as? String ?? "—"
        let device = UIDevice.current
        var system = utsname()
        uname(&system)
        let model = withUnsafeBytes(of: &system.machine) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
        return """
            Exported: \(DiagnosticLogFile.timestamp(Date()))
            App: Mac Audio Bridge \(version) (\(build))
            \(device.systemName): \(device.systemVersion)
            Model: \(model)
            Detailed logs: \(enabled ? "on" : "off")

            """
    }
}

/// The Rust engine's records into the app's `Logger`, category `rust`.
/// Info and debug go one level up (notice, info): the system keeps debug
/// records only while someone streams them.
final class RustLogBridge: LogSink, @unchecked Sendable {
    private let logger = Logger(subsystem: DiagnosticLog.subsystem, category: "rust")

    func onRecord(level: LogLevel, target: String, message: String) {
        switch level {
        case .error: logger.error("\(target, privacy: .public): \(message, privacy: .public)")
        case .warn: logger.warning("\(target, privacy: .public): \(message, privacy: .public)")
        case .info: logger.notice("\(target, privacy: .public): \(message, privacy: .public)")
        case .debug: logger.info("\(target, privacy: .public): \(message, privacy: .public)")
        }
    }
}
