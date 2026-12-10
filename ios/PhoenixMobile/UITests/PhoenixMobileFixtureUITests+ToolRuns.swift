import XCTest

extension PhoenixMobileFixtureUITests {
    /// REQ-IOS-030: each finished run of tool calls is one row, opened in place to its calls;
    /// the run under way is drawn call by call; the switch off draws every call. Captured in
    /// each appearance.
    func testRunsOfToolCallsAreOneRowEach() throws {
        let compact = ["-" + Self.compactToolActivityKey, "YES"]
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.toolRuns, compact, dark: dark)
            XCTAssertTrue(element("fixture.ready.tool-runs").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-tool-runs-\(name)")
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.5)),
                       withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.6)
            attachScreenshot(named: "fixture-tool-runs-\(name)-up")
        }

        // From the end up: each run is one row where it is drawn.
        let rows = app.buttons.matching(identifier: "transcript.toolRun")
        var seen: [String: CGFloat] = [:]
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.4))
        app.terminate()
        launchFixture(.toolRuns, compact)
        XCTAssertTrue(element("fixture.ready.tool-runs").appears(within: 10))
        pause(1)
        let underWay = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "xcodebuild test -scheme App")).firstMatch
        XCTAssertTrue(underWay.exists, "the call under way is drawn as its own card")
        for step in 0..<10 {
            for row in rows.allElementsBoundByIndex where row.isHittable { seen[row.label] = row.frame.height }
            if seen.count >= 2 || step == 9 { break }
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.4)
        }
        XCTAssertEqual(seen.count, 2, "two finished runs: \(seen.keys)")
        for (label, height) in seen {
            assertTapTarget(height)
            XCTAssertLessThan(height, 60, "one line: \(label)")
        }
        XCTAssertTrue(seen.keys.contains { $0.contains("7 tool calls, bash 4, read_file 3 · 1 failed") }, "\(seen.keys)")

        // Opened in place to its calls, and closed again.
        let run = rows.matching(NSPredicate(format: "label CONTAINS %@", "7 tool calls")).firstMatch
        for _ in 0..<6 where !(run.exists && run.isHittable) {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.4)
        }
        run.tap()
        XCTAssertEqual(run.value as? String, "Expanded")
        let call = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "rg -n updated_at")).firstMatch
        XCTAssertTrue(call.appears(within: 2), "its calls")
        attachScreenshot(named: "fixture-tool-runs-opened")
        run.tap()
        XCTAssertTrue(call.vanishes(within: 2))

        // The switch off: every call is its own card.
        app.terminate()
        launchFixture(.toolRuns)
        XCTAssertTrue(element("fixture.ready.tool-runs").appears(within: 10))
        XCTAssertEqual(rows.count, 0, "no runs with the switch off")
    }
}
