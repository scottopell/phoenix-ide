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

        let offline = element("fixture.catalog.offline")
        for _ in 0..<8 where !(offline.exists && offline.isHittable) { app.swipeUp() }
        offline.tap()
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

    func testStreamingTextIsShownAtOnce() {
        launchFixture(.normal)
        XCTAssertTrue(element("fixture.ready.normal").waitForExistence(timeout: 10))
        let text = app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH 'Streaming tail with fixed timing'")).firstMatch
        XCTAssertTrue(text.waitForExistence(timeout: 5))
    }

    func testScrollingUpPastTheStreamingTextStaysThere() {
        launchFixture(.normal)
        XCTAssertTrue(element("fixture.ready.normal").waitForExistence(timeout: 10))
        XCTAssertTrue(scrollTranscript(to: element("message.user")))
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        XCTAssertTrue(element("message.user").isHittable)
    }

    /// Patch results, each as the server sends it: three diffs and a failure, in each
    /// appearance, with the long one opened.
    func testPatchResultsCaptureEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.patch, dark: dark)
            XCTAssertTrue(element("fixture.ready.patch").waitForExistence(timeout: 10))
            let results = app.descendants(matching: .any).matching(identifier: "tool.patch.result")
            XCTAssertTrue(results.firstMatch.waitForExistence(timeout: 10))
            XCTAssertEqual(results.count, 3, "a card for each diff")
            XCTAssertTrue(element("tool.genericResult").exists, "the failed patch, as it is")
            attachScreenshot(named: "fixture-patch-\(name)")
            // The first of them, the small diff, above.
            app.swipeDown(velocity: .slow)
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            XCTAssertTrue(element("tool.patch.warning").exists, "the receipt's warning is shown")
            attachScreenshot(named: "fixture-patch-\(name)-top")
            let copy = app.buttons.matching(identifier: "tool.copy").firstMatch
            XCTAssertTrue(copy.exists, "the diff can be copied")
            XCTAssertGreaterThanOrEqual(copy.frame.height, 44)
            app.swipeUp(velocity: .slow)
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            let expand = element("tool.patch.expand")
            XCTAssertTrue(expand.exists)
            expand.tap()
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            app.swipeUp(velocity: .slow)
            RunLoop.current.run(until: Date().addingTimeInterval(0.5))
            attachScreenshot(named: "fixture-patch-\(name)-long")
        }
    }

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

    /// Right-to-left blocks beside left-to-right ones and code, in each appearance.
    func testRightToLeftMarkdownCapturesEachAppearance() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.markdown, ["-fixture-markdown-rtl"], dark: dark)
            XCTAssertTrue(element("fixture.ready.markdown").waitForExistence(timeout: 10))
            XCTAssertTrue(element("fixture.markdown.rtl").waitForExistence(timeout: 10))
            RunLoop.current.run(until: Date().addingTimeInterval(1))
            attachScreenshot(named: "fixture-markdown-rtl-\(name)")
            // The rest, on a small screen.
            app.scrollViews.firstMatch.swipeUp(velocity: .slow)
            RunLoop.current.run(until: Date().addingTimeInterval(1))
            attachScreenshot(named: "fixture-markdown-rtl-\(name)-below")
            let brightness = try averageBrightness(XCUIScreen.main.screenshot().image)
            XCTAssertEqual(brightness < 0.5, dark, "\(name) brightness \(brightness)")
        }
    }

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

    func testListScenarioCapturesEveryStateInEachAppearanceAndSize() throws {
        for (name, dark, size) in [
            ("light", false, nil), ("dark", true, nil), ("XXXL", false, Self.largestSize),
        ] as [(String, Bool, String?)] {
            app.terminate()
            launchFixture(.list, contentSize: size, dark: dark)
            let row = element("fixture.list.needs-you")
            XCTAssertTrue(row.waitForExistence(timeout: 10))
            XCTAssertEqual(row.label, "Needs you, Approve the migration plan")
            let unread = element("fixture.list.unread")
            for _ in 0..<6 where !unread.exists { app.swipeUp() }
            XCTAssertEqual(
                unread.label,
                "Idle, Unread with a merged pull request, New activity, PR 12345, merged")
            for _ in 0..<6 where !row.isHittable { app.swipeDown() }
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

    /// Both cards fit their limit restored and overflow it shrunk, so a wrapper
    /// that changes the view's identity when the fit changes loses what was entered.
    func testAnswersSurviveACardThatStopsFittingAndFitsAgain() {
        launchFixture(.boundedCard)
        enterQuestionAnswers()
        assertFits()
        shrink()
        assertOverflows()
        XCTAssertTrue(questionAnswersKept, "after shrinking")
        attachScreenshot(named: "fixture-bounded-question-small")
        restore()
        assertFits()
        XCTAssertTrue(questionAnswersKept, "after restoring")
    }

    func testFeedbackSurvivesACardThatStopsFittingAndFitsAgain() {
        launchFixture(.boundedCard)
        enterFeedback()
        assertFits()
        shrink()
        assertOverflows()
        XCTAssertTrue(feedbackKept, "after shrinking")
        attachScreenshot(named: "fixture-bounded-short-plan-small")
        restore()
        assertFits()
        XCTAssertTrue(feedbackKept, "after restoring")
    }

    /// The two tests above must be able to fail: the same steps in wrappers
    /// that change identity do lose the entries.
    func testSurvivalChecksDetectWrappersThatLoseEntries() {
        for wrapper in ["conditional", "fits"] {
            app.terminate()
            launchFixture(.boundedCard, wrapper: wrapper)
            enterQuestionAnswers()
            shrink()
            XCTAssertFalse(questionAnswersKept, wrapper)

            app.terminate()
            launchFixture(.boundedCard, wrapper: wrapper)
            enterFeedback()
            shrink()
            XCTAssertFalse(feedbackKept, wrapper)
        }
    }

    /// The last field sits at the bottom of a section taller than the card, so
    /// revealing the section instead of the field would leave it out of view.
    func testTheFocusedFieldStaysInsideTheCardWhenItShrinks() {
        launchFixture(.boundedCard)
        let other = app.buttons.matching(identifier: "Other…").element(boundBy: 3)
        XCTAssertTrue(reveal(other, in: "state.questionCard"))
        other.tap()
        let field = element("state.questionOther")
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        XCTAssertTrue(reveal(field, in: "state.questionCard"))
        field.tap()
        element("fixture.shrink").tap()
        let card = app.scrollViews.containing(.any, identifier: "state.questionCard").firstMatch
        var frames = (field: CGRect.zero, card: CGRect.zero)
        XCTAssertTrue(eventually {
            let cardFrame = card.frame
            frames = (field.frame, cardFrame)
            return frames.card.height <= 131
                && frames.field.minY >= frames.card.minY - 1
                && frames.field.maxY <= frames.card.maxY + 1
        }, "field \(frames.field) card \(frames.card)")
    }

    func testExpandedPlanAtTheLargestSizeScrollsToItsControls() {
        launchFixture(.boundedCard, contentSize: Self.largestSize)
        showCard("plan")
        let expand = app.buttons["Show full plan"]
        // The fixture's content height is zero until the plan has its own.
        XCTAssertTrue(eventually { self.cardHeights().content > 0 })
        XCTAssertTrue(reveal(expand, in: "state.taskApprovalCard"))
        let before = cardHeights().content
        expand.tap()
        XCTAssertTrue(eventually { self.cardHeights().content > before })
        shrink()
        assertOverflows()
        XCTAssertTrue(element("conversation.composer").isHittable)
        XCTAssertTrue(reveal(app.buttons["Approve…"], in: "state.taskApprovalCard"))
        attachScreenshot(named: "fixture-bounded-plan-XXXL")
    }

    // MARK: - Bounded card steps

    /// Tells a tap that did not land from a card that is not shown.
    private func showCard(_ name: String) {
        let button = element("fixture.card.\(name)")
        XCTAssertTrue(button.waitForExistence(timeout: 10))
        button.tap()
        let label = element("fixture.cardHeights")
        XCTAssertTrue(
            eventually { label.label.hasPrefix(name + " ") },
            "the tap on \(name) did not select it: \(label.label)")
    }

    private func enterQuestionAnswers() {
        showCard("question")
        let option = app.buttons["Only, The only choice"]
        XCTAssertTrue(
            option.waitForExistence(timeout: 5),
            "\(element("fixture.cardHeights").label)\n\(app.debugDescription)")
        option.tap()
        app.buttons["Other…"].tap()
        let field = element("state.questionOther")
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        field.typeText("kept words")
        hideKeyboard()
        XCTAssertTrue(questionAnswersKept, "before shrinking")
    }

    private var questionAnswersKept: Bool {
        let option = app.buttons["Only, The only choice"]
        let field = element("state.questionOther")
        return option.exists && option.isSelected
            && field.exists && field.value as? String == "kept words"
    }

    private func enterFeedback() {
        showCard("shortPlan")
        XCTAssertTrue(app.buttons["Request changes"].waitForExistence(timeout: 5))
        app.buttons["Request changes"].tap()
        let field = element("state.taskFeedback")
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        field.tap()
        field.typeText("kept feedback")
        hideKeyboard()
        XCTAssertTrue(feedbackKept, "before shrinking")
    }

    private var feedbackKept: Bool {
        let field = element("state.taskFeedback")
        return field.exists && field.value as? String == "kept feedback"
    }

    private func hideKeyboard() {
        element("fixture.hideKeyboard").tap()
        XCTAssertTrue(eventually { self.app.keyboards.count == 0 })
    }

    private func shrink() {
        element("fixture.shrink").tap()
        XCTAssertTrue(eventually { self.cardHeights().shown <= 131 })
    }

    private func restore() {
        element("fixture.restore").tap()
        XCTAssertTrue(eventually { self.cardHeights().shown > 131 })
    }

    private func cardHeights() -> (shown: Int, content: Int) {
        let shown = element("fixture.cardHeights").label
        let parts = (shown.split(separator: " ").last ?? "").split(separator: "/").compactMap { Int($0) }
        XCTAssertEqual(parts.count, 2, "unreadable heights: \(shown)")
        return parts.count == 2 ? (parts[0], parts[1]) : (0, 0)
    }

    private func assertFits(file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(eventually {
            let heights = self.cardHeights()
            return heights.content > 131 && abs(heights.shown - heights.content) <= 1
        }, "\(cardHeights())", file: file, line: line)
    }

    private func assertOverflows(file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(eventually {
            let heights = self.cardHeights()
            return heights.shown == 130 && heights.content > 131
        }, "\(cardHeights())", file: file, line: line)
    }

    /// Asks again for five seconds. An answer that is being read when they end is
    /// still taken: a slow machine can need that long to read a few frames once.
    private func eventually(_ condition: () -> Bool) -> Bool {
        let end = Date().addingTimeInterval(5)
        repeat {
            if condition() { return true }
            RunLoop.current.run(until: Date().addingTimeInterval(0.2))
        } while Date() < end
        return condition()
    }

    private static let largestSize = "UICTContentSizeCategoryAccessibilityXXXL"

    func testMarkdownCapturesInEachAppearanceAndSize() throws {
        for (name, arguments) in [
            ("light", []), ("dark", ["-fixture-dark"]),
            ("XXXL", ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityXXXL"]),
        ] {
            app.terminate()
            app.launchArguments = ["-fixture", FixtureID.markdown.rawValue] + arguments
            app.launch()
            XCTAssertTrue(element("fixture.ready.markdown").waitForExistence(timeout: 10))
            XCTAssertTrue(element("markdown.code").exists || name == "XXXL")
            for page in 1...(name == "XXXL" ? 14 : 6) {
                attachScreenshot(named: "fixture-markdown-\(name)-\(page)")
                app.swipeUp()
            }
        }
    }

    func testALongPressSelectsWithinABlock() {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").waitForExistence(timeout: 10))
        let paragraph = app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH 'First paragraph'")).firstMatch
        XCTAssertTrue(paragraph.waitForExistence(timeout: 5))
        paragraph.coordinate(withNormalizedOffset: CGVector(dx: 0.1, dy: 0.2)).press(forDuration: 1)
        XCTAssertTrue(app.menuItems["Copy"].waitForExistence(timeout: 5))
        attachScreenshot(named: "fixture-markdown-selection")
    }

    /// A marker is drawn beside the text that speaks it, and is no element itself.
    func testMarkersAreSpokenOnceWithTheirText() {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").waitForExistence(timeout: 10))
        let spoken = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label == 'Bullet'")).firstMatch
        XCTAssertTrue(spoken.waitForExistence(timeout: 5))
        let boxes = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label == 'Completed'")).firstMatch
        for _ in 0..<4 where !boxes.exists { app.swipeUp() }
        XCTAssertTrue(boxes.exists)
        let markers = ["\u{2022}", "\u{25E6}", "\u{25AA}", "1.", "3.", "4."]
        XCTAssertEqual(
            app.staticTexts.matching(NSPredicate(format: "label IN %@", markers)).count, 0,
            app.debugDescription)
        let images = ["square", "checkmark.square.fill"]
        XCTAssertEqual(
            app.images.matching(NSPredicate(format: "identifier IN %@", images)).count, 0,
            app.debugDescription)
    }

    /// What the query above counts, against what VoiceOver would stop at: the query
    /// also counts texts that are hidden from VoiceOver. The controls are a hidden
    /// text and a shown one. A stop is `label|value`, and a text has no value.
    func testVoiceOverStopsAtNoMarker() throws {
        launchFixture(.markdown, ["-fixture-spoken"])
        XCTAssertTrue(element("fixture.ready.markdown").waitForExistence(timeout: 10))
        element("fixture.spoken.read").tap()
        let panel = element("fixture.spoken")
        XCTAssertTrue(panel.waitForExistence(timeout: 5))
        let spoken = try XCTUnwrap(panel.value as? String).split(separator: "\n").map(String.init)
        let listed = { (text: String) in
            self.app.staticTexts.matching(NSPredicate(format: "label == %@", text)).count
        }
        let markers = ["\u{2022}", "\u{25E6}", "\u{25AA}", "1.", "3.", "4."]
        let counts = (markers + ["\u{2023}", "\u{2043}"]).map { "\($0)=\(listed($0))" }
        let report = "MARKERS listed \(counts) spoken \(spoken)"
        print(report)
        print(app.debugDescription)
        let attachment = XCTAttachment(string: report + "\n" + app.debugDescription)
        attachment.lifetime = .keepAlways
        add(attachment)
        XCTAssertTrue(spoken.contains("\u{2043}|"), "the shown control was not found: \(report)")
        XCTAssertFalse(spoken.contains("\u{2023}|"), "the hidden control was found: \(report)")
        XCTAssertTrue(spoken.contains { $0.hasPrefix("Bullet|control row") }, report)
        XCTAssertTrue(spoken.contains { $0.hasPrefix("Bullet|one") }, report)
        XCTAssertTrue(spoken.contains("3.|third"), report)
        let from = try XCTUnwrap(spoken.firstIndex { $0.hasPrefix("samples begin|") }, report)
        let to = try XCTUnwrap(spoken.firstIndex { $0.hasPrefix("samples end|") }, report)
        // All of it, so that neither a marker nor a task box can be a stop.
        XCTAssertEqual(Array(spoken[(from + 1)..<to]), [
            "Bullet|only|link", "Completed|done|link", "Not completed|open",
            "Bullet|part linked text", "linked||link", "Bullet|hard\u{23CE}break",
            "3.|third|link", "Quote|quoted|link", "|Plain|header", "|Go here|header",
            "here||link", "Bullet|",
            "|Name", "|Link", "Name|a", "Link, a|cell|link",
            "Name|b", "Link, b|go there now", "there||link", "Copy table|",
            "Bullet|H", "H|v", "Copy table|",
            "Summary of it|Collapsed", "See that first|Expanded", "that||link", "|shown",
            "Bullet|let a",
        ])
        for marker in markers { XCTAssertFalse(spoken.contains(marker + "|"), report) }
    }

    func testAWideTableScrollsToItsLastColumnWithoutMovingThePage() {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").waitForExistence(timeout: 10))
        let last = app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH 'Additional content'")).firstMatch
        for _ in 0..<8 where !(last.exists && last.frame.maxY < app.frame.maxY - 40) { app.swipeUp() }
        XCTAssertTrue(last.exists)
        attachScreenshot(named: "fixture-markdown-table-start")
        XCTAssertGreaterThan(last.frame.maxX, app.frame.maxX)
        let copy = element("markdown.copyTable").frame
        let top = last.frame.minY
        let y = last.frame.midY / app.frame.height
        let from = app.coordinate(withNormalizedOffset: CGVector(dx: 0.8, dy: y))
        let to = app.coordinate(withNormalizedOffset: CGVector(dx: 0.1, dy: y))
        for _ in 0..<3 where last.frame.maxX > app.frame.maxX { from.press(forDuration: 0.05, thenDragTo: to) }
        XCTAssertLessThanOrEqual(last.frame.maxX, app.frame.maxX)
        XCTAssertEqual(last.frame.minY, top, accuracy: 2, "the page moved")
        XCTAssertEqual(element("markdown.copyTable").frame.minX, copy.minX, accuracy: 2, "the page moved")
        attachScreenshot(named: "fixture-markdown-table-end")
    }

    func testADisclosureOpensAndCloses() {
        launchFixture(.markdown)
        XCTAssertTrue(element("fixture.ready.markdown").waitForExistence(timeout: 10))
        let button = app.buttons.matching(identifier: "markdown.disclosure").element(boundBy: 0)
        for _ in 0..<16 where !(button.exists && button.isHittable) { app.swipeUp() }
        XCTAssertTrue(button.isHittable)
        XCTAssertEqual(button.value as? String, "Collapsed")
        XCTAssertEqual(button.label, "Closed, with emphasis and code")
        XCTAssertGreaterThanOrEqual(button.frame.height, 44)
        let body = app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH 'Hidden until'")).firstMatch
        XCTAssertFalse(body.exists)
        attachScreenshot(named: "fixture-markdown-disclosure-closed")
        button.tap()
        XCTAssertTrue(body.waitForExistence(timeout: 5))
        XCTAssertEqual(button.value as? String, "Expanded")
        attachScreenshot(named: "fixture-markdown-disclosure-open")
        button.tap()
        XCTAssertTrue(body.waitForNonExistence(timeout: 5))
    }

    /// REQ-IOS-028 with real gestures: a reader who swipes up reads, and one who
    /// swipes back down to the tail, past it and bouncing back, follows again.
    func testASwipeBackToTheTailFollowsAgain() {
        launchFixture(.follow)
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let grow = element("fixture.follow.grow")
        let transcript = app.scrollViews.firstMatch
        let reply = element("message.streaming")
        XCTAssertTrue(reply.waitForExistence(timeout: 5))
        /// How far the reply's end is above the transcript's bottom edge, if drawn.
        func replyEndAbove() -> CGFloat? {
            reply.exists ? transcript.frame.maxY - reply.frame.maxY : nil
        }
        func growAndWait(_ times: Int) {
            for _ in 0..<times {
                grow.tap()
                RunLoop.current.run(until: Date().addingTimeInterval(0.4))
            }
        }

        growAndWait(3)
        // Above the frame's bottom by the transcript's padding and the safe area.
        let atTail = replyEndAbove() ?? .infinity
        XCTAssertLessThan(abs(atTail), 80, "followed at the start")

        // Back 250 points, slowly, to read: a message on screen stays where it is as
        // the reply grows.
        let from = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.4))
        from.press(forDuration: 0.1, thenDragTo: from.withOffset(CGVector(dx: 0, dy: 250)),
                   withVelocity: .slow, thenHoldForDuration: 0.3)
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
        let messages = app.descendants(matching: .any).matching(NSPredicate(format: "value BEGINSWITH 'Message '"))
        let read = messages.allElementsBoundByIndex.first { $0.isHittable }
        XCTAssertNotNil(read, "a message is on screen")
        let name = read?.value as? String ?? ""
        let place = read?.frame.minY ?? 0
        growAndWait(3)
        let again = app.descendants(matching: .any).matching(NSPredicate(format: "value == %@", name)).firstMatch
        XCTAssertTrue(again.exists, "the message read is still drawn")
        XCTAssertEqual(again.frame.minY, place, accuracy: 2, "not followed while reading")

        // Back down to the tail, fast enough to pass the end and bounce back.
        for _ in 0..<3 { transcript.swipeUp(velocity: .fast) }
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
        growAndWait(3)
        XCTAssertEqual(replyEndAbove() ?? .infinity, atTail, accuracy: 10, "followed again")
    }

    /// REQ-IOS-028: the scroll indicator dragged is the reader's gesture as a drag of the
    /// content is. Dragged up from the tail, the reader reads and is not followed.
    func testDraggingTheScrollIndicatorReads() {
        launchFixture(.follow)
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let grow = element("fixture.follow.grow")
        let transcript = app.scrollViews.firstMatch
        let reply = element("message.streaming")
        XCTAssertTrue(reply.waitForExistence(timeout: 5))
        func growAndWait(_ times: Int) {
            for _ in 0..<times {
                grow.tap()
                RunLoop.current.run(until: Date().addingTimeInterval(0.4))
            }
        }
        growAndWait(3)
        XCTAssertLessThan(abs(transcript.frame.maxY - reply.frame.maxY), 80, "followed at the start")

        // A short push past the end shows the indicator, at the right edge near the
        // bottom; held there it takes hold, and dragged up it moves the content toward its
        // start, where a drag of the content up would move it toward its end.
        //
        // The indicator fades soon after the push, and the time between two gestures here
        // is not bounded: on a slow machine the press can come after it, take the content
        // instead, and leave it at its end. Nothing in that try is the reader's (it stays
        // past the end), and nothing moves the transcript to its end again until the reply
        // grows, so a try that leaves the content at its end missed the indicator, and is
        // made again.
        let middle = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.6))
        let edge = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.97, dy: 0.9))
        var tries = 0
        func leftTheEnd() -> Bool { !(reply.exists && reply.frame.maxY < transcript.frame.maxY + 200) }
        repeat {
            tries += 1
            middle.press(forDuration: 0.05, thenDragTo: middle.withOffset(CGVector(dx: 0, dy: -30)),
                         withVelocity: .fast, thenHoldForDuration: 0)
            edge.press(forDuration: 0.5, thenDragTo: edge.withOffset(CGVector(dx: 0, dy: -150)),
                       withVelocity: .slow, thenHoldForDuration: 0.2)
            RunLoop.current.run(until: Date().addingTimeInterval(1.5))
        } while !leftTheEnd() && tries < 3
        XCTAssertTrue(leftTheEnd(), "moved toward the start, in \(tries) tries")
        let messages = app.descendants(matching: .any).matching(NSPredicate(format: "value BEGINSWITH 'Message '"))
        let read = messages.allElementsBoundByIndex.first { $0.isHittable }
        XCTAssertNotNil(read, "a message is on screen")
        let name = read?.value as? String ?? ""
        let place = read?.frame.minY ?? 0
        growAndWait(3)
        let again = app.descendants(matching: .any).matching(NSPredicate(format: "value == %@", name)).firstMatch
        XCTAssertTrue(again.exists, "the message read is still drawn")
        XCTAssertEqual(again.frame.minY, place, accuracy: 2, "not followed while reading")
        // A message that arrives is offered to a reader, and shown to a follower.
        element("fixture.follow.arrive").tap()
        XCTAssertTrue(element("transcript.newMessages").waitForExistence(timeout: 10), "offered")
        XCTAssertEqual(again.frame.minY, place, accuracy: 2, "nothing moved")
    }

    /// A conversation that opens with a tall queue, kept on disk, shows the reply and
    /// the queue below it at once, in each appearance.
    func testATallQueueAtLoadIsDrawn() throws {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.follow, ["-fixture-follow-queue", "40", "-fixture-follow-queue-at-load"], dark: dark)
            XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
            let last = app.descendants(matching: .any).matching(
                NSPredicate(format: "label CONTAINS 'queued 39'")).firstMatch
            XCTAssertTrue(last.waitForExistence(timeout: 10), "the last queued message is drawn")
            XCTAssertTrue(last.isHittable, "and on screen")
            attachScreenshot(named: "tall-queue-at-load-\(name)")
        }
    }

    /// REQ-IOS-028: a message that arrives while the reader reads moves nothing and is
    /// offered; the offer shows it, and coming back to the tail by hand clears it.
    func testAMessageThatArrivesWhileReadingIsOffered() {
        launchFixture(.follow)
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let arrive = element("fixture.follow.arrive")
        let offer = element("transcript.newMessages")
        let transcript = app.scrollViews.firstMatch
        XCTAssertTrue(transcript.waitForExistence(timeout: 5))

        var read = readUp(transcript)
        arrive.tap()
        if !offer.waitForExistence(timeout: 10) {
            // What is on screen instead: the control missing, or not in the tree.
            print("NOT OFFERED", read.element().frame, read.place, app.debugDescription)
        }
        XCTAssertTrue(offer.exists, "offered")
        XCTAssertEqual(read.element().frame.minY, read.place, accuracy: 2, "nothing moved")
        offer.tap()
        let arrived = app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH 'Arrived 1,'")).firstMatch
        XCTAssertTrue(arrived.waitForExistence(timeout: 10))
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        XCTAssertTrue(arrived.isHittable, "shown")
        XCTAssertFalse(offer.exists, "the offer goes once taken")

        read = readUp(transcript)
        arrive.tap()
        XCTAssertTrue(offer.waitForExistence(timeout: 10))
        for _ in 0..<3 { transcript.swipeUp(velocity: .fast) }
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
        XCTAssertFalse(offer.exists, "back at the tail by hand, the offer goes")
    }

    /// With the reply growing by itself: followed at the tail; a reader is offered the
    /// reply that arrives, and the reply finished in its place does not move.
    func testWhatArrivesByItselfIsFollowedOrOffered() {
        launchFixture(.follow, ["-fixture-follow-timer"])
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let transcript = app.scrollViews.firstMatch
        let reply = element("message.streaming")
        let offer = element("transcript.newMessages")
        XCTAssertTrue(reply.waitForExistence(timeout: 5))
        RunLoop.current.run(until: Date().addingTimeInterval(4))
        XCTAssertLessThan(abs(transcript.frame.maxY - reply.frame.maxY), 80, "followed")

        // Less than the reply's height, so that its start stays on screen.
        _ = readUp(transcript, by: 150)
        let text = app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH 'The reply starts here.'")).firstMatch
        XCTAssertTrue(text.exists, "the reply is on screen")
        let top = text.frame.minY
        XCTAssertFalse(offer.exists, "nothing has arrived yet")
        element("fixture.follow.arrive").tap()
        XCTAssertTrue(offer.waitForExistence(timeout: 10), "offered")
        let finished = app.descendants(matching: .any).matching(
            NSPredicate(format: "value BEGINSWITH 'Arrived 1,'")).firstMatch
        XCTAssertTrue(finished.exists, "the reply arrived as a message")
        XCTAssertEqual(finished.frame.minY, top, accuracy: 2, "in its place: nothing moved")
    }

    /// A finger held still at the tail while the reply grows is not reading: let go,
    /// the reply is followed again as it grows.
    func testAFingerHeldAtTheTailKeepsFollowing() {
        launchFixture(.follow, ["-fixture-follow-timer"])
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let transcript = app.scrollViews.firstMatch
        let reply = element("message.streaming")
        XCTAssertTrue(reply.waitForExistence(timeout: 5))
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
        let atTail = transcript.frame.maxY - reply.frame.maxY
        XCTAssertLessThan(abs(atTail), 80, "followed")
        // A short push past the end, then held while the reply grows by several lines.
        let from = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.6))
        from.press(forDuration: 0.1, thenDragTo: from.withOffset(CGVector(dx: 0, dy: -20)),
                   withVelocity: .slow, thenHoldForDuration: 3)
        // Looked at until it is followed, not once: a hosted runner can be slow to show
        // the next growth. A reader would never come back to the tail, as the reply keeps
        // growing away from it.
        let followed = eventually(within: 6) { abs(transcript.frame.maxY - reply.frame.maxY - atTail) <= 40 }
        if !followed { attachScreenshot(named: "held-finger-not-followed") }
        XCTAssertTrue(followed, "followed again as it grows: \(transcript.frame.maxY - reply.frame.maxY) vs \(atTail)")
        XCTAssertFalse(element("transcript.newMessages").exists)
    }

    /// Whether `condition` holds within `seconds`, looked at every quarter second.
    private func eventually(within seconds: TimeInterval, _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        repeat {
            if condition() { return true }
            RunLoop.current.run(until: Date().addingTimeInterval(0.25))
        } while Date() < deadline
        return condition()
    }

    /// The keyboard coming up while the reply is followed keeps its end in view.
    func testTheKeyboardComingUpKeepsFollowing() {
        launchFixture(.follow, ["-fixture-follow-timer"])
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let transcript = app.scrollViews.firstMatch
        let reply = element("message.streaming")
        XCTAssertTrue(reply.waitForExistence(timeout: 5))
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
        let atTail = transcript.frame.maxY - reply.frame.maxY
        XCTAssertLessThan(abs(atTail), 80, "followed")
        element("fixture.follow.field").tap()
        XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 5))
        let followed = eventually(within: 6) { abs(transcript.frame.maxY - reply.frame.maxY - atTail) <= 40 }
        if !followed { attachScreenshot(named: "keyboard-not-followed") }
        XCTAssertTrue(followed, "followed above the keyboard: \(transcript.frame.maxY - reply.frame.maxY) vs \(atTail)")
        XCTAssertFalse(element("transcript.newMessages").exists)
    }

    /// The keyboard going away keeps the reply followed. (A drag into the keyboard
    /// puts it away on a device; XCUITest's drags do not, so Return closes it here, and
    /// TranscriptFollowTests checks the transcript dismisses it interactively.)
    func testTheKeyboardGoingAwayKeepsFollowing() {
        launchFixture(.follow, ["-fixture-follow-timer"])
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let transcript = app.scrollViews.firstMatch
        let reply = element("message.streaming")
        XCTAssertTrue(reply.waitForExistence(timeout: 5))
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
        let atTail = transcript.frame.maxY - reply.frame.maxY
        let field = element("fixture.follow.field")
        field.tap()
        let keyboard = app.keyboards.firstMatch
        XCTAssertTrue(keyboard.waitForExistence(timeout: 5))
        XCTAssertTrue(eventually(within: 6) { abs(transcript.frame.maxY - reply.frame.maxY - atTail) <= 40 })
        field.typeText("\n")
        XCTAssertTrue(keyboard.waitForNonExistence(timeout: 5), "put away")
        let followed = eventually(within: 6) { abs(transcript.frame.maxY - reply.frame.maxY - atTail) <= 40 }
        if !followed { attachScreenshot(named: "not-followed-after-keyboard") }
        XCTAssertTrue(followed, "still followed: \(transcript.frame.maxY - reply.frame.maxY) vs \(atTail)")
    }

    /// With a queue taller than half the view, the reply's end is followed above it. A
    /// reader who drags down into the queue reads it, and is not pulled back. (The queue
    /// itself drifts down as the reply grows above it: tasks/42014.)
    func testDraggingIntoATallQueueReadsIt() {
        launchFixture(.follow, ["-fixture-follow-queue"])
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let transcript = app.scrollViews.firstMatch
        let grow = element("fixture.follow.grow")
        let queued = app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'queued '"))
        XCTAssertTrue(queued.firstMatch.waitForExistence(timeout: 10), "the queue is drawn")
        // Opened at the queue's end: back to the reply's end, which is then followed.
        let reply = element("message.streaming")
        XCTAssertTrue(reply.waitForExistence(timeout: 5))
        // The reply's frame is estimated until it is drawn: aim again until its end is
        // near the edge, where letting go follows it.
        for _ in 0..<4 {
            let distance = transcript.frame.maxY - reply.frame.maxY - 40
            guard abs(distance) > 30 else { break }
            dragBack(transcript, by: distance)
        }
        for _ in 0..<3 {
            grow.tap()
            RunLoop.current.run(until: Date().addingTimeInterval(0.4))
        }
        XCTAssertLessThan(abs(transcript.frame.maxY - reply.frame.maxY), 80, "the reply's end is followed")
        dragBack(transcript, by: -250)
        XCTAssertTrue(queued.allElementsBoundByIndex.contains { $0.isHittable }, "the queue is on screen")
        for _ in 0..<2 {
            grow.tap()
            RunLoop.current.run(until: Date().addingTimeInterval(0.4))
        }
        // Not pulled back: the reply's end stays well above the edge, the queue below it.
        XCTAssertGreaterThan(transcript.frame.maxY - reply.frame.maxY, 150, "not pulled back to the reply")
        // Reading, not following: what arrives is offered, not shown.
        element("fixture.follow.arrive").tap()
        XCTAssertTrue(element("transcript.newMessages").waitForExistence(timeout: 10), "reading: offered")
    }

    /// Opened at the end of a queue taller than half the view, the reply's end above the
    /// view: a short drag up inside the queue reads it, and is not taken to the reply.
    func testAShortDragInsideATallQueueStaysThere() {
        launchFixture(.follow, ["-fixture-follow-queue", "24"])
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let transcript = app.scrollViews.firstMatch
        let reply = element("message.streaming")
        let queued = app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH 'queued '"))
        XCTAssertTrue(queued.firstMatch.waitForExistence(timeout: 10), "the queue is drawn")
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        XCTAssertFalse(reply.exists && reply.isHittable, "the reply's end is above the view")
        dragBack(transcript, by: 150)
        let read = queued.allElementsBoundByIndex.first { $0.isHittable }
        XCTAssertNotNil(read, "still in the queue")
        let name = read?.label ?? ""
        let place = read?.frame.minY ?? 0
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        let again = queued.matching(NSPredicate(format: "label == %@", name)).firstMatch
        XCTAssertEqual(again.frame.minY, place, accuracy: 2, "left where it was let go")
        XCTAssertFalse(reply.exists && reply.isHittable, "not taken to the reply")
        element("fixture.follow.arrive").tap()
        XCTAssertTrue(element("transcript.newMessages").waitForExistence(timeout: 10), "reading: offered")
    }

    /// A message that does not end the reply lands above it. A reader inside the reply,
    /// its start above the view, should not be moved; today the reply moves.
    func testASteerAboveTheReplyLeavesTheReaderInPlace() {
        launchFixture(.follow)
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        let transcript = app.scrollViews.firstMatch
        let grow = element("fixture.follow.grow")
        // Taller than the view, so that the reader can be inside it.
        for _ in 0..<25 {
            grow.tap()
            RunLoop.current.run(until: Date().addingTimeInterval(0.15))
        }
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        dragBack(transcript, by: 150)
        let reply = app.descendants(matching: .any).matching(NSPredicate(
            format: "value BEGINSWITH 'The reply starts here.' OR label BEGINSWITH 'The reply starts here.'")).firstMatch
        XCTAssertTrue(reply.exists, "the reply is drawn")
        XCTAssertLessThan(reply.frame.minY, transcript.frame.minY, "the reader is inside the reply: its start is above the view")
        let top = reply.frame.minY
        element("fixture.follow.steer").tap()
        XCTAssertTrue(element("transcript.newMessages").waitForExistence(timeout: 10), "offered")
        RunLoop.current.run(until: Date().addingTimeInterval(1))
        XCTAssertEqual(reply.frame.minY, top, accuracy: 2, "the reply did not move: \(reply.frame.minY - top)")
    }

    /// REQ-IOS-028: a message that arrives during a reply is drawn below it, and once the
    /// reply ends, in sequence order: above the reply's message.
    func testAMessageThatArrivesDuringAReplyIsBelowItUntilItEnds() {
        launchFixture(.follow)
        XCTAssertTrue(element("fixture.ready.follow").waitForExistence(timeout: 10))
        element("fixture.follow.grow").tap()
        element("fixture.follow.steer").tap()
        let steer = app.descendants(matching: .any).matching(NSPredicate(
            format: "label CONTAINS 'Steered' OR value CONTAINS 'Steered'")).firstMatch
        let streaming = element("message.streaming")
        XCTAssertTrue(steer.waitForExistence(timeout: 5))
        XCTAssertTrue(streaming.exists)
        XCTAssertGreaterThan(steer.frame.minY, streaming.frame.minY, "below the reply while it streams")
        element("fixture.follow.arrive").tap()
        let arrived = app.descendants(matching: .any).matching(NSPredicate(
            format: "label BEGINSWITH 'Arrived' OR value BEGINSWITH 'Arrived'")).firstMatch
        XCTAssertTrue(arrived.waitForExistence(timeout: 5))
        RunLoop.current.run(until: Date().addingTimeInterval(0.5))
        XCTAssertLessThan(steer.frame.minY, arrived.frame.minY, "above the reply once it ended, in sequence order")
    }

    /// Drags the transcript back, slowly.
    private func dragBack(_ transcript: XCUIElement, by distance: CGFloat) {
        let from = transcript.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.4))
        from.press(forDuration: 0.1, thenDragTo: from.withOffset(CGVector(dx: 0, dy: distance)),
                   withVelocity: .slow, thenHoldForDuration: 0.3)
        RunLoop.current.run(until: Date().addingTimeInterval(1.5))
    }

    /// Drags the transcript back, slowly, and returns a message then on screen.
    private func readUp(
        _ transcript: XCUIElement, by distance: CGFloat = 250
    ) -> (element: () -> XCUIElement, place: CGFloat) {
        dragBack(transcript, by: distance)
        let messages = app.descendants(matching: .any).matching(NSPredicate(format: "value BEGINSWITH 'Message '"))
        let read = messages.allElementsBoundByIndex.first { $0.isHittable }
        XCTAssertNotNil(read, "a message is on screen")
        let name = read?.value as? String ?? ""
        let element = { self.app.descendants(matching: .any).matching(NSPredicate(format: "value == %@", name)).firstMatch }
        return (element, read?.frame.minY ?? 0)
    }

    /// REQ-IOS-025: Add note in the edit menu on agent text, and the dock it opens
    /// above the composer, empty and then with a note and the keyboard up, in each
    /// appearance. The screenshots are for review.
    func testAddingANoteFromAgentText() {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.notes, dark: dark)
            XCTAssertTrue(element("fixture.ready.notes").waitForExistence(timeout: 10))
            let paragraph = app.descendants(matching: .any).matching(
                NSPredicate(format: "value BEGINSWITH 'Ship the release'")).firstMatch
            XCTAssertTrue(paragraph.waitForExistence(timeout: 5))
            paragraph.coordinate(withNormalizedOffset: CGVector(dx: 0.15, dy: 0.25)).press(forDuration: 1)
            let addNote = app.menuItems["Add note"]
            XCTAssertTrue(addNote.waitForExistence(timeout: 5))
            attachScreenshot(named: "notes-\(name)-1-menu")

            addNote.tap()
            let dock = element("noteDock")
            XCTAssertTrue(dock.waitForExistence(timeout: 5))
            XCTAssertFalse(element("noteDock.add").isEnabled, "nothing to add yet")
            attachScreenshot(named: "notes-\(name)-2-dock-empty")

            let field = element("noteDock.note")
            field.tap()
            field.typeText("Friday is a holiday here; Monday instead?")
            XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 5))
            attachScreenshot(named: "notes-\(name)-3-dock-keyboard")
            XCTAssertTrue(element("noteDock.add").isEnabled)

            element("noteDock.add").tap()
            XCTAssertTrue(dock.waitForNonExistence(timeout: 5))
        }
    }

    /// REQ-IOS-025: annotated passages are highlighted, with their numbers after them,
    /// in each appearance. The screenshots are for review.
    func testAnnotatedPassagesShowTheirNumbers() {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.notes, ["-fixture-notes-marked"], dark: dark)
            XCTAssertTrue(element("fixture.ready.notes").waitForExistence(timeout: 10))
            let paragraph = app.descendants(matching: .any).matching(
                NSPredicate(format: "value BEGINSWITH 'Ship the release'")).firstMatch
            XCTAssertTrue(paragraph.waitForExistence(timeout: 5))
            attachScreenshot(named: "marks-\(name)")
        }
    }

    /// REQ-IOS-025: the note dock on a short and a long passage, empty and with a note
    /// typed, in each appearance. The screenshots are for review.
    func testTheDockOnShortAndLongPassages() {
        for (name, dark) in [("light", false), ("dark", true)] {
            for quote in ["short", "long"] {
                app.terminate()
                launchFixture(.notes, ["-fixture-notes-dock", quote], dark: dark)
                XCTAssertTrue(element("fixture.ready.notes").waitForExistence(timeout: 10))
                XCTAssertTrue(element("noteDock").waitForExistence(timeout: 5))
                XCTAssertFalse(element("noteDock.add").isEnabled, "nothing to add yet")
                attachScreenshot(named: "dock-\(name)-\(quote)-1-empty")
                let field = element("noteDock.note")
                field.tap()
                field.typeText("Friday is a holiday here; could we ship on Monday instead?")
                XCTAssertTrue(app.keyboards.firstMatch.waitForExistence(timeout: 5))
                XCTAssertTrue(element("noteDock.add").isEnabled)
                attachScreenshot(named: "dock-\(name)-\(quote)-2-keyboard")
            }
        }
    }

    /// REQ-IOS-025: the chip opens the notes; a removed row stays as a placeholder that
    /// a repeated tap does nothing to; a note opens with its note editable; a jump to a
    /// passage that is gone keeps the sheet open, and one that is here closes it.
    func testTheNotesSheet() {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.notes, ["-fixture-notes-marked", "-fixture-notes-missing"], dark: dark)
            XCTAssertTrue(element("fixture.ready.notes").waitForExistence(timeout: 10))
            let chip = element("annotations.chip")
            XCTAssertTrue(chip.waitForExistence(timeout: 5))
            XCTAssertTrue(chip.label.contains("4 notes"), chip.label)
            XCTAssertGreaterThanOrEqual(chip.frame.height, 44)
            attachScreenshot(named: "sheet-\(name)-1-chip")

            chip.tap()
            XCTAssertTrue(element("annotations.done").waitForExistence(timeout: 5))
            XCTAssertTrue(element("annotations.open.1").waitForExistence(timeout: 5))
            attachScreenshot(named: "sheet-\(name)-2-list")

            let remove = element("annotations.remove.2")
            XCTAssertTrue(remove.exists)
            XCTAssertGreaterThanOrEqual(min(remove.frame.width, remove.frame.height), 44)
            // Where the button was, not the button: a repeated tap lands on what replaced it.
            let point = app.coordinate(withNormalizedOffset: .zero)
                .withOffset(CGVector(dx: remove.frame.midX, dy: remove.frame.midY))
            let below = element("annotations.open.3").frame
            point.tap()
            XCTAssertTrue(element("annotations.placeholder.2").waitForExistence(timeout: 5))
            XCTAssertEqual(element("annotations.open.3").frame.minY, below.minY, accuracy: 0.5, "the rows below stay in place")
            point.tap()
            XCTAssertTrue(element("annotations.open.1").exists && element("annotations.open.3").exists, "a repeated tap removes nothing")
            attachScreenshot(named: "sheet-\(name)-3-removed")

            element("annotations.open.1").tap()
            let note = element("annotation.note")
            XCTAssertTrue(note.waitForExistence(timeout: 5))
            note.tap()
            note.typeText(" Check the tag.")
            attachScreenshot(named: "sheet-\(name)-4-open")
            app.navigationBars.buttons.element(boundBy: 0).tap()
            XCTAssertTrue(element("annotations.open.1").waitForExistence(timeout: 5))
            XCTAssertTrue(element("annotations.open.1").label.contains("Check the tag."))

            element("annotations.jump.4").tap()
            XCTAssertTrue(app.staticTexts["This passage is no longer in the conversation."].waitForExistence(timeout: 5))
            XCTAssertTrue(element("annotations.done").exists, "the sheet stays open")
            attachScreenshot(named: "sheet-\(name)-5-unavailable")

            element("annotations.jump.3").tap()
            XCTAssertTrue(element("annotations.done").waitForNonExistence(timeout: 5), "the sheet closes")
            XCTAssertTrue(chip.label.contains("3 notes"), chip.label)
            attachScreenshot(named: "sheet-\(name)-6-jumped")
        }
    }

    /// A jump to a passage in a table row the transcript does not draw keeps the sheet
    /// open and says so, in each appearance.
    func testAJumpIntoATableRowThatIsNotDrawnSaysSo() {
        for (name, dark) in [("light", false), ("dark", true)] {
            app.terminate()
            launchFixture(.notes, ["-fixture-notes-table"], dark: dark)
            XCTAssertTrue(element("fixture.ready.notes").waitForExistence(timeout: 10))
            let chip = element("annotations.chip")
            XCTAssertTrue(chip.waitForExistence(timeout: 5))
            chip.tap()
            XCTAssertTrue(element("annotations.jump.1").waitForExistence(timeout: 5))
            element("annotations.jump.1").tap()
            XCTAssertTrue(app.staticTexts["This passage is in a part of the table that is not shown."]
                .waitForExistence(timeout: 5))
            XCTAssertTrue(element("annotations.done").exists, "the sheet stays open")
            attachScreenshot(named: "jump-table-not-shown-\(name)")
        }
    }

    /// A jump to a passage inside a collapsed disclosure opens it and shows the passage.
    func testAJumpIntoACollapsedDisclosureShowsThePassage() {
        launchFixture(.notes, ["-fixture-notes-disclosure"])
        XCTAssertTrue(element("fixture.ready.notes").waitForExistence(timeout: 10))
        let hidden = app.descendants(matching: .any).matching(NSPredicate(format: "value BEGINSWITH 'Keep the old build'")).firstMatch
        XCTAssertFalse(hidden.exists, "collapsed")
        element("annotations.chip").tap()
        XCTAssertTrue(element("annotations.jump.1").waitForExistence(timeout: 5))
        element("annotations.jump.1").tap()
        XCTAssertTrue(element("annotations.done").waitForNonExistence(timeout: 5))
        XCTAssertTrue(hidden.waitForExistence(timeout: 5))
        XCTAssertTrue(hidden.isHittable, "in view")
        attachScreenshot(named: "jump-into-disclosure")
    }

    private func launchFixture(
        _ fixture: FixtureID, _ arguments: [String] = [], contentSize: String? = nil, dark: Bool = false, wrapper: String? = nil
    ) {
        app.launchArguments = ["-fixture", fixture.rawValue] + arguments
        if dark { app.launchArguments.append("-fixture-dark") }
        if let wrapper { app.launchArguments += ["-fixture-wrapper", wrapper] }
        if let contentSize {
            app.launchArguments += ["-UIPreferredContentSizeCategoryName", contentSize]
        }
        app.launch()
    }

    private func reveal(_ target: XCUIElement, in cardID: String) -> Bool {
        let card = app.scrollViews.containing(.any, identifier: cardID).firstMatch
        // Not at the edge: on iOS 26 a drag there takes hold of the scroll indicator
        // once it shows, and takes the content back.
        for _ in 0..<12 {
            if target.exists && target.isHittable { return true }
            let start = card.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.8))
            let end = card.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.2))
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
        case markdown
        case follow
        case notes
        case patch
        case readFile = "read-file"
        case images
    }
}
