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
            let shell = app.scrollViews.firstMatch
            for _ in 0..<8 where !(withdraw.exists && withdraw.isHittable) { shell.swipeUp(velocity: .slow) }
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
