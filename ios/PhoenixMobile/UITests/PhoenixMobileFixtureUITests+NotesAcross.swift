import XCTest

/// A note whose passage runs from one text block to another (REQ-IOS-025).
extension PhoenixMobileFixtureUITests {
    func testANoteAcrossBlocksIsListedAndJumpedTo() {
        launchFixture(.notes, ["-fixture-notes-across"])
        XCTAssertTrue(element("fixture.ready.notes").appears(within: 10))
        attachScreenshot(named: "notes-across")
        let chip = element("annotations.chip")
        XCTAssertTrue(chip.appears(within: 5))
        chip.tap()
        XCTAssertTrue(element("annotations.jump.1").appears(within: 5))
        attachScreenshot(named: "notes-across-sheet")
        element("annotations.jump.1").tap()
        XCTAssertTrue(element("annotations.jump.1").waitForNonExistence(timeout: 5), "the passage is found, so the sheet closes")
        attachScreenshot(named: "notes-across-jumped")
    }
}
