import XCTest

extension PhoenixMobileFixtureUITests {
    /// A turn's chip opened, and the result card it shows opened too, scrolled out of view
    /// far enough that the turn's cell is used again, and scrolled back, are both still open
    /// (ADR-370): the chip by its turn's selection, the card by its own row state.
    func testAnOpenedCardIsStillOpenAfterScrollingAwayAndBack() throws {
        app.launchArguments = [
            "-ui-testing-reset", "-seed-heavy-cache", "-seed-heavy-count", "484",
            "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
        ]
        app.launch()
        let row = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Seeded heavy conversation")).firstMatch
        XCTAssertTrue(row.appears(within: 20))
        row.tap()
        pause(1.5)
        let chips = app.buttons.matching(identifier: "transcript.bashChip")
        attachScreenshot(named: "row-state-open")
        let high0 = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.3))
        let low0 = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.6))
        for _ in 0..<8 where !chips.allElementsBoundByIndex.contains(where: \.isHittable) {
            high0.press(forDuration: 0.05, thenDragTo: low0, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.3)
        }
        let chip = try XCTUnwrap(chips.allElementsBoundByIndex.last { $0.isHittable }, "a bash chip in view")
        let chipLabel = chip.label
        chip.tap()
        pause(0.5)
        let openedChip = chips.matching(NSPredicate(format: "label == %@", chipLabel)).firstMatch
        XCTAssertEqual(openedChip.value as? String, "Opened")
        // The opened call shows its result as a card, opened in turn.
        let cards = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "tool result"))
        for _ in 0..<4 where !cards.allElementsBoundByIndex.contains(where: \.isHittable) {
            low0.press(forDuration: 0.05, thenDragTo: high0, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.3)
        }
        let card = try XCTUnwrap(cards.allElementsBoundByIndex.first { $0.isHittable }, "the opened call's result card")
        let label = card.label
        card.tap()
        pause(0.5)
        let opened = cards.matching(NSPredicate(format: "label == %@", label)).firstMatch
        XCTAssertEqual(opened.value as? String, "Expanded")
        attachScreenshot(named: "row-state-opened")

        let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.3))
        let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.75))
        for _ in 0..<12 { high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0.1) }
        pause(0.5)
        XCTAssertFalse(opened.exists && opened.isHittable, "scrolled away from it")
        for _ in 0..<30 where !(opened.exists && opened.isHittable) {
            low.press(forDuration: 0.05, thenDragTo: high, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.3)
        }
        XCTAssertTrue(opened.exists, "back at the card")
        attachScreenshot(named: "row-state-back")
        print("row state after scrolling back: \(opened.value as? String ?? "-")")
        XCTAssertEqual(opened.value as? String, "Expanded", "still open after its cell was used again")
        XCTAssertEqual(openedChip.value as? String, "Opened", "and its chip still open")
    }
}
