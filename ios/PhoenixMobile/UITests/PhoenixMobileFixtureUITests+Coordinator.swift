import XCTest

extension PhoenixMobileFixtureUITests {
    /// Coordination calls, each as the server records it, in each appearance.
    func testCoordinatorCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.coordinator, dark: dark)
            XCTAssertTrue(element("fixture.ready.coordinator").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-coordinator-\(name)")
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...3 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                pause(0.6)
                attachScreenshot(named: "fixture-coordinator-\(name)-up\(step)")
            }
            let expand = element("tool.coordinator.expand")
            if expand.exists {
                expand.tap()
                pause(0.6)
                attachScreenshot(named: "fixture-coordinator-\(name)-open")
            }
        }
    }
}
