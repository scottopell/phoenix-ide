import XCTest

extension PhoenixMobileFixtureUITests {
    /// read_file results, each as the server sends it, in each appearance, with the
    /// long one opened.
    func testReadFileResultsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.readFile, dark: dark)
            XCTAssertTrue(element("fixture.ready.read-file").waitForExistence(timeout: 10))
            XCTAssertTrue(element("tool.readFile.result").waitForExistence(timeout: 10))
            RunLoop.current.run(until: Date().addingTimeInterval(1))
            attachScreenshot(named: "fixture-read-file-\(name)")
            let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
            let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
            for step in 1...3 {
                high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                RunLoop.current.run(until: Date().addingTimeInterval(0.6))
                attachScreenshot(named: "fixture-read-file-\(name)-up\(step)")
            }
            let expand = element("tool.readFile.expand")
            if expand.exists {
                expand.tap()
                RunLoop.current.run(until: Date().addingTimeInterval(0.6))
                attachScreenshot(named: "fixture-read-file-\(name)-long")
            }
        }
    }
}
