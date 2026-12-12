import XCTest

extension PhoenixMobileFixtureUITests {
    /// Each question as the server records it, in each appearance.
    func testQuestionsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.questions, dark: dark)
            XCTAssertTrue(element("fixture.ready.questions").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-questions-\(name)")
            XCTAssertTrue(element("tool.question.status").appears(within: 10))
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...6 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                pause(0.6)
                attachScreenshot(named: "fixture-questions-\(name)-up\(step)")
            }
        }
    }
}
