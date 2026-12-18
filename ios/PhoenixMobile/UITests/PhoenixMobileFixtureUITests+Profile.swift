import XCTest

extension PhoenixMobileFixtureUITests {
    /// browser_profile actions, each as the server records it, in each appearance.
    func testProfileCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.profile, dark: dark)
            XCTAssertTrue(element("fixture.ready.profile").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-profile-\(name)")
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...3 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                pause(0.6)
                attachScreenshot(named: "fixture-profile-\(name)-up\(step)")
            }
            let expand = element("tool.profile.expand")
            if expand.exists {
                expand.tap()
                pause(0.6)
                attachScreenshot(named: "fixture-profile-\(name)-open")
            }
        }
    }
}
