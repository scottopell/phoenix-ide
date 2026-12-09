import XCTest

extension PhoenixMobileFixtureUITests {
    /// REQ-IOS-029: each system-generated input and the continuation boundary is one line,
    /// opened in place; an event and a reminder keep their own form. Captured in each appearance.
    func testMachineInputsAreOneLineUntilOpened() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.machineInputs, dark: dark)
            XCTAssertTrue(element("fixture.ready.machine-inputs").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-machine-inputs-\(name)")
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.6)),
                       withVelocity: .fast, thenHoldForDuration: 0)
            pause(0.6)
            attachScreenshot(named: "fixture-machine-inputs-\(name)-up")
        }

        // From the end up: each system input is checked where it is drawn.
        app.terminate()
        launchFixture(.machineInputs)
        XCTAssertTrue(element("fixture.ready.machine-inputs").appears(within: 10))
        pause(1)
        XCTAssertEqual(app.descendants(matching: .any).matching(identifier: "message.input").count, 2, "the event and the reminder keep their bubbles")
        let rows = app.buttons.matching(identifier: "message.systemInput")
        var seen: [String: CGFloat] = [:]
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.4))
        for step in 0..<10 {
            for row in rows.allElementsBoundByIndex where row.isHittable {
                seen[row.label] = row.frame.height
                XCTAssertEqual(row.value as? String, "Collapsed", row.label)
            }
            if seen.count >= 3 || step == 9 { break }
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.4)
        }
        XCTAssertEqual(seen.count, 3, "three system inputs, each one row: \(seen.keys)")
        for (label, height) in seen {
            XCTAssertGreaterThanOrEqual(height, 44, label)
            XCTAssertLessThan(height, 90, "collapsed to a line or two: \(label)")
            XCTAssertTrue(label.hasPrefix("System input, "), label)
        }
        XCTAssertTrue(seen.keys.contains { $0.contains("Ember tracking · 39 active · 2 review flagged · review: Nightly sync drops drafts") },
                      "the observation's counts, not its text")
        XCTAssertFalse(seen.keys.contains { $0.contains("Saved Ember tracking") })

        // Opened in place, and closed again.
        let subAgents = rows.matching(NSPredicate(format: "label CONTAINS %@", "Sub-agent results (2 completed)")).firstMatch
        XCTAssertTrue(subAgents.exists)
        subAgents.tap()
        XCTAssertEqual(subAgents.value as? String, "Expanded")
        let body = app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "without merging local edits")).firstMatch
        XCTAssertTrue(body.appears(within: 2), "its whole text")
        attachScreenshot(named: "fixture-machine-inputs-opened")
        subAgents.tap()
        XCTAssertTrue(body.vanishes(within: 2))
        XCTAssertEqual(subAgents.value as? String, "Collapsed")

        let boundary = element("message.continuation")
        XCTAssertTrue(boundary.exists, "the continuation is a boundary row")
        XCTAssertFalse(boundary.label.contains("Handoff:"), "its handoff is shown on demand")
    }
}
