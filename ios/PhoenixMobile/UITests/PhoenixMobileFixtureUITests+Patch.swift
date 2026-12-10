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
            // Only cards in view are elements: they are counted on the way up.
            var cards = Set(results.allElementsBoundByIndex.map { $0.staticTexts.firstMatch.label })
            var sawFailure = element("tool.genericResult").exists
            attachScreenshot(named: "fixture-patch-\(name)")
            // The first of them, the small diff, above.
            app.swipeDown(velocity: .slow)
            pause(0.5)
            cards.formUnion(results.allElementsBoundByIndex.map { $0.staticTexts.firstMatch.label })
            XCTAssertEqual(cards.count, 3, "a card for each diff: \(cards)")
            sawFailure = sawFailure || element("tool.genericResult").exists
            XCTAssertTrue(sawFailure, "the failed patch, as it is")
            XCTAssertTrue(element("tool.patch.warning").exists, "the receipt's warning is shown")
            attachScreenshot(named: "fixture-patch-\(name)-top")
            let copy = app.buttons.matching(identifier: "tool.copy").firstMatch
            XCTAssertTrue(copy.exists, "the diff can be copied")
            assertTapTarget(copy.frame.height)
            let expand = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Show all")).firstMatch
            // Short held drags inside the transcript: a swipe flings past rows, and only
            // rows in view are elements.
            let lower = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.45))
            let upper = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.3))
            for _ in 0..<8 where !(expand.exists && expand.isHittable) {
                lower.press(forDuration: 0.05, thenDragTo: upper, withVelocity: .slow, thenHoldForDuration: 0.2)
                pause(0.4)
            }
            for _ in 0..<12 where !(expand.exists && expand.isHittable) {
                upper.press(forDuration: 0.05, thenDragTo: lower, withVelocity: .slow, thenHoldForDuration: 0.2)
                pause(0.4)
            }
            XCTAssertTrue(expand.exists)
            expand.tap()
            pause(0.5)
            app.swipeUp(velocity: .slow)
            pause(0.5)
            attachScreenshot(named: "fixture-patch-\(name)-long")
        }
    }
}
