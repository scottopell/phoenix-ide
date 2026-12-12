import XCTest

extension PhoenixMobileFixtureUITests {
    /// Planning calls, each as the server records it, in each appearance.
    func testPlanningCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.planning, dark: dark)
            XCTAssertTrue(element("fixture.ready.planning").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-planning-\(name)")
            XCTAssertTrue(element("tool.proposeTask.result").appears(within: 10))
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...4 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                pause(0.6)
                attachScreenshot(named: "fixture-planning-\(name)-up\(step)")
            }
        }
    }
}
