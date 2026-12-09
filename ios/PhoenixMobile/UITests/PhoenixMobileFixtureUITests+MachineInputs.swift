import XCTest

extension PhoenixMobileFixtureUITests {
    /// REQ-IOS-034: each system-generated input and the continuation boundary is one line,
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

        let rows = app.buttons.matching(identifier: "message.systemInput")
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.6))
        for _ in 0..<6 where rows.count < 3 {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .fast, thenHoldForDuration: 0)
            pause(0.4)
        }
        XCTAssertEqual(rows.count, 3, "three system inputs, each one row")
        for row in rows.allElementsBoundByIndex {
            XCTAssertGreaterThanOrEqual(row.frame.height, 44, row.label)
            XCTAssertLessThan(row.frame.height, 90, "collapsed to a line or two: \(row.label)")
            XCTAssertEqual(row.value as? String, "Collapsed")
            XCTAssertTrue(row.label.hasPrefix("System input, "), row.label)
        }
        let ember = rows.matching(NSPredicate(format: "label CONTAINS %@", "Ember tracking · 39 active · 2 review flagged")).firstMatch
        XCTAssertTrue(ember.exists, "the observation's counts, not its text")
        XCTAssertEqual(app.descendants(matching: .any).matching(identifier: "message.input").count, 2, "the event and the reminder keep their bubbles")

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
