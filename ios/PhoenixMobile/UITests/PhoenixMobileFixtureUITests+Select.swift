import XCTest

/// Selecting across the text blocks of an agent message with the system's handles
/// (REQ-IOS-010, REQ-IOS-025).
extension PhoenixMobileFixtureUITests {
    private func launchSelecting() {
        launchFixture(.notes, ["-fixture-notes-select"])
        XCTAssertTrue(element("fixture.ready.notes").appears(within: 10))
        // To the beginning of the reply.
        for _ in 0..<6 where !block("Rollout").isHittable { app.swipeDown() }
        XCTAssertTrue(block("Rollout").isHittable, "the reply's beginning is shown")
    }

    private func block(_ prefix: String) -> XCUIElement {
        app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH %@ OR label BEGINSWITH %@", prefix, prefix)).firstMatch
    }

    /// The first word of a block, a little inside it.
    private func beginning(_ block: XCUIElement) -> XCUICoordinate {
        block.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: 14, dy: 12))
    }

    private func dockText() -> String {
        element("noteDock").staticTexts.allElementsBoundByIndex.map(\.label).joined(separator: "\n")
    }

    /// Presses the heading, then drags its end handle.
    private func dragFromTheHeading(to end: @autoclosure () -> XCUICoordinate, hold: TimeInterval = 0.3) {
        let heading = block("Rollout")
        beginning(heading).press(forDuration: 0.8)
        XCTAssertTrue(app.menuItems["Copy"].appears(within: 5), "the edit menu is shown")
        attachScreenshot(named: "select-1-word")
        XCTAssertFalse(app.keyboards.firstMatch.exists, "selecting shows no keyboard")
        let word = heading.frame
        let handle = app.coordinate(withNormalizedOffset: .zero)
            .withOffset(CGVector(dx: word.minX + 78, dy: word.maxY + 2))
        handle.press(forDuration: 0.1, thenDragTo: end(), withVelocity: .slow, thenHoldForDuration: hold)
    }

    func testTheHandlesSelectAcrossBlocks() {
        launchSelecting()
        // The selection endpoint sits above the finger. Aim a block beyond the bullet
        // being checked, not at the line that can leave its last character unselected.
        let quote = block("Nobody deploys")
        dragFromTheHeading(to: quote.coordinate(withNormalizedOffset: CGVector(dx: 0.6, dy: 0.6)))
        attachScreenshot(named: "select-2-across")
        XCTAssertTrue(element("noteDock").appears(within: 5))
        XCTAssertTrue(dockText().contains("Drain the old hosts first"), dockText())
        XCTAssertTrue(app.menuItems["Copy"].appears(within: 5), "the menu comes back after the drag")
        XCTAssertTrue(app.menuItems["Add note"].exists)
    }

    private func transcriptBottom() -> XCUICoordinate {
        // Selecting brings up the dock. Measure the visible edge after it appears.
        let dock = element("noteDock")
        XCTAssertTrue(dock.appears(within: 5))
        return app.coordinate(withNormalizedOffset: .zero)
            .withOffset(CGVector(dx: app.frame.midX, dy: dock.frame.minY - 6))
    }

    /// A handle held at the edge brings the rest of the message into view.
    func testAHandleHeldAtTheEdgeScrolls() {
        launchSelecting()
        let transcript = element("conversation.transcript")
        let start = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
        // Set up the viewport without a selection. Step 8 must still be out of reach
        // so only the subsequent handle drag can bring it into view.
        start.press(forDuration: 0.05, thenDragTo: start.withOffset(CGVector(dx: 0, dy: -75)),
                    withVelocity: .slow, thenHoldForDuration: 0.3)
        XCTAssertTrue(block("Rollout").isHittable)
        let step = block("Step 8 waits")
        XCTAssertFalse(step.isHittable, "Step 8 starts offscreen")
        dragFromTheHeading(to: transcriptBottom(), hold: 2)
        attachScreenshot(named: "select-3-edge")
        XCTAssertTrue(step.isHittable, "the transcript scrolled")
        XCTAssertTrue(element("noteDock").exists)
    }

    /// Code and tables still scroll sideways, and the transcript up and down, with a
    /// selection in them.
    func testWideBlocksScrollWithASelection() {
        launchSelecting()
        let code = block("./dev.py prod")
        beginning(code).press(forDuration: 0.8)
        XCTAssertTrue(app.menuItems["Copy"].appears(within: 5))
        code.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: 280, dy: 8))
            .press(forDuration: 0.05, thenDragTo: code.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: 60, dy: 8)))
        attachScreenshot(named: "select-4-sideways")
        app.swipeUp(velocity: .slow)
        attachScreenshot(named: "select-5-scrolled")
        XCTAssertTrue(element("noteDock").exists, "the selection stays")
    }

    /// A link in a paragraph the transcript selects in keeps its own menu.
    func testALinkKeepsItsMenu() {
        launchSelecting()
        let link = app.descendants(matching: .any).matching(NSPredicate(
            format: "(label == 'the plan' OR value == 'the plan') AND (elementType == %d OR elementType == %d)",
            XCUIElement.ElementType.link.rawValue, XCUIElement.ElementType.staticText.rawValue)).firstMatch
        XCTAssertTrue(link.appears(within: 5))
        link.press(forDuration: 1.2)
        XCTAssertTrue(app.buttons["Copy Link"].appears(within: 10), "the link's menu is shown")
        attachScreenshot(named: "select-8-link")
        XCTAssertFalse(element("noteDock").appears(within: 1), "nothing is selected")
    }

    /// A press low on the screen selects its word and does not scroll, though the dock comes
    /// up under the finger; a triple tap selects the block.
    func testAPressNearTheEdgeSelectsItsWordAlone() {
        launchSelecting()
        pressTheLowestStep(staysInPlace: true)
        // At the transcript's end, which stays in view above the dock.
        app.swipeUp()
        app.swipeUp()
        pressTheLowestStep(staysInPlace: false)

        for _ in 0..<6 where !block("Rollout").isHittable { app.swipeDown() }
        block("Nobody deploys").tap(withNumberOfTaps: 3, numberOfTouches: 1)
        attachScreenshot(named: "select-10-triple")
        XCTAssertTrue(dockText().contains("Nobody deploys while the alarm is on."), dockText())
    }

    private func pressTheLowestStep(staysInPlace: Bool) {
        let bottom = element("conversation.transcript").frame.maxY
        let low = (1...12).map { block("Step \($0) waits") }.last { $0.exists && $0.frame.maxY < bottom - 12 && $0.isHittable }
        guard let low else { return XCTFail("a step is shown") }
        let before = low.frame.minY
        beginning(low).press(forDuration: 1.5)
        XCTAssertTrue(element("noteDock").appears(within: 5))
        attachScreenshot(named: "select-9-low")
        XCTAssertEqual(dockText(), "Note on: Step", "one word")
        if staysInPlace { XCTAssertEqual(low.frame.minY, before, accuracy: 2, "nothing scrolled") }
    }

    /// A tap elsewhere ends the selection, and closes the blank dock.
    func testATapEndsTheSelection() {
        launchSelecting()
        beginning(block("Ship the release")).press(forDuration: 0.8)
        XCTAssertTrue(element("noteDock").appears(within: 5))
        beginning(block("Nobody deploys")).tap()
        XCTAssertTrue(element("noteDock").vanishes(within: 5))
        attachScreenshot(named: "select-6-ended")
        beginning(block("Nobody deploys")).doubleTap()
        XCTAssertTrue(app.menuItems["Copy"].appears(within: 5), "a double tap selects a word")
        attachScreenshot(named: "select-7-double-tap")
    }
}
