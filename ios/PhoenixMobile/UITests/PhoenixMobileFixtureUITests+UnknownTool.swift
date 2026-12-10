import XCTest

extension PhoenixMobileFixtureUITests {
    /// Tools without a card, from the end of the transcript up to its top: one launch,
    /// each place captured in light and in dark, and the long result opened.
    func testUnknownToolsCaptureEachAppearance() throws {
        launchFixtureWithAppearanceControl(.unknownTool)
        XCTAssertTrue(element("fixture.ready.unknown-tool").appears(within: 10))
        pause(1)
        let mcp = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "MCP tool create_issue from github")).firstMatch
        let newer = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "summarize_workspace, not specially rendered")).firstMatch
        let known = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "search, not specially rendered")).firstMatch
        var seenMCP = mcp.exists, seenNewer = newer.exists, seenKnownBadge = known.exists
        attachScreenshotInEachAppearance(named: "fixture-unknown-tool")
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.45))
        for step in 1...5 {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .fast, thenHoldForDuration: 0)
            pause(0.6)
            seenMCP = seenMCP || mcp.exists
            seenNewer = seenNewer || newer.exists
            seenKnownBadge = seenKnownBadge || known.exists
            attachScreenshotInEachAppearance(named: "fixture-unknown-tool-up\(step)")
        }
        XCTAssertTrue(seenMCP, "an MCP tool is badged with its server")
        XCTAssertTrue(seenNewer, "a newer tool is badged as not specially rendered")
        XCTAssertFalse(seenKnownBadge, "a known tool without a card of its own is not badged")

        // The very long result opens to its first part, says how long it is, and copies whole.
        let longResult = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "row 1: ")).firstMatch
        let down = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.42))
        let up = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        for _ in 0..<16 where !(longResult.exists && longResult.isHittable) {
            down.press(forDuration: 0.05, thenDragTo: up, withVelocity: .slow, thenHoldForDuration: 0.3)
            pause(0.4)
        }
        XCTAssertTrue(longResult.isHittable, "the long result's card")
        longResult.tap()
        let cut = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "Showing the first")).firstMatch
        for _ in 0..<8 where !(cut.exists && cut.isHittable) {
            down.press(forDuration: 0.05, thenDragTo: up, withVelocity: .slow, thenHoldForDuration: 0.3)
            pause(0.4)
        }
        XCTAssertTrue(cut.exists, "the long result says it is cut")
        attachScreenshotInEachAppearance(named: "fixture-unknown-tool-long")
    }
}
