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
        assertAboveTheComposer(last, "the tall fixture")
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
        assertAboveTheComposer(last, "the heavy conversation")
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

    /// The element's bottom is in the transcript and above the composer's top.
    private func assertAboveTheComposer(_ last: XCUIElement, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        let composer = element("conversation.composer")
        XCTAssertTrue(composer.exists, "\(what): the composer is shown", file: file, line: line)
        let bottom = last.frame.maxY
        XCTAssertLessThanOrEqual(bottom, composer.frame.minY + Self.frameTolerance,
                                 "\(what): the last message ends above the composer (\(last.frame), composer \(composer.frame))",
                                 file: file, line: line)
        XCTAssertGreaterThan(bottom, composer.frame.minY - 200,
                             "\(what): and just above it, not short of the end (\(last.frame), composer \(composer.frame))",
                             file: file, line: line)
    }
}
