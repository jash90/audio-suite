// The phone's diagnostic log file: line format and roll-over.

import Foundation
import Testing

@Suite struct DiagnosticLogFileTests {
    private func scratch() -> URL {
        FileManager.default.temporaryDirectory.appendingPathComponent("diag-\(UUID().uuidString)")
    }

    @Test func aLineHoldsTimeLevelCategoryAndText() {
        let line = DiagnosticLogFile.line(date: Date(timeIntervalSince1970: 1_796_563_648.125), level: "notice", category: "handoff", message: "moved\nback")
        #expect(line == "2026-12-06T13:27:28.125Z NOTICE [handoff] moved\n    back")
    }

    @Test func linesAreAppendedAndTheFileRollsOver() throws {
        let dir = scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let file = DiagnosticLogFile(directory: dir, maxBytes: 20)
        file.append(lines: ["one 456789", "two"])
        file.sync()
        #expect(try String(contentsOf: file.fileURL, encoding: .utf8) == "one 456789\ntwo\n")
        file.append(lines: ["three 6789"])
        file.sync()
        #expect(try String(contentsOf: file.fileURL, encoding: .utf8) == "three 6789\n")
        #expect(try String(contentsOf: file.olderURL, encoding: .utf8) == "one 456789\ntwo\n")
        file.append(lines: ["four 56789", "five"])
        file.sync()
        #expect(try String(contentsOf: file.olderURL, encoding: .utf8) == "three 6789\n")
        #expect(try String(contentsOf: file.fileURL, encoding: .utf8) == "four 56789\nfive\n")
    }
}
