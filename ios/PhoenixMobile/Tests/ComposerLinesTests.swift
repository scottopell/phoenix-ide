import XCTest
@testable import PhoenixMobile

/// Task 42006: the message field grows to two fifths of the height it shares with the
/// transcript, six lines where there is room, and leaves the transcript 120 pt.
final class ComposerLinesTests: XCTestCase {
    func testTheFieldGrowsToTwoFifthsOfTheScreen() {
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 700, lineHeight: 22), 12)
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 2_000, lineHeight: 22), 36)
    }

    func testSixLinesWhereThereIsRoom() {
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 300, lineHeight: 22), 6, "a short screen, as with the keyboard up")
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 700, lineHeight: 60), 6, "the largest text")
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 700, lineHeight: 0), 6)
    }

    /// The transcript keeps 120 pt: on a small screen with the keyboard up and other
    /// drafts above the composer, the field gives way, down to one line.
    func testTheTranscriptKeepsItsFloor() {
        // An iPhone SE with the keyboard up, less another draft's block: 205 pt shared.
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 205, lineHeight: 22), 2)
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 150, lineHeight: 22), 1, "never fewer than one")
        for height in stride(from: 180 as CGFloat, through: 900, by: 20) {
            let lines = ComposerInputRow.maxLines(availableHeight: height, lineHeight: 22)
            XCTAssertGreaterThanOrEqual(height - CGFloat(lines) * 22 - ComposerInputRow.fieldChrome,
                                        ComposerInputRow.transcriptFloor, "at \(height)")
        }
    }
}
