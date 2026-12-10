import XCTest

extension PhoenixMobileFixtureUITests {
    /// Terminal calls and results, each as the server sends it, from the end of the
    /// transcript up to its top: one launch, each place captured in light and in dark.
    func testTerminalResultsCaptureEachAppearance() throws {
        let expected = [
            "tool.tmux.use", "tool.tmuxRun.use", "tool.tmux.result", "tool.tmuxRun.result",
            "tool.terminal.error", "tool.terminal.commands", "tool.terminal.startedAt", "tool.genericResult",
        ]
        launchFixtureWithAppearanceControl(.terminal)
        XCTAssertTrue(element("fixture.ready.terminal").appears(within: 10))
        pause(1)
        let noCode = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "ended without an exit code")).firstMatch
        var seen = Set(expected.filter { element($0).exists })
        var seenNoCode = noCode.exists
        attachScreenshotInEachAppearance(named: "fixture-terminal")

        // From inside the transcript, which ends near the screen's middle on a tall phone.
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.45))
        // Half a fast drag at a time, held so that it does not fling: every row is on screen
        // at one of the checks, which only rows in view answer.
        for step in 1...12 {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.4)
            seen.formUnion(expected.filter { element($0).exists })
            seenNoCode = seenNoCode || noCode.exists
            if step.isMultiple(of: 2) { attachScreenshotInEachAppearance(named: "fixture-terminal-up\(step / 2)") }
        }
        XCTAssertEqual(Set(expected).subtracting(seen), [], "each kind of card is shown")
        XCTAssertTrue(seenNoCode, "a result without an exit code says so, not exited 0")

        // A long call opens in full on a tap.
        let longCall = app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH %@", "tmux send-keys")).firstMatch
        for _ in 0..<6 where !(longCall.exists && longCall.isHittable) {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.3)
            pause(0.4)
        }
        XCTAssertTrue(longCall.isHittable, "the long tmux call")
        let closedCall = longCall.frame.height
        longCall.tap()
        pause(0.5)
        XCTAssertGreaterThan(longCall.frame.height, closedCall + 10, "the long tmux call opened")
        let input = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "send-keys")).allElementsBoundByIndex
        XCTAssertTrue(input.contains { $0.label.contains("args: [send-keys") }, "the call's whole input is shown")

        // A long output opens in full.
        let showAll = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Show all'")).firstMatch
        let down = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.42))
        let up = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        for _ in 0..<24 where !(showAll.exists && showAll.isHittable) {
            down.press(forDuration: 0.05, thenDragTo: up, withVelocity: .slow, thenHoldForDuration: 0.3)
            pause(0.4)
        }
        XCTAssertTrue(showAll.isHittable, "the server log has a Show all")
        showAll.tap()
        XCTAssertTrue(app.buttons["Show less"].appears(within: 2))
        attachScreenshotInEachAppearance(named: "fixture-terminal-opened")

        // A long command opens in full on a tap.
        let longCommand = app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH %@", "$ cd ios/PhoenixMobile")).firstMatch
        for _ in 0..<24 where !(longCommand.exists && longCommand.isHittable) {
            down.press(forDuration: 0.05, thenDragTo: up, withVelocity: .slow, thenHoldForDuration: 0.3)
            pause(0.4)
        }
        XCTAssertTrue(longCommand.isHittable, "the long command's header")
        let closedHeight = longCommand.frame.height
        longCommand.tap()
        pause(0.5)
        XCTAssertGreaterThan(longCommand.frame.height, closedHeight + 10, "the long command opened")
        attachScreenshotInEachAppearance(named: "fixture-terminal-command-opened")
    }
}
