import XCTest

extension PhoenixMobileFixtureUITests {
    private func launchSeeded(count: Int = 51, _ extra: [String] = []) {
        app.launchArguments = [
            "-ui-testing-reset", "-seed-heavy-cache", "-seed-heavy-count", "\(count)", "-main-thread-watchdog-ms", "3000",
            "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
            "-transcript.container", "collection",
        ] + extra
        app.launch()
    }

    /// Task 42040, ADR-370: a conversation whose rows are present when the transcript
    /// appears (opened from the cache, and opened again) keeps the main thread running while
    /// XCUITest, an accessibility client, asks for its layout. The app's watchdog ends it
    /// after a 3 s gap, and the next query then fails.
    func testALongCachedConversationOpensWithoutBlockingTheMainThread() throws {
        launchSeeded()
        let row = app.buttons["conversationList.row.seeded-heavy"]
        XCTAssertTrue(row.appears(within: 20), "the cached conversation is listed")
        for pass in 1...2 {
            guard tapWhenSettled(row, "the list row", pass: pass) else { return }
            for _ in 0..<8 {
                pause(1)
                guard running(pass: pass, while: "the conversation was open") else { return }
                _ = app.staticTexts.count
            }
            guard running(pass: pass, while: "the conversation was open") else { return }
            let last = app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", "tool result 232")).firstMatch
            XCTAssertTrue(last.exists, "pass \(pass): opened at its end")
            guard tapWhenSettled(app.navigationBars.buttons["BackButton"], "Back", pass: pass) else { return }
            assertBackInTheList(row, pass: pass)
        }
    }

    /// Whether the app runs. If it does not, the failure quotes why it ended.
    private func running(pass: Int, while doing: String) -> Bool {
        guard app.state == .runningForeground else {
            XCTFail("pass \(pass): the app ended while \(doing): \(whyTheAppEnded())")
            return false
        }
        return true
    }

    /// Taps an element once it exists and can be hit, at its point on the screen, so a tap
    /// does not depend on the element staying valid while XCUITest resolves it. If the app
    /// ends first, the failure quotes why; if the element never settles, it says which.
    private func tapWhenSettled(_ element: XCUIElement, _ name: String, pass: Int) -> Bool {
        let deadline = Date().addingTimeInterval(20)
        while Date() < deadline {
            guard running(pass: pass, while: "waiting to tap \(name)") else { return false }
            if element.exists, element.isHittable {
                let frame = element.frame
                app.coordinate(withNormalizedOffset: .zero)
                    .withOffset(CGVector(dx: frame.midX, dy: frame.midY))
                    .tap()
                return true
            }
            pause(0.5)
        }
        guard running(pass: pass, while: "waiting to tap \(name)") else { return false }
        XCTFail("pass \(pass): the app runs, and \(name) could not be tapped 20 s after it was looked for")
        return false
    }

    /// After Back, the list is shown again with its row. Says which way it was not: the
    /// watchdog ended the app (with what the main thread was doing, and whether it was
    /// running or waiting), the app ended without a watchdog record, or the app runs and the
    /// row is missing.
    private func assertBackInTheList(_ row: XCUIElement, pass: Int) {
        let deadline = Date().addingTimeInterval(5)
        while Date() < deadline {
            guard app.state == .runningForeground else {
                return XCTFail("pass \(pass): the app ended after Back: \(whyTheAppEnded())")
            }
            if row.exists { return }
            pause(0.5)
        }
        guard app.state == .runningForeground else {
            return XCTFail("pass \(pass): the app ended after Back: \(whyTheAppEnded())")
        }
        XCTFail("pass \(pass): the app runs, and the list row is missing 5 s after Back")
    }

    /// ADR-370: an accessibility query builds cells for the rows in view, whatever the
    /// conversation's length: the rows configured are those shown plus a margin of three
    /// (the row above and below the view, and one the end's sizing reaches), the same for
    /// its last page and for all 484 messages.
    func testAnAccessibilityQueryBuildsCellsForWhatIsInViewOnly() throws {
        var configured: [Int: Int] = [:]
        for count in [51, 484] {
            app.terminate()
            launchSeeded(count: count, ["-transcript-cell-count"])
            let row = app.buttons["conversationList.row.seeded-heavy"]
            XCTAssertTrue(row.appears(within: 20))
            row.tap()
            for _ in 0..<4 {
                pause(1)
                _ = app.staticTexts.count
                _ = app.descendants(matching: .any).count
            }
            pause(0.5)
            let state = element("debug.transcriptState").value as? String ?? ""
            print("transcript state at \(count): \(state)")
            func number(after word: String) -> Int? {
                let parts = state.split(separator: " ")
                return parts.firstIndex(of: Substring(word)).flatMap { parts.indices.contains($0 + 1) ? Int(parts[$0 + 1]) : nil }
            }
            let visible = try XCTUnwrap(number(after: "visible"), state)
            let rows = try XCTUnwrap(number(after: "rowsConfigured"), state)
            XCTAssertGreaterThan(visible, 0, "\(count): rows are shown")
            XCTAssertLessThanOrEqual(rows, visible + 3, "\(count): rows configured for what is shown: \(state)")
            configured[count] = rows
        }
        XCTAssertLessThanOrEqual(abs((configured[484] ?? 0) - (configured[51] ?? 0)), 1,
                                 "not by the conversation's length: \(configured)")
    }

    /// Relaunches the app to read the record its watchdog leaves before it ends the app.
    private func whyTheAppEnded() -> String {
        app.launchArguments = ["-main-thread-watchdog-record"]
        app.launch()
        let record = element("debug.watchdogRecord")
        guard record.appears(within: 20) else { return "the app's watchdog record could not be read" }
        let value = record.value as? String ?? "none"
        return value == "none" ? "no watchdog record: the app ended before its main thread was held 3 s (a crash)" : "watchdog record: \(value)"
    }
}
