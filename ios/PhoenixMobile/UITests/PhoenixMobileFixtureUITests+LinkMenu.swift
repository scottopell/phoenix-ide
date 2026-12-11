import SafariServices
import XCTest

// Runs on a pull request when it changes: ios/PhoenixMobile/Sources/Views/Markdown/MarkdownLinkMenu.swift

/// A link in a table cell has `MarkdownLinkMenu`'s menu, which matches the menu the system
/// shows for a link in a paragraph's text view.
extension PhoenixMobileFixtureUITests {
    /// The links of the markdown fixture: the first paragraph's, then the table cell's.
    private var fixtureLinks: XCUIElementQuery {
        app.descendants(matching: .any).matching(NSPredicate(
            format: "(label == 'link' OR value == 'link') AND (elementType == %d OR elementType == %d)",
            XCUIElement.ElementType.link.rawValue, XCUIElement.ElementType.staticText.rawValue))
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

    private func pressTheCellsLink() {
        let cell = fixtureLinks.element(boundBy: 1)
        for _ in 0..<6 where !(cell.exists && cell.isHittable) { app.swipeUp(velocity: .slow) }
        XCTAssertTrue(cell.isHittable, "the cell's link is on screen")
        cell.press(forDuration: 1.2)
    }

    /// The menu a cell's link shows is `MarkdownLinkMenu`'s, as it states its items. It
    /// drives only this app's own context menu interaction.
    func testATableCellsLinkHasItsLinkMenu() throws {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").appears(within: 10), "the markdown fixture is ready")
        pressTheCellsLink()
        let url = try XCTUnwrap(URL(string: "https://x.y"), "the fixture cell's link")
        let expected = ["Open Link"] + (SSReadingList.supportsURL(url) ? ["Add to Reading List"] : []) + ["Copy Link", "Share…"]
        XCTAssertEqual(linkMenuTitles("cell"), expected, "MarkdownLinkMenu's items, in order")
        closeLinkMenu("cell")
    }

    /// Whether the system's menu for a paragraph's link still matches the cell's: a new
    /// system that adds or renames an item fails this. It reads the system's text view menu,
    /// whose timing on a hosted runner is slow, so it runs on main and on a pull request
    /// that changes this file or `MarkdownLinkMenu`'s.
    func testCaptureTheSystemsLinkMenuIsTheCellsLinkMenu() {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").appears(within: 10), "the markdown fixture is ready")
        let paragraph = fixtureLinks.element(boundBy: 0)
        XCTAssertTrue(paragraph.appears(within: 5), "the paragraph's link is shown")
        paragraph.press(forDuration: 1.2)
        let inParagraph = linkMenuTitles("paragraph")
        attachScreenshot(named: "link-menu-paragraph")
        closeLinkMenu("paragraph")

        pressTheCellsLink()
        let inCell = linkMenuTitles("cell")
        attachScreenshot(named: "link-menu-cell")
        closeLinkMenu("cell")
        XCTAssertFalse(inParagraph.isEmpty, "the paragraph's menu has items")
        XCTAssertEqual(inCell, inParagraph, "the cell's link menu is the system's, item for item")
    }
}
