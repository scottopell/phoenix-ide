import XCTest

extension PhoenixMobileFixtureUITests {
    /// present_svg results, each as the server sends it, in each appearance.
    func testPresentSvgResultsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.presentSvg, dark: dark)
            XCTAssertTrue(element("fixture.ready.present-svg").appears(within: 10))
            XCTAssertTrue(element("tool.presentSvg").appears(within: 10))
            XCTAssertTrue(element("tool.presentSvg.open").exists)
            pause(1)
            attachScreenshot(named: "fixture-present-svg-\(name)")
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...2 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                pause(0.6)
                attachScreenshot(named: "fixture-present-svg-\(name)-up\(step)")
            }
        }
    }
}
