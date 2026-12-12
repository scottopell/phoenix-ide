import XCTest

extension PhoenixMobileFixtureUITests {
    /// Captures only: Settings names the unsent draft that clearing data or signing out loses.
    func testCaptureSettingsNameUnsentDrafts() throws {
        let out = ProcessInfo.processInfo.environment["CMP_OUT"] ?? NSTemporaryDirectory()
        let device = ProcessInfo.processInfo.environment["CMP_DEVICE"] ?? "device"
        for (name, arguments) in [("light", []), ("dark", ["-fixture-dark"])] {
            app.terminate()
            app.launchArguments = [
                "-ui-testing-reset", "-seed-heavy-cache",
                "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
            ] + arguments
            app.launch()
            let row = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Seeded heavy conversation")).firstMatch
            XCTAssertTrue(row.appears(within: 20))
            row.tap()
            let composer = element("conversation.composer")
            XCTAssertTrue(composer.appears(within: 5))
            composer.tap()
            composer.typeText("A draft not sent yet")
            app.navigationBars.buttons["BackButton"].tap()
            pause(1.5)
            let settings = element("conversationList.settings")
            XCTAssertTrue(settings.appears(within: 5))
            settings.tap()
            pause(1)
            let clear = app.buttons["Clear offline cache"]
            // Below the fold of the Settings list.
            for _ in 0..<6 where !clear.isHittable { app.swipeUp(); pause(0.4) }
            XCTAssertTrue(clear.isHittable)
            clear.tap()
            pause(1)
            XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label CONTAINS %@", "1 unsent draft will be lost")).firstMatch.exists)
            try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: "\(out)/\(device)-\(name)-clear.png"))
        }
    }
}
