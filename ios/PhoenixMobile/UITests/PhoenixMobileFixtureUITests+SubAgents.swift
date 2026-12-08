import XCTest

extension PhoenixMobileFixtureUITests {
    /// Sub-agent calls and results, each as the server sends it, in each appearance,
    /// from the end of the transcript up to its top.
    func testSubAgentResultsCaptureEachAppearance() throws {
        let expected = [
            "tool.subagents.use", "tool.subagents.result", "tool.subagents.running",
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
    }
}
