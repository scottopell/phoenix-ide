import XCTest

extension PhoenixMobileFixtureUITests {
    /// A context-exhausted conversation's card, and a failed summary's, in each appearance.
    func testContinuationCardsCaptureEachAppearance() throws {
        for card in ["contextSummary", "continuationFailed"] {
            for (name, dark) in [("light", false), ("dark", true)] {
                app.terminate()
                launchFixture(.boundedCard, ["-fixture-card", card], dark: dark)
                XCTAssertTrue(element("fixture.cardHeights").appears(within: 10))
                pause(1)
                attachScreenshot(named: "fixture-continuation-\(card)-\(name)")
            }
        }
    }
}
