import XCTest

/// Lab, not for merge: the reopen-freeze flow with timings and the app's counters, in
/// variants that change only what the app logs or how it reconnects.
extension PhoenixMobileFixtureUITests {
    private func lab(_ variant: String, environment: [String: String] = [:], extra: [String] = []) {
        app.launchArguments = [
            "-ui-testing-reset", "-seed-heavy-cache", "-seed-heavy-count", "51", "-main-thread-watchdog-ms", "3000",
            "-phoenix.serverURL", "https://127.0.0.1:1", "-phoenix.trustSelfSigned", "YES",
            "-transcript.container", "collection", "-transcript-cell-count",
        ] + extra
        for (key, value) in environment { app.launchEnvironment[key] = value }
        app.launch()
        let launched = Date()
        let row = app.buttons["conversationList.row.seeded-heavy"]
        XCTAssertTrue(row.appears(within: 20))
        for pass in 1...2 {
            row.tap()
            for second in 0..<12 {
                pause(1)
                guard app.state == .runningForeground else {
                    print("LAB \(variant) pass \(pass) s \(second) app ended")
                    return XCTFail("\(variant) pass \(pass): the app ended")
                }
                let start = Date()
                _ = app.staticTexts.count
                let query = Date().timeIntervalSince(start)
                let state = element("debug.transcriptState").value as? String ?? "-"
                print(String(format: "LAB %@ pass %d s %d at %.1f query %.2f state %@",
                             variant, pass, second, Date().timeIntervalSince(launched), query, state))
            }
            let back = app.navigationBars.buttons["BackButton"]
            guard back.appears(within: 20), app.state == .runningForeground else {
                print("LAB \(variant) pass \(pass) no Back")
                return XCTFail("\(variant) pass \(pass): no Back")
            }
            let frame = back.frame
            app.coordinate(withNormalizedOffset: .zero).withOffset(CGVector(dx: frame.midX, dy: frame.midY)).tap()
            XCTAssertTrue(row.appears(within: 20), "\(variant) pass \(pass): back in the list")
        }
    }

    func testLabA() { lab("A") }
    func testLabB() { lab("B", environment: ["OS_ACTIVITY_DT_MODE": "NO"]) }
    func testLabB2() { lab("B2", environment: ["OS_ACTIVITY_MODE": "disable"]) }
    func testLabC() { lab("C", extra: ["-lab-quiet-reconnect"]) }
}
