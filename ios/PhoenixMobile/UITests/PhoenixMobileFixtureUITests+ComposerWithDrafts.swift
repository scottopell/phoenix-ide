import XCTest

extension PhoenixMobileFixtureUITests {
    /// With the keyboard up, a long message and other drafts above the composer, the
    /// drafts are one row and the transcript keeps at least 120 pt.
    func testCaptureALongMessageWithOtherDrafts() throws {
        let out = ProcessInfo.processInfo.environment["CMP_OUT"] ?? NSTemporaryDirectory()
        let device = ProcessInfo.processInfo.environment["CMP_DEVICE"] ?? "device"
        for (name, arguments) in [("light", [String]()), ("dark", ["-fixture-dark"])] {
            app.terminate()
            app.launchArguments = [
                "-ui-testing-reset", "-seed-heavy-cache", "-seed-other-draft",
                "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
            ] + arguments
            app.launch()
            let row = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Seeded heavy conversation")).firstMatch
            XCTAssertTrue(row.appears(within: 20))
            row.tap()
            pause(1.5)
            let composer = element("conversation.composer")
            XCTAssertTrue(composer.appears(within: 5))
            composer.tap()
            composer.typeText((1...20).map { "Review point \($0)." }.joined(separator: "\n"))
            pause(1.5)
            let summary = app.descendants(matching: .any).matching(identifier: "otherDraft.summary").firstMatch
            print("transcript \(device) \(name): \(transcriptView.frame) composer \(composer.frame) summary \(summary.frame)")
            XCTAssertTrue(summary.exists, "the drafts are one summary row")
            XCTAssertGreaterThanOrEqual(transcriptView.frame.height, 120 - Self.frameTolerance, "the transcript keeps its floor")
            attachScreenshot(named: "composer-drafts-\(name)")
            try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: "\(out)/composer-\(device)-\(name)-keyboard.png"))
        }
    }
}
