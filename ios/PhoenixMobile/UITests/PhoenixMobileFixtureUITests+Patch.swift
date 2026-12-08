import XCTest

extension PhoenixMobileFixtureUITests {
    /// Patch results, each as the server sends it: three diffs and a failure, in each
    /// appearance, with the long one opened.
    func testPatchResultsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.patch, dark: dark)
            XCTAssertTrue(element("fixture.ready.patch").waitForExistence(timeout: 10))
            let results = app.descendants(matching: .any).matching(identifier: "tool.patch.result")
            XCTAssertTrue(results.firstMatch.waitForExistence(timeout: 10))
            XCTAssertEqual(results.count, 3, "a card for each diff")
            XCTAssertTrue(element("tool.genericResult").exists, "the failed patch, as it is")
            attachScreenshot(named: "fixture-patch-\(name)")
            // The first of them, the small diff, above.
            app.swipeDown(velocity: .slow)
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            XCTAssertTrue(element("tool.patch.warning").exists, "the receipt's warning is shown")
            attachScreenshot(named: "fixture-patch-\(name)-top")
            let copy = app.buttons.matching(identifier: "tool.copy").firstMatch
            XCTAssertTrue(copy.exists, "the diff can be copied")
            XCTAssertGreaterThanOrEqual(copy.frame.height, 44)
            app.swipeUp(velocity: .slow)
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            let expand = element("tool.patch.expand")
            XCTAssertTrue(expand.exists)
            expand.tap()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            app.swipeUp(velocity: .slow)
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            attachScreenshot(named: "fixture-patch-\(name)-long")
        }
    }
}
