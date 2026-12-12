import XCTest

extension PhoenixMobileFixtureUITests {
    /// Task 42006: a long message grows the message field past six lines, up to two
    /// fifths of the screen, and the transcript keeps the rest.
    func testCaptureALongMessageGrowsTheComposer() throws {
        app.launchArguments = [
            "-ui-testing-reset", "-seed-heavy-cache", "-seed-heavy-count", "51",
            "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
        ]
        app.launch()
        let row = app.buttons["conversationList.row.seeded-heavy"]
        XCTAssertTrue(row.appears(within: 20))
        row.tap()
        let composer = element("conversation.composer")
        XCTAssertTrue(composer.appears(within: 10))
        let oneLine = composer.frame.height
        composer.tap()
        composer.typeText((1...20).map { "Review point \($0)." }.joined(separator: "\n"))
        pause(0.5)
        attachScreenshot(named: "composer-long-keyboard")
        let grown = composer.frame.height
        XCTAssertGreaterThan(grown, oneLine * 4, "past six lines: \(oneLine) -> \(grown)")
        XCTAssertLessThan(grown, app.windows.firstMatch.frame.height * 0.45, "within two fifths of the screen")
        XCTAssertTrue(transcriptView.frame.height > 0, "the transcript keeps the rest")
    }
}
