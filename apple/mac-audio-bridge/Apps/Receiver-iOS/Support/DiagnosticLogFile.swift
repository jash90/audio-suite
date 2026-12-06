import Foundation

/// The phone's diagnostic log on disk: `Documents/diagnostics/ios.log`,
/// one line per record, rolled over to `ios.log.1` past `maxBytes` (so at
/// most twice that is kept). Writes happen on a utility queue.
final class DiagnosticLogFile: @unchecked Sendable {
    let fileURL: URL
    private let maxBytes: Int
    /// All file access is confined to this queue.
    private let queue = DispatchQueue(label: "dev.jash90.MacAudioBridge.diagnostics", qos: .utility)

    init(directory: URL, filename: String = "ios.log", maxBytes: Int = 5 * 1024 * 1024) {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        fileURL = directory.appendingPathComponent(filename)
        self.maxBytes = maxBytes
    }

    /// The rolled-over file.
    var olderURL: URL { fileURL.appendingPathExtension("1") }

    func append(lines: [String]) {
        guard !lines.isEmpty else { return }
        queue.async { [weak self] in
            self?.write(lines)
        }
    }

    /// Returns once every earlier `append` is on disk.
    func sync() {
        queue.sync {}
    }

    /// `2026-12-06T13:27:28.123Z NOTICE [handoff] text`, in UTC like the
    /// Mac's log.
    static func line(date: Date, level: String, category: String, message: String) -> String {
        let text = message.replacingOccurrences(of: "\n", with: "\n    ")
        return "\(timestamp(date)) \(level.uppercased()) [\(category)] \(text)"
    }

    static func timestamp(_ date: Date) -> String {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter.string(from: date)
    }

    // MARK: - Queue-confined implementation

    private func write(_ lines: [String]) {
        let data = Data((lines.joined(separator: "\n") + "\n").utf8)
        let size = (try? FileManager.default.attributesOfItem(atPath: fileURL.path)[.size] as? Int) ?? 0
        if size > 0, size + data.count > maxBytes {
            try? FileManager.default.removeItem(at: olderURL)
            try? FileManager.default.moveItem(at: fileURL, to: olderURL)
        }
        do {
            let handle = try FileHandle(forWritingTo: fileURL)
            defer { try? handle.close() }
            try handle.seekToEnd()
            try handle.write(contentsOf: data)
        } catch {
            // No file yet (or it was rolled over): start it with these lines.
            try? data.write(to: fileURL, options: .atomic)
        }
    }
}
