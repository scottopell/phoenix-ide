import XCTest
@testable import PhoenixMobile

/// Task 42006: the message field grows to two fifths of the conversation screen, never
/// fewer than six lines, so a long message is read whole before it scrolls.
final class ComposerLinesTests: XCTestCase {
    func testTheFieldGrowsToTwoFifthsOfTheScreen() {
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 700, lineHeight: 22), 12)
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 2_000, lineHeight: 22), 36)
    }

    func testNeverFewerThanSixLines() {
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 300, lineHeight: 22), 6, "a short screen, as with the keyboard up")
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 700, lineHeight: 60), 6, "the largest text")
        XCTAssertEqual(ComposerInputRow.maxLines(availableHeight: 700, lineHeight: 0), 6)
    }
}
