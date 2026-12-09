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
    /// The copy is read back by pasting it into the composer: the runner reading the
    /// pasteboard itself would wait on the system's paste prompt.
    func testTextInACardCanStillBeCopied() throws {
        let output = try pressTerminalOutput()
        let copy = app.buttons["Copy"]
        XCTAssertTrue(copy.appears(within: 3), "the text's menu offers Copy")
        copy.tap()
        XCTAssertTrue(copy.vanishes(within: 3))
        let composer = element("conversation.composer")
        composer.tap()
        composer.doubleTap()
        let paste = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@ AND (elementType == %d OR elementType == %d)",
            "Paste", XCUIElement.ElementType.menuItem.rawValue, XCUIElement.ElementType.button.rawValue)).firstMatch
        XCTAssertTrue(paste.appears(within: 3), "the composer's edit menu offers Paste")
        paste.tap()
        let value = composer.value as? String ?? ""
        XCTAssertTrue(value.contains(output.label), "the pressed text is copied: \(value)")
    }
}
