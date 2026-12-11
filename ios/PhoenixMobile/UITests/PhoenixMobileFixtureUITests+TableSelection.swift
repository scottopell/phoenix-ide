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

    /// The items of the link menu showing now, top to bottom, read once it is shown. A
    /// context menu can take many seconds to finish appearing on a slow machine.
    private func linkMenuTitles(_ which: String) -> [String] {
        let titles = ["Open Link", "Add to Reading List", "Copy Link", "Share…", "Copy", "Look Up", "Translate"]
        XCTAssertTrue(app.buttons["Copy Link"].appears(within: 30), "the \(which) link's menu is showing")
        return titles.compactMap { title -> (String, CGFloat)? in
            let item = app.buttons[title]
            return item.exists ? (title, item.frame.minY) : nil
        }.sorted { $0.1 < $1.1 }.map(\.0)
    }

    /// Closes the link menu by one of its items, which closes it wherever it is drawn.
    private func closeLinkMenu(_ which: String) {
        app.buttons["Copy Link"].tap()
        XCTAssertTrue(app.buttons["Copy Link"].vanishes(within: 30), "the \(which) link's menu closed")
    }

    /// A link in a table cell has the menu a link in a paragraph has, item for item, as the
    /// system shows them on this machine.
    func testALinkInATableCellHasTheParagraphsLinkMenu() {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").appears(within: 10), "the markdown fixture is ready")
        let links = app.descendants(matching: .any).matching(NSPredicate(
            format: "(label == 'link' OR value == 'link') AND (elementType == %d OR elementType == %d)",
            XCUIElement.ElementType.link.rawValue, XCUIElement.ElementType.staticText.rawValue))
        let paragraph = links.element(boundBy: 0)
        XCTAssertTrue(paragraph.appears(within: 5), "the paragraph's link is shown")
        paragraph.press(forDuration: 1.2)
        let inParagraph = linkMenuTitles("paragraph")
        attachScreenshot(named: "link-menu-paragraph")
        closeLinkMenu("paragraph")

        let cell = links.element(boundBy: 1)
        for _ in 0..<6 where !(cell.exists && cell.isHittable) { app.swipeUp(velocity: .slow) }
        XCTAssertTrue(cell.isHittable, "the cell's link is on screen")
        cell.press(forDuration: 1.2)
        let inCell = linkMenuTitles("cell")
        attachScreenshot(named: "link-menu-cell")
        closeLinkMenu("cell")
        XCTAssertFalse(inParagraph.isEmpty, "the paragraph's menu has items")
        XCTAssertEqual(inCell, inParagraph, "the cell's link menu is the paragraph's, item for item")
    }
}
