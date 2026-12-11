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
        XCTAssertTrue(app.menuItems["Look Up"].appears(within: 3), "the system's own items too")
        addNoteQuotes("ready")
    }

    func testAPressThatMovesInATableCellSelectsWordByWord() {
        let cell = launchWordsTable()
        onFirstLine(cell, 0.04).press(
            forDuration: 0.8, thenDragTo: onFirstLine(cell, 0.3), withVelocity: 60, thenHoldForDuration: 0.3)
        attachScreenshot(named: "table-select-press-drag")
        addNoteQuotes("ready after")
    }

    func testAHandleDraggedPastTheCellStaysInIt() {
        let cell = launchWordsTable()
        // "migration", in the middle of the first line.
        onFirstLine(cell, 0.7).press(forDuration: 0.8)
        XCTAssertTrue(app.menuItems["Add note"].appears(within: 3))
        // Its start handle, dragged far left, into the column before.
        onFirstLine(cell, 0.535).press(
            forDuration: 0.1,
            thenDragTo: app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: 20, dy: cell.frame.minY + 10)))
        attachScreenshot(named: "table-select-handle")
        addNoteQuotes("ready after the migration")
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

    /// The items of the menu showing now, top to bottom, among a link menu's.
    private func linkMenuTitles() -> [String] {
        let titles = ["Open Link", "Add to Reading List", "Copy Link", "Share…", "Copy", "Look Up", "Translate"]
        XCTAssertTrue(app.buttons["Copy Link"].appears(within: 5), "a link menu is showing")
        return titles.compactMap { title -> (String, CGFloat)? in
            let item = app.buttons[title]
            return item.exists ? (title, item.frame.minY) : nil
        }.sorted { $0.1 < $1.1 }.map(\.0)
    }

    /// A link in a table cell has the menu a link in a paragraph has, item for item.
    func testALinkInATableCellHasTheParagraphsLinkMenu() {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").appears(within: 10))
        let links = app.descendants(matching: .any).matching(NSPredicate(
            format: "(label == 'link' OR value == 'link') AND (elementType == %d OR elementType == %d)",
            XCUIElement.ElementType.link.rawValue, XCUIElement.ElementType.staticText.rawValue))
        let paragraph = links.element(boundBy: 0)
        XCTAssertTrue(paragraph.appears(within: 5))
        paragraph.press(forDuration: 1.2)
        let inParagraph = linkMenuTitles()
        attachScreenshot(named: "link-menu-paragraph")
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.05)).tap()
        XCTAssertTrue(app.buttons["Copy Link"].vanishes(within: 5))

        let cell = links.element(boundBy: 1)
        for _ in 0..<6 where !(cell.exists && cell.isHittable) { app.swipeUp(velocity: .slow) }
        cell.press(forDuration: 1.2)
        let inCell = linkMenuTitles()
        attachScreenshot(named: "link-menu-cell")
        XCTAssertEqual(inCell, inParagraph)
        XCTAssertEqual(inParagraph, ["Open Link", "Add to Reading List", "Copy Link", "Share…"])
    }
}
