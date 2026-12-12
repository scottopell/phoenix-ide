import XCTest

extension PhoenixMobileFixtureUITests {
    /// Task 43012: an open conversation that was continued offers its earlier contexts at
    /// the top of its transcript, one per tap, each under its heading.
    func testCaptureEarlierContextsLoadAboveTheLiveOne() throws {
        let out = ProcessInfo.processInfo.environment["CMP_OUT"]
        let device = ProcessInfo.processInfo.environment["CMP_DEVICE"] ?? "device"
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            app.launchArguments = [
                "-ui-testing-reset", "-seed-heavy-cache", "-seed-heavy-count", "12", "-seed-continued",
                "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
            ] + (dark ? ["-fixture-dark"] : [])
            app.launch()
            let row = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Seeded heavy conversation")).firstMatch
            XCTAssertTrue(row.appears(within: 20))
            row.tap()
            let load = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Load")).firstMatch
            func toTop() {
                for _ in 0..<12 where !(load.exists && load.isHittable) { transcriptView.swipeDown(velocity: .fast) }
            }
            toTop()
            XCTAssertTrue(load.exists && load.isHittable, "the load row is at the top")
            func shot(_ step: String) {
                attachScreenshot(named: "earlier-\(step)-\(name)")
                if let out {
                    try? XCUIScreen.main.screenshot().pngRepresentation.write(
                        to: URL(fileURLWithPath: "\(out)/earlier-\(device)-\(step)-\(name).png"))
                }
            }
            shot("offered")
            load.tap()
            // Shown above what was in view, which stays: up to see it.
            toTop()
            let second = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "Context 2 of 3, Build the drafts store")).firstMatch
            XCTAssertTrue(second.appears(within: 5), "the newest earlier context is shown under its heading")
            shot("one-loaded")
            XCTAssertEqual(load.label, "Load context 1 of 3")
            load.tap()
            for _ in 0..<6 { transcriptView.swipeDown(velocity: .fast) }
            let first = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "Context 1 of 3, Plan the drafts store")).firstMatch
            XCTAssertTrue(first.appears(within: 5), "then the one before it")
            XCTAssertFalse(load.exists, "all shown: nothing more to load")
            shot("all-loaded")
        }
    }
}
