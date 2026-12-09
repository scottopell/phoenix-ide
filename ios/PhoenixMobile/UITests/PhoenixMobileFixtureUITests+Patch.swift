import XCTest

extension PhoenixMobileFixtureUITests {
    /// Patch results, each as the server sends it: three diffs and a failure, in each
    /// appearance, with the long one opened.
    func testPatchResultsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.patch, dark: dark)
            XCTAssertTrue(element("fixture.ready.patch").appears(within: 10))
            let results = app.descendants(matching: .any).matching(identifier: "tool.patch.result")
            XCTAssertTrue(results.firstMatch.appears(within: 10))
            XCTAssertEqual(results.count, 3, "a card for each diff")
            var sawFailure = element("tool.genericResult").exists
            attachScreenshot(named: "fixture-patch-\(name)")
            // The first of them, the small diff, above.
            app.swipeDown(velocity: .slow)
            pause(0.5)
            sawFailure = sawFailure || element("tool.genericResult").exists
            XCTAssertTrue(sawFailure, "the failed patch, as it is")
            XCTAssertTrue(element("tool.patch.warning").exists, "the receipt's warning is shown")
            attachScreenshot(named: "fixture-patch-\(name)-top")
            let copy = app.buttons.matching(identifier: "tool.copy").firstMatch
            XCTAssertTrue(copy.exists, "the diff can be copied")
            assertTapTarget(copy.frame.height)
            app.swipeUp(velocity: .slow)
            pause(0.5)
            let expand = element("tool.patch.expand")
            XCTAssertTrue(expand.exists)
            expand.tap()
            pause(0.5)
            app.swipeUp(velocity: .slow)
            pause(0.5)
            attachScreenshot(named: "fixture-patch-\(name)-long")
        }
    }
}
