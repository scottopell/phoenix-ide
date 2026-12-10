import XCTest

extension PhoenixMobileFixtureUITests {
    private func launchWithSeededConversation(dark: Bool) {
        app.terminate()
        app.launchArguments = [
            "-ui-testing-reset", "-seed-heavy-cache", "-seed-heavy-count", "51",
            "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
        ] + (dark ? ["-fixture-dark"] : [])
        app.launch()
    }

    /// Opens Settings and returns the "New transcript" switch, scrolled into view.
    private func newTranscriptSwitch() -> XCUIElement {
        app.buttons["conversationList.settings"].tap()
        let toggle = app.switches["settings.newTranscript"]
        let footer = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH 'Try the transcript'")).firstMatch
        for _ in 0..<6 where !(toggle.exists && toggle.isHittable) { app.swipeUp() }
        // Then a little further, so that the section's footer is on screen too.
        let from = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.7))
        for _ in 0..<4 where toggle.isHittable && !(footer.exists && footer.frame.maxY < app.frame.maxY - 20) {
            from.press(forDuration: 0.05, thenDragTo: from.withOffset(CGVector(dx: 0, dy: -120)), withVelocity: .slow, thenHoldForDuration: 0.2)
        }
        XCTAssertTrue(toggle.isHittable, "the switch is in Settings")
        return toggle
    }

    private func flip(_ toggle: XCUIElement) {
        let control = toggle.switches.firstMatch
        (control.exists ? control : toggle).tap()
    }

    /// ADR-370's preview: Settings chooses the transcript for conversations opened after the
    /// change, off by default. The screenshots of the section are for review.
    func testTheNewTranscriptIsChosenInSettings() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            launchWithSeededConversation(dark: dark)
            let row = app.buttons["conversationList.row.seeded-heavy"]
            XCTAssertTrue(row.appears(within: 20), "the cached conversation is listed")
            let toggle = newTranscriptSwitch()
            XCTAssertEqual(toggle.value as? String, "0", "off by default")
            attachScreenshot(named: "settings-new-transcript-\(name)")
            guard name == "light" else { continue }

            flip(toggle)
            XCTAssertEqual(toggle.value as? String, "1")
            app.buttons["Done"].tap()
            row.tap()
            XCTAssertTrue(app.collectionViews["conversation.transcript"].appears(within: 10), "opened on the new transcript")
            app.navigationBars.buttons.firstMatch.tap()
            XCTAssertTrue(row.appears(within: 10))

            let again = newTranscriptSwitch()
            XCTAssertEqual(again.value as? String, "1", "kept")
            flip(again)
            XCTAssertEqual(again.value as? String, "0")
            app.buttons["Done"].tap()
            // Not opened again on today's transcript: a cached conversation opened there
            // while XCUITest queries it can hold the main thread (task 42040).
            XCTAssertEqual(newTranscriptSwitch().value as? String, "0", "off again")
            app.buttons["Done"].tap()
        }
    }
}
