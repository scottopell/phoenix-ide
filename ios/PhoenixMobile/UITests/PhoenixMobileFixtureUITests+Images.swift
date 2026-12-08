import XCTest

extension PhoenixMobileFixtureUITests {
    /// Image results, each as the server sends it, in each appearance, and one opened
    /// full screen. Which images a result holds is ImageResultTests'; the captures show
    /// each card, the one that cannot be decoded with its placeholder.
    func testImageResultsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.images, dark: dark)
            XCTAssertTrue(element("fixture.ready.images").waitForExistence(timeout: 10))
            XCTAssertTrue(element("tool.imageResult").waitForExistence(timeout: 10))
            RunLoop.current.run(until: Date().addingTimeInterval(1))
            func scroll(_ swipes: Int, up: Bool, then capture: String) {
                // At the left edge, beside the images: a drag on one moves its own strip.
                let low = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.55))
                let high = app.coordinate(withNormalizedOffset: CGVector(dx: 0.03, dy: 0.2))
                for _ in 0..<swipes {
                    if up {
                        high.press(forDuration: 0.05, thenDragTo: low, withVelocity: .fast, thenHoldForDuration: 0)
                    } else {
                        low.press(forDuration: 0.05, thenDragTo: high, withVelocity: .fast, thenHoldForDuration: 0)
                    }
                    RunLoop.current.run(until: Date().addingTimeInterval(0.6))
                }
                attachScreenshot(named: "fixture-images-\(name)-\(capture)")
            }
            scroll(4, up: false, then: "end")
            scroll(2, up: true, then: "middle")
            scroll(4, up: true, then: "top")
            let thumbnail = app.buttons.matching(identifier: "tool.image.thumbnail").firstMatch
            XCTAssertTrue(thumbnail.exists)
            thumbnail.tap()
            let done = element("tool.image.done")
            XCTAssertTrue(done.waitForExistence(timeout: 5), "opened full screen")
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            attachScreenshot(named: "fixture-images-\(name)-full")
            done.tap()
            XCTAssertTrue(done.waitForNonExistence(timeout: 5))
        }
    }
}
