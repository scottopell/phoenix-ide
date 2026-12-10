import XCTest

extension PhoenixMobileFixtureUITests {
    /// REQ-IOS-030: a turn's calls are chips under its prose; a chip opens that call alone;
    /// bash chips show how the command ended and its last lines; the switch off draws cards.
    /// Captured in each appearance.
    func testATurnsCallsAreChipsThatOpenOneAtATime() throws {
        let compact = ["-" + Self.compactToolActivityKey, "YES"]
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.agentTurns, compact, dark: dark)
            XCTAssertTrue(element("fixture.ready.agent-turns").appears(within: 10))
            pause(1)
            attachScreenshot(named: "fixture-agent-turns-\(name)")
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
                .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.5)),
                       withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.6)
            attachScreenshot(named: "fixture-agent-turns-\(name)-up")
        }
        app.terminate()
        launchFixture(.agentTurns, compact)
        XCTAssertTrue(element("fixture.ready.agent-turns").appears(within: 10))
        pause(1)
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.25))
        let end = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.45))
        let failed = app.buttons.matching(identifier: "transcript.bashChip").matching(NSPredicate(format: "label CONTAINS %@", "exited 65")).firstMatch
        for _ in 0..<6 where !(failed.exists && failed.isHittable) {
            start.press(forDuration: 0.05, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 0.2)
            pause(0.4)
        }
        XCTAssertTrue(failed.isHittable, "the failed bash call's chip")
        XCTAssertTrue(failed.label.contains("41.2 s"), failed.label)
        XCTAssertTrue(app.staticTexts["** TEST FAILED **"].exists, "its last lines")
        assertTapTarget(failed.frame.height)

        let read = app.buttons.matching(identifier: "transcript.toolChip").matching(NSPredicate(format: "label BEGINSWITH %@", "read_file")).firstMatch
        XCTAssertTrue(read.exists)
        assertTapTarget(read.frame.height)
        read.tap()
        let opened = element("transcript.toolChip.opened")
        XCTAssertTrue(opened.appears(within: 2), "that call's card and result")
        attachScreenshot(named: "fixture-agent-turns-opened")
        failed.tap()
        XCTAssertTrue(opened.appears(within: 2))
        XCTAssertEqual(app.descendants(matching: .any).matching(identifier: "transcript.toolChip.opened").count, 1, "one at a time")
        failed.tap()
        XCTAssertTrue(opened.vanishes(within: 2))

        app.terminate()
        launchFixture(.agentTurns)
        XCTAssertTrue(element("fixture.ready.agent-turns").appears(within: 10))
        XCTAssertEqual(app.buttons.matching(identifier: "transcript.toolChip").count, 0, "cards with the switch off")
    }
}
