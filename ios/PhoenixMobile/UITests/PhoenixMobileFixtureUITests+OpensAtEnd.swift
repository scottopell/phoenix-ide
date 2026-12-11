import XCTest

extension PhoenixMobileFixtureUITests {
    /// Task 26007: a transcript whose last rows are taller than the shipped cards opens at
    /// its end, with its last message above the composer.
    func testTallLastRowsOpenAtTheEnd() throws {
        launchFixture(.patch, ["-fixture-patch-tall"])
        XCTAssertTrue(element("fixture.ready.patch").appears(within: 10))
        let last = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@", "End of the tall reply.")).firstMatch
        XCTAssertTrue(last.appears(within: 10), "the last message is drawn")
        pause(1)
        attachScreenshot(named: "opens-at-end-tall")
        assertAtTheEnd(last, composer: "fixture.composer", "the tall fixture")
    }

    /// Task 26007: the seeded 484-message conversation, opened from the cache, shows its
    /// last message above the composer, with the view at the end of its content.
    func testTheHeavyConversationOpensAtTheEnd() throws {
        app.launchArguments = [
            "-ui-testing-reset", "-seed-heavy-cache", "-seed-heavy-count", "484", "-transcript-cell-count",
            "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
        ]
        app.launch()
        let row = app.buttons["conversationList.row.seeded-heavy"]
        XCTAssertTrue(row.appears(within: 20), "the cached conversation is listed")
        row.tap()
        let last = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@", "tool result 232")).firstMatch
        XCTAssertTrue(last.appears(within: 20), "the last message is drawn")
        pause(1.5)
        attachScreenshot(named: "opens-at-end-heavy")
        assertAtTheEnd(last, composer: "conversation.composer", "the heavy conversation")
        XCTAssertFalse(app.buttons["transcript.newMessages"].exists, "nothing is offered below")
        let state = element("debug.transcriptState").value as? String ?? ""
        let parts = state.split(separator: " ")
        func number(after word: String) -> Double? {
            parts.firstIndex(of: Substring(word)).flatMap { parts.indices.contains($0 + 1) ? Double(parts[$0 + 1]) : nil }
        }
        let offset = try XCTUnwrap(number(after: "offset"), state)
        let content = try XCTUnwrap(number(after: "content"), state)
        let bounds = try XCTUnwrap(parts.firstIndex(of: "bounds").flatMap { parts.indices.contains($0 + 1) ? parts[$0 + 1] : nil }, state)
        let height = try XCTUnwrap(bounds.split(separator: "x").last.flatMap { Double($0) }, state)
        let insetBottom = try XCTUnwrap(parts.firstIndex(of: "inset").flatMap { parts.indices.contains($0 + 1) ? parts[$0 + 1] : nil }
            .flatMap { $0.split(separator: "/").last }.flatMap { Double($0) }, state)
        XCTAssertEqual(offset, content + insetBottom - height, accuracy: 1, "at the end of its content: \(state)")
    }

    /// The element ends in the transcript's last 200 pt, and above the composer.
    private func assertAtTheEnd(
        _ last: XCUIElement, composer id: String, _ what: String, file: StaticString = #filePath, line: UInt = #line
    ) {
        let composer = element(id)
        XCTAssertTrue(composer.exists, "\(what): the composer is shown", file: file, line: line)
        XCTAssertTrue(transcriptView.exists, "\(what): the transcript is shown", file: file, line: line)
        let bottom = last.frame.maxY, edge = transcriptView.frame.maxY
        let frames = "last \(last.frame), transcript \(transcriptView.frame), composer \(composer.frame)"
        XCTAssertLessThanOrEqual(bottom, edge + Self.frameTolerance, "\(what): the last message ends in view: \(frames)",
                                 file: file, line: line)
        XCTAssertGreaterThan(bottom, edge - 200, "\(what): at the end, not short of it: \(frames)", file: file, line: line)
        XCTAssertLessThanOrEqual(bottom, composer.frame.minY + Self.frameTolerance,
                                 "\(what): above the composer: \(frames)", file: file, line: line)
    }
}
