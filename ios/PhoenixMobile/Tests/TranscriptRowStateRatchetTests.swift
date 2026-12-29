import XCTest

/// Transcript row views keep no view state of their own (ADR-370). What a reader opens is
/// kept by the transcript (`RowOpen`, `TranscriptRowState`), so a row drawn again in another
/// cell shows it; state that holds only while a view draws one row is `RowLocal`, which a
/// view drawn again for another row does not carry. A cell may share its hosting controller
/// between rows only while this count is zero.
final class TranscriptRowStateRatchetTests: XCTestCase {
    /// The files under `Sources/Views` that draw screens, sheets or the transcript's frame,
    /// not rows. Every other view file is taken to draw rows, so a new one is counted.
    static let screenFiles: Set<String> = [
        "AnnotationSheet.swift", "ComposerView.swift", "ConversationListState.swift",
        "ConversationListView.swift", "ConversationView.swift", "DocumentSheetView.swift",
        "NewConversationView.swift",
        "NoteDock.swift", "QuestionCard.swift", "RootView.swift", "SettingsView.swift",
        "SetupView.swift", "StateDetail.swift", "StateViews.swift", "ThirdPartyNoticesView.swift",
        "Transcript/TranscriptRowState.swift", "Transcript/TranscriptScroll.swift",
        "Transcript/CollectionTranscript.swift",
        "OtherDraftViews.swift", // drawn above the composer and in History, never in a transcript cell
    ]

    static let allowed = 0

    func testRowViewsKeepNoViewState() throws {
        let views = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("Sources/Views")
        let files = try XCTUnwrap(FileManager.default.enumerator(atPath: views.path))
            .compactMap { $0 as? String }
            .filter { $0.hasSuffix(".swift") && !Self.screenFiles.contains($0) }
        XCTAssertTrue(files.contains("MessageViews.swift") && files.contains("Markdown/MarkdownView.swift"),
                      "the row view files are found: \(files)")
        var found: [String] = []
        for file in files.sorted() {
            let text = try String(contentsOf: views.appendingPathComponent(file), encoding: .utf8)
            for (i, line) in text.components(separatedBy: "\n").enumerated()
            where line.trimmingCharacters(in: .whitespaces).hasPrefix("@State ") {
                found.append("\(file):\(i + 1)")
            }
        }
        XCTAssertEqual(found.count, Self.allowed, "view state in transcript rows: \(found)")
    }
}
