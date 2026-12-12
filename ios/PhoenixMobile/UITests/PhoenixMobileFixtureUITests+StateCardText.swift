import XCTest

// Runs on a pull request when it changes: ios/PhoenixMobile/Sources/Views/StateViews.swift

extension PhoenixMobileFixtureUITests {
    /// Task 42009: at the largest text size, an error card and a context summary show
    /// their whole text, and the card scrolls to its last line and its button.
    func testCaptureStateCardsShowTheirWholeTextAtTheLargestSize() throws {
        for (card, element) in [("error", "state.error"), ("contextSummary", "state.needsAction")] {
            app.terminate()
            launchFixture(.boundedCard, contentSize: "UICTContentSizeCategoryAccessibilityXXXL")
            let choose = self.element("fixture.card.\(card)")
            XCTAssertTrue(choose.appears(within: 10))
            choose.tap()
            XCTAssertTrue(self.element(element).appears(within: 5), card)
            attachScreenshot(named: "state-card-\(card)-xxxl-top")
            let scroll = app.scrollViews.containing(.any, identifier: element).firstMatch
            for _ in 0..<12 { scroll.swipeUp(velocity: .slow) }
            let last = card == "error" ? app.buttons["Dismiss error"] : app.staticTexts["Continue this work from the web UI."]
            XCTAssertTrue(last.exists && last.isHittable, "\(card): the card scrolls to its end")
            XCTAssertTrue(self.element("conversation.composer").isHittable, "\(card): the composer keeps its room")
            attachScreenshot(named: "state-card-\(card)-xxxl-end")
        }
    }
}
