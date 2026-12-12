import XCTest

extension PhoenixMobileFixtureUITests {
    /// Browser actions, each as the server records it, in each appearance.
    func testBrowserCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.browser, dark: dark)
            XCTAssertTrue(element("fixture.ready.browser").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-browser-\(name)")
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...3 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                pause(0.6)
                attachScreenshot(named: "fixture-browser-\(name)-up\(step)")
            }
            let expand = element("tool.browser.expand")
            if expand.exists {
                expand.tap()
                pause(0.6)
                attachScreenshot(named: "fixture-browser-\(name)-open")
            }
        }
    }
}
