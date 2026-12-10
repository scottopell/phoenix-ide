import XCTest

/// Transcript row views keep no view state of their own: what a reader opens is kept by
/// the transcript (`TranscriptRowState`), so a row drawn again in another cell shows it
/// (ADR-370). Rows are moved there family by family; this count only goes down, and a
/// cell may share its hosting controller between rows only when it reaches zero.
final class TranscriptRowStateRatchetTests: XCTestCase {
    /// The files of the views a transcript row is drawn with.
    static let rowViewFiles = [
        "MessageViews.swift", "ToolViews.swift", "TerminalViews.swift", "SubAgentViews.swift",
        "PatchViews.swift", "ReadFileViews.swift", "ImageResultViews.swift", "AttachmentViews.swift",
        "ToolCopy.swift", "MachineInputViews.swift", "Markdown/MarkdownTableView.swift",
        "Markdown/MarkdownStream.swift", "Markdown/MarkdownBounds.swift", "Markdown/MarkdownView.swift",
    ]

    /// The count today. Lower it when a family moves to `TranscriptRowState`.
    static let allowed = 11

    func testRowViewsKeepNoMoreViewStateThanBefore() throws {
        let views = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("Sources/Views")
        var count = 0
        var found: [String] = []
        for file in Self.rowViewFiles {
            let text = try String(contentsOf: views.appendingPathComponent(file), encoding: .utf8)
            for (i, line) in text.components(separatedBy: "\n").enumerated()
            where line.trimmingCharacters(in: .whitespaces).hasPrefix("@State ") {
                count += 1
                found.append("\(file):\(i + 1)")
            }
        }
        XCTAssertLessThanOrEqual(count, Self.allowed, "view state in transcript rows: \(found)")
        if count < Self.allowed { print("transcript row @State is down to \(count): lower `allowed`") }
    }
}
