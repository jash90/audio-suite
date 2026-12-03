import Foundation

/// Appends one JSON line per second of receiver telemetry to
/// `Documents/stats.jsonl` (reachable through the Files app) on a utility
/// queue — never the render or network path. The file is capped at 2 MB;
/// past the cap the oldest half of the lines is dropped. Encoding happens on
/// the caller; only the resulting `Data` crosses to the queue.
final class StatsJSONLWriter: @unchecked Sendable {
    let fileURL: URL
    private let maxBytes: Int
    /// All file access is confined to this queue.
    private let queue = DispatchQueue(label: "dev.jash90.MacAudioBridge.stats", qos: .utility)

    init(filename: String = "stats.jsonl", maxBytes: Int = 2 * 1024 * 1024) {
        let documents = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
        fileURL = documents.appendingPathComponent(filename)
        self.maxBytes = maxBytes
    }

    /// Appends one already-encoded JSON object (no trailing newline): the
    /// session's line (see `ReceiverModel.logStats`).
    func append(encodedLine data: Data) {
        queue.async { [weak self] in
            self?.write(data)
        }
    }

    // MARK: - Queue-confined implementation

    private func write(_ data: Data) {
        var line = data
        line.append(0x0A)
        do {
            let handle = try FileHandle(forWritingTo: fileURL)
            defer { try? handle.close() }
            try handle.seekToEnd()
            try handle.write(contentsOf: line)
        } catch {
            // No file yet (or it vanished): create it with this line.
            try? line.write(to: fileURL, options: .atomic)
        }
        trimIfNeeded()
    }

    /// Keeps the file bounded: past `maxBytes`, drop the oldest half of the
    /// lines and rewrite atomically.
    private func trimIfNeeded() {
        guard
            let attributes = try? FileManager.default.attributesOfItem(atPath: fileURL.path),
            let size = attributes[.size] as? Int,
            size > maxBytes
        else { return }
        guard let contents = try? String(contentsOf: fileURL, encoding: .utf8) else { return }
        var lines = contents.split(separator: "\n", omittingEmptySubsequences: true).map(String.init)
        let keptLines = max(lines.count / 2, 1)
        lines.removeFirst(lines.count - keptLines)
        try? lines.joined(separator: "\n").appending("\n")
            .write(to: fileURL, atomically: true, encoding: .utf8)
    }
}
