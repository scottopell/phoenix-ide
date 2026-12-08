import XCTest

extension PhoenixMobileFixtureUITests {
    /// Sub-agent calls and results, each as the server sends it, in each appearance,
    /// from the end of the transcript up to its top.
    func testSubAgentResultsCaptureEachAppearance() throws {
        let expected = [
            "tool.subagents.use", "tool.subagents.result", "tool.subagents.started",
            "tool.subagents.continue", "tool.subagents.submit", "tool.genericResult",
        ]
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.subAgents, dark: dark)
            XCTAssertTrue(element("fixture.ready.subagents").waitForExistence(timeout: 10))
            RunLoop.current.run(until: Date().addingTimeInterval(1))
            var seen = Set(expected.filter { element($0).exists })
            attachScreenshot(named: "fixture-subagents-\(name)")
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...5 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                RunLoop.current.run(until: Date().addingTimeInterval(0.6))
                seen.formUnion(expected.filter { element($0).exists })
                attachScreenshot(named: "fixture-subagents-\(name)-up\(step)")
            }
            XCTAssertEqual(Set(expected).subtracting(seen), [], "each kind of card is shown")
        }
        // A tap on a continuation says which sub-agent it continues.
        let continuation = element("tool.subagents.continue")
        // From inside the transcript, which ends near the screen's middle on a tall
        // phone, and slowly: a flick carries the card past the screen.
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.42))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        for _ in 0..<16 where !(continuation.exists && continuation.isHittable) {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.3)
            RunLoop.current.run(until: Date().addingTimeInterval(0.4))
        }
        XCTAssertTrue(continuation.isHittable)
        XCTAssertFalse(continuation.label.contains("Sub-agent run-2"))
        continuation.tap()
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertTrue(continuation.label.contains("Sub-agent run-2"), continuation.label)
        attachScreenshot(named: "fixture-subagents-dark-continue-opened")

        // A task longer than two lines opens in full on a tap.
        let started = element("tool.subagents.started")
        for _ in 0..<16 where !(started.exists && started.isHittable) {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.3)
            RunLoop.current.run(until: Date().addingTimeInterval(0.4))
        }
        XCTAssertTrue(started.isHittable)
        let closed = started.frame.height
        started.tap()
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertGreaterThan(started.frame.height, closed + 20, "the long task opened")
        attachScreenshot(named: "fixture-subagents-dark-task-opened")
    }
}
