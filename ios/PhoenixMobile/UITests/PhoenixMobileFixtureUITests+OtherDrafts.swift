import XCTest

extension PhoenixMobileFixtureUITests {
    /// Captures only: another row's unsent draft above the composer, keyboard down and up.
    func testCaptureOtherDraftsAboveTheComposer() throws {
        let out = ProcessInfo.processInfo.environment["CMP_OUT"] ?? NSTemporaryDirectory()
        let device = ProcessInfo.processInfo.environment["CMP_DEVICE"] ?? "device"
        for (name, arguments) in [("light", []), ("dark", ["-fixture-dark"]),
                                  ("XXXL", ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"])] {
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
            XCTAssertTrue(element("otherDraft").appears(within: 5), "the other draft is shown")
            save(XCUIScreen.main.screenshot(), to: "\(out)/\(device)-\(name).png")
            let composer = element("conversation.composer")
            if composer.exists {
                composer.tap()
                pause(1.5)
                save(XCUIScreen.main.screenshot(), to: "\(out)/\(device)-\(name)-keyboard.png")
            }
        }
    }

    private func save(_ shot: XCUIScreenshot, to path: String) {
        try? shot.pngRepresentation.write(to: URL(fileURLWithPath: path))
    }
}
