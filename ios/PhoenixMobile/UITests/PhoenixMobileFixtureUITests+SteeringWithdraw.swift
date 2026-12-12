import XCTest

extension PhoenixMobileFixtureUITests {
    /// Task 42006: a message queued for after the current turn offers Withdraw.
    func testCaptureWithdrawOnAQueuedMessage() throws {
        let out = ProcessInfo.processInfo.environment["CMP_OUT"]
        let device = ProcessInfo.processInfo.environment["CMP_DEVICE"] ?? "device"
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.normal, dark: dark)
            let withdraw = app.buttons["outbox.withdraw"]
            for _ in 0..<8 where !(withdraw.exists && withdraw.isHittable) { app.swipeUp(velocity: .slow) }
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
