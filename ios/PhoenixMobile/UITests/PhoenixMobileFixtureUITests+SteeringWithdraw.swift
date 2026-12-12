import XCTest

extension PhoenixMobileFixtureUITests {
    /// Task 42006: a message queued for after the current turn offers Withdraw.
    func testCaptureWithdrawOnAQueuedMessage() throws {
        let out = ProcessInfo.processInfo.environment["CMP_OUT"]
        let device = ProcessInfo.processInfo.environment["CMP_DEVICE"] ?? "device"
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.normal, dark: dark)
            XCTAssertTrue(element("fixture.ready.normal").appears(within: 10))
            // The fixture's outbox names its entries' controls as itself: found by label.
            let withdraw = app.buttons["Withdraw"]
            // Dragged from below the transcript, so the screen scrolls and not the transcript.
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.9))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.4))
            for _ in 0..<10 where !(withdraw.exists && withdraw.isHittable) {
                low.press(forDuration: 0.05, thenDragTo: high, withVelocity: .slow, thenHoldForDuration: 0.1)
            }
            XCTAssertTrue(withdraw.exists && withdraw.isHittable, "the queued message offers Withdraw")
            assertTapTarget(withdraw.frame.height)
            attachScreenshot(named: "steering-withdraw-\(name)")
            if let out {
                try? XCUIScreen.main.screenshot().pngRepresentation.write(
                    to: URL(fileURLWithPath: "\(out)/steering-withdraw-\(device)-\(name).png"))
            }
        }
    }
}
