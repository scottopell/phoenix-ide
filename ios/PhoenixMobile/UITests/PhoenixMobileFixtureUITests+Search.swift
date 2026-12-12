import XCTest

extension PhoenixMobileFixtureUITests {
    /// Search results, each as the server sends it, in each appearance, with the long
    /// one opened.
    func testSearchResultsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.search, dark: dark)
            XCTAssertTrue(element("fixture.ready.search").appears(within: 10))
            XCTAssertTrue(element("tool.search.result").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-search-\(name)")
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...4 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                pause(0.6)
                attachScreenshot(named: "fixture-search-\(name)-up\(step)")
            }
            let expand = element("tool.search.expand")
            if expand.exists {
                expand.tap()
                pause(0.6)
                attachScreenshot(named: "fixture-search-\(name)-long")
            }
        }
    }
}
