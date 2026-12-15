import XCTest

extension PhoenixMobileFixtureUITests {
    /// The states that end a conversation or its continuation, each in each appearance.
    func testEndStatesCaptureEachAppearance() throws {
        let cards: [(String, String?)] = [
            ("creationCancelled", "state.needsAction"), ("completed", nil),
            ("failed", "state.error"), ("continuationFailed", "state.continuationFailed"),
        ]
        for (card, shown) in cards {
            for (name, dark) in [("light", false), ("dark", true)] {
                app.terminate()
                launchFixture(.boundedCard, ["-fixture-card", card], dark: dark)
                XCTAssertTrue(element("fixture.cardHeights").appears(within: 10))
                if let shown {
                    XCTAssertTrue(element(shown).appears(within: 10), card)
                } else {
                    pause(1)
                    XCTAssertFalse(element("state.needsAction").exists, card)
                    XCTAssertFalse(element("state.error").exists, card)
                }
                pause(0.5)
                attachScreenshot(named: "fixture-end-\(card)-\(name)")
            }
        }
    }
}
