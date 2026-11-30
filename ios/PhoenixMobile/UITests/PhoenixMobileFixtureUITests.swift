import XCTest

final class PhoenixMobileFixtureUITests: XCTestCase {
    private let app = XCUIApplication()

    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    func testFixtureCatalogLaunchesOfflineAndNormalScenarios() throws {
        launchFixture(.catalog)

        XCTAssertTrue(element("fixture.catalog").waitForExistence(timeout: 10))
        attachScreenshot(named: "fixture-catalog")

        element("fixture.catalog.offline").tap()
        XCTAssertTrue(element("fixture.ready.offline").waitForExistence(timeout: 10))
        XCTAssertTrue(element("fixture.offlineBanner").exists)
        XCTAssertTrue(element("fixture.stateDetail").exists)
        attachScreenshot(named: "fixture-offline")
        XCTAssertTrue(element("state.questionCard").exists)
        XCTAssertTrue(scrollFixtureShell(to: element("fixture.composer")))
        XCTAssertTrue(element("fixture.composer").exists)

        app.terminate()
        launchFixture(.normal)
        XCTAssertTrue(element("fixture.ready.normal").waitForExistence(timeout: 10))
        XCTAssertTrue(scrollTranscript(to: element("message.user")))
        XCTAssertTrue(scrollTranscript(to: element("message.agent")))
        XCTAssertTrue(scrollTranscript(to: element("tool.think")))
        XCTAssertTrue(scrollTranscript(to: element("tool.bash")))
        XCTAssertTrue(scrollTranscript(to: element("tool.bashResult")))
        XCTAssertTrue(scrollFixtureShell(to: element("message.outbox")))
        XCTAssertTrue(scrollFixtureShell(to: element("fixture.composer")))
        XCTAssertTrue(element("fixture.composer").exists)
        attachScreenshot(named: "fixture-normal")
    }

    func testMalformedAndErrorFixturesShowFallbackSurfaces() throws {
        launchFixture(.malformed)

        XCTAssertTrue(element("fixture.ready.malformed").waitForExistence(timeout: 10))
        XCTAssertTrue(scrollTranscript(to: element("tool.genericUse")))
        XCTAssertTrue(scrollTranscript(to: element("tool.genericResult")))
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "future_block")).firstMatch.exists)
        attachScreenshot(named: "fixture-malformed")

        app.terminate()
        launchFixture(.error)
        XCTAssertTrue(element("fixture.ready.error").waitForExistence(timeout: 10))
        XCTAssertTrue(element("fixture.storageWarning").exists)
        XCTAssertTrue(scrollTranscript(to: element("tool.bashResult")))
        XCTAssertTrue(element("fixture.stateDetail").exists)
        attachScreenshot(named: "fixture-error")
    }

    func testShellStateFixturesAreIndependentlyInspectable() throws {
        for fixture in [FixtureID.loading, .empty, .cached, .readOnly] {
            app.terminate()
            launchFixture(fixture)
            XCTAssertTrue(element("fixture.ready.\(fixture.rawValue)").waitForExistence(timeout: 10))
            XCTAssertTrue(scrollFixtureShell(to: element("fixture.stateDetail")))
            if fixture == .readOnly {
                let approval = element("state.taskApprovalCard")
                XCTAssertTrue(scrollFixtureShell(to: approval))
                XCTAssertTrue(scrollFixtureShell(to: element("fixture.composer")))
                XCTAssertTrue(element("fixture.composer").exists)
            }
            attachScreenshot(named: "fixture-\(fixture.rawValue)")
        }
    }

    func testListScenarioCapturesEveryStateInEachAppearanceAndSize() throws {
        for (name, dark, size) in [
            ("light", false, nil), ("dark", true, nil), ("XXXL", false, Self.largestSize),
        ] as [(String, Bool, String?)] {
            app.terminate()
            launchFixture(.list, contentSize: size, dark: dark)
            let row = element("fixture.list.needs-you")
            XCTAssertTrue(row.waitForExistence(timeout: 10))
            XCTAssertEqual(row.label, "Needs you, Approve the migration plan")
            attachScreenshot(named: "fixture-list-\(name)")
            // A capture that ignored the appearance would prove nothing.
            let brightness = try averageBrightness(XCUIScreen.main.screenshot().image)
            XCTAssertEqual(brightness < 0.5, dark, "\(name) brightness \(brightness)")
            if size == nil {
                let gray = element("fixture.listGray.working")
                for _ in 0..<4 where !gray.exists { app.swipeUp() }
                XCTAssertTrue(gray.exists)
                attachScreenshot(named: "fixture-list-\(name)-grayscale")
            }
        }
    }

    private func averageBrightness(_ image: UIImage) throws -> Double {
        let source = try XCTUnwrap(image.cgImage)
        var pixel = [UInt8](repeating: 0, count: 4)
        let context = try XCTUnwrap(CGContext(
            data: &pixel, width: 1, height: 1, bitsPerComponent: 8, bytesPerRow: 4,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        context.interpolationQuality = .high
        context.draw(source, in: CGRect(x: 0, y: 0, width: 1, height: 1))
        return (Double(pixel[0]) + Double(pixel[1]) + Double(pixel[2])) / (3 * 255)
    }

    func testBoundedCardKeepsAnswersWhileAvailableHeightChanges() throws {
        launchFixture(.boundedCard)
        let option = app.buttons["First 1, The first choice"]
        XCTAssertTrue(option.waitForExistence(timeout: 10))
        option.tap()
        XCTAssertTrue(option.isSelected)

        let secondOther = app.buttons.matching(identifier: "Other…").element(boundBy: 1)
        XCTAssertTrue(reveal(secondOther, in: "state.questionCard"))
        secondOther.tap()
        let field = element("state.questionOther")
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        field.typeText("kept words")

        element("fixture.shrink").tap()
        XCTAssertTrue(element("conversation.composer").isHittable)
        attachScreenshot(named: "fixture-bounded-questions-small")
        XCTAssertTrue(reveal(app.buttons["Send answers"], in: "state.questionCard"))
        element("fixture.restore").tap()
        XCTAssertEqual(field.value as? String, "kept words")
        XCTAssertTrue(option.isSelected)
    }

    func testBoundedCardKeepsTaskFeedbackWhileAvailableHeightChanges() throws {
        launchFixture(.boundedCard)
        XCTAssertTrue(element("fixture.card.plan").waitForExistence(timeout: 10))
        element("fixture.card.plan").tap()
        app.buttons["Show full plan"].tap()
        XCTAssertTrue(reveal(app.buttons["Request changes"], in: "state.taskApprovalCard"))
        app.buttons["Request changes"].tap()
        let field = element("state.taskFeedback")
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        field.typeText("kept feedback")
        element("fixture.shrink").tap()
        XCTAssertTrue(element("conversation.composer").isHittable)
        XCTAssertTrue(reveal(app.buttons["Approve…"], in: "state.taskApprovalCard"))
        attachScreenshot(named: "fixture-bounded-plan-small")
        element("fixture.restore").tap()
        XCTAssertEqual(field.value as? String, "kept feedback")
    }

    private static let largestSize = "UICTContentSizeCategoryAccessibilityXXXL"

    private func launchFixture(_ fixture: FixtureID, contentSize: String? = nil, dark: Bool = false) {
        app.launchArguments = ["-fixture", fixture.rawValue]
        if dark { app.launchArguments.append("-fixture-dark") }
        if let contentSize {
            app.launchArguments += ["-UIPreferredContentSizeCategoryName", contentSize]
        }
        app.launch()
    }

    private func reveal(_ target: XCUIElement, in cardID: String) -> Bool {
        let card = app.scrollViews.containing(.any, identifier: cardID).firstMatch
        for _ in 0..<12 {
            if target.exists && target.isHittable { return true }
            let start = card.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.8))
            let end = card.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.2))
            start.press(forDuration: 0.05, thenDragTo: end)
        }
        return target.exists && target.isHittable
    }

    private func scrollFixtureShell(to target: XCUIElement) -> Bool {
        let shell = app.scrollViews.firstMatch
        guard shell.waitForExistence(timeout: 5) else { return false }
        for _ in 0..<8 {
            if target.exists && target.isHittable { return true }
            shell.swipeUp()
        }
        return target.exists
    }

    private func scrollTranscript(to target: XCUIElement) -> Bool {
        let transcript = app.scrollViews.element(boundBy: 1)
        guard transcript.waitForExistence(timeout: 5) else { return false }
        transcript.swipeDown()
        for _ in 0..<8 {
            if target.exists && target.isHittable { return true }
            transcript.swipeUp()
        }
        return target.exists
    }

    private func element(_ identifier: String) -> XCUIElement {
        app.descendants(matching: .any).matching(identifier: identifier).firstMatch
    }

    private func attachScreenshot(named name: String) {
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    private enum FixtureID: String {
        case catalog
        case normal
        case loading
        case empty
        case malformed
        case error
        case offline
        case cached
        case readOnly = "read-only"
        case boundedCard = "bounded-card"
        case list
    }
}
