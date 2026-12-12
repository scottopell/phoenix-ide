import XCTest

// Runs on a pull request when it changes: ios/PhoenixMobile/Sources/Views/QuestionCard.swift

extension PhoenixMobileFixtureUITests {
    /// Task 42006: a note on an answer is added under its question, and kept with the
    /// choice while the card is shown.
    func testCaptureANoteOnAnAnswer() throws {
        let out = ProcessInfo.processInfo.environment["CMP_OUT"]
        let device = ProcessInfo.processInfo.environment["CMP_DEVICE"] ?? "device"
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.boundedCard, dark: dark)
            let option = app.buttons["First 1, The first choice"]
            XCTAssertTrue(option.appears(within: 10))
            option.tap()
            let add = app.buttons.matching(identifier: "state.questionAddNote").firstMatch
            XCTAssertTrue(add.appears(within: 5), "each question offers a note")
            add.tap()
            let note = element("state.questionNote")
            XCTAssertTrue(note.appears(within: 5))
            note.typeText("Only on main, please.")
            XCTAssertEqual(note.value as? String, "Only on main, please.")
            XCTAssertTrue(option.isSelected, "the choice is kept")
            attachScreenshot(named: "question-note-\(name)")
            if let out {
                try? XCUIScreen.main.screenshot().pngRepresentation.write(
                    to: URL(fileURLWithPath: "\(out)/question-note-\(device)-\(name).png"))
            }
        }
    }
}
