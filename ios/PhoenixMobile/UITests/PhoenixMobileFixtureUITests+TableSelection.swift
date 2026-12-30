import XCTest

/// A table's cells are drawn without text views and select as a text view's text does:
/// a press selects the word under it, a handle moves within the cell, and a press that
/// moves selects word by word. Each selection is checked by the note it starts.
extension PhoenixMobileFixtureUITests {
    private func launchWordsTable() -> XCUIElement {
        launchFixture(.notes, ["-fixture-notes-table-words"])
        XCTAssertTrue(element("fixture.ready.notes").appears(within: 10))
        let cell = app.descendants(matching: .any).matching(
            NSPredicate(format: "value == 'ready after the migration has run on staging'")).firstMatch
        XCTAssertTrue(cell.appears(within: 5))
        return cell
    }

    /// The point `fraction` of the way across the first line of `cell`'s text.
    private func onFirstLine(_ cell: XCUIElement, _ fraction: CGFloat) -> XCUICoordinate {
        let frame = cell.frame
        return app.coordinate(withNormalizedOffset: .zero)
            .withOffset(CGVector(dx: frame.minX + frame.width * fraction, dy: frame.minY + 10))
    }

    private func addNoteQuotes(_ quotation: String) {
        let add = app.menuItems["Add note"]
        XCTAssertTrue(add.appears(within: 3), "the edit menu offers Add note")
        XCTAssertTrue(app.menuItems["Copy"].exists, "and Copy")
        add.tap()
        XCTAssertTrue(element("noteDock").appears(within: 5))
        XCTAssertTrue(app.staticTexts["Note on: \(quotation)"].appears(within: 3), "the note is on \(quotation)")
    }

    func testAPressInATableCellSelectsTheWordUnderIt() {
        let cell = launchWordsTable()
        // "ready" begins the cell.
        onFirstLine(cell, 0.04).press(forDuration: 0.8)
        attachScreenshot(named: "table-select-press")
        addNoteQuotes("ready")
    }

    func testTheMenuHasTheSystemsItems() {
        let cell = launchWordsTable()
        onFirstLine(cell, 0.04).press(forDuration: 0.8)
        XCTAssertTrue(app.menuItems["Copy"].appears(within: 3))
        // The rest of the menu.
        app.buttons["Forward"].tap()
        for item in ["Look Up", "Translate", "Share…"] {
            XCTAssertTrue(app.buttons[item].appears(within: 3), item)
        }
    }

    func testAPressThatMovesInATableCellSelectsWordByWord() {
        let cell = launchWordsTable()
        onFirstLine(cell, 0.04).press(
            forDuration: 0.8, thenDragTo: onFirstLine(cell, 0.3), withVelocity: 60, thenHoldForDuration: 0.3)
        attachScreenshot(named: "table-select-press-drag")
        addNoteQuotes("ready after")
    }

    func testAHandleDraggedPastTheCellSelectsInTheNext() {
        let cell = launchWordsTable()
        // "migration", in the middle of the first line.
        onFirstLine(cell, 0.7).press(forDuration: 0.8)
        XCTAssertTrue(app.menuItems["Add note"].appears(within: 3))
        // Its start handle, dragged far left, into the column before.
        let previous = app.descendants(matching: .any).matching(
            NSPredicate(format: "value == 'Host 1 in the west region'")).firstMatch
        XCTAssertTrue(previous.appears(within: 3))
        let beforeFirstCharacter = app.coordinate(withNormalizedOffset: .zero)
            .withOffset(CGVector(dx: max(1, previous.frame.minX - 12), dy: cell.frame.minY + 10))
        onFirstLine(cell, 0.535).press(
            forDuration: 0.1, thenDragTo: beforeFirstCharacter, withVelocity: .slow, thenHoldForDuration: 0.3)
        attachScreenshot(named: "table-select-handle")
        addNoteQuotes("Host 1 in the west region\tready after the migration")
    }

    /// A drag that begins on a cell scrolls the transcript, and resting at its end
    /// selects nothing.
    func testADragThatScrollsAndRestsOnATableSelectsNothing() {
        let cell = launchWordsTable()
        onFirstLine(cell, 0.3).press(
            forDuration: 0.05, thenDragTo: onFirstLine(cell, 0.3).withOffset(CGVector(dx: 0, dy: -120)),
            withVelocity: 300, thenHoldForDuration: 1.2)
        XCTAssertFalse(app.menuItems["Add note"].appears(within: 1.5), "no selection began")
        attachScreenshot(named: "table-drag-rests")
    }
}
