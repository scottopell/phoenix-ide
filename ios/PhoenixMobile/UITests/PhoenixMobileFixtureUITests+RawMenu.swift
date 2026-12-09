import XCTest

extension PhoenixMobileFixtureUITests {
    private func pressTerminalOutput() throws -> XCUIElement {
        launchFixture(.terminal)
        XCTAssertTrue(element("fixture.ready.terminal").appears(within: 10))
        let output = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "error[E0425]")).firstMatch
        XCTAssertTrue(output.appears(within: 5), "a card's output")
        output.press(forDuration: 1.2)
        return output
    }

    /// A long press on a card of its own offers what the tool returned, as the generic card shows it.
    func testALongPressOnACardShowsItsRaw() throws {
        _ = try pressTerminalOutput()
        let show = app.buttons["Show raw"]
        XCTAssertTrue(show.appears(within: 3), "the card's menu offers Show raw")
        XCTAssertTrue(app.buttons["Copy raw"].exists, "and Copy raw")
        show.tap()
        let raw = element("tool.raw.text")
        XCTAssertTrue(raw.appears(within: 3), "the raw result is shown")
        XCTAssertTrue(raw.label.contains("\"command\""), "as the server sent it: \(raw.label.prefix(80))")
        attachScreenshot(named: "fixture-terminal-raw")
        element("tool.raw.done").tap()
        XCTAssertTrue(raw.vanishes(within: 3))
    }

    /// Text inside a card of its own can still be copied by a long press on it, as before.
    func testTextInACardCanStillBeCopied() throws {
        UIPasteboard.general.string = ""
        let output = try pressTerminalOutput()
        let copy = app.buttons["Copy"]
        XCTAssertTrue(copy.appears(within: 3), "the text's menu offers Copy")
        copy.tap()
        XCTAssertEqual(UIPasteboard.general.string, output.label, "the pressed text is copied")
    }
}
