import SwiftUI
import XCTest

@testable import PhoenixMobile

/// Selecting across the text blocks of an agent message in the transcript (REQ-IOS-010,
/// REQ-IOS-025, ADR-402).
@MainActor
final class TranscriptSelectionTests: XCTestCase {
    private var window: UIWindow?
    private var requests: [MarkdownNoteRequest] = []

    override func tearDown() {
        window?.isHidden = true
        window = nil
        super.tearDown()
    }

    private static let plan = """
        # Plan

        Ship the release on Friday, once it is green.

        - Tag it
        - Tell everyone

        ```
        ./dev.py prod deploy
        ```

        | Host | State |
        | --- | --- |
        | east | ready |

        <details><summary>Log</summary>

        Hidden words.

        </details>

        Last words.
        """

    private func message(_ id: String, _ content: [[String: Any]], type: String = "agent") throws -> Message {
        try JSONDecoder().decode(Message.self, from: JSONSerialization.data(withJSONObject: [
            "message_id": id, "sequence_id": 1, "message_type": type, "content": content,
        ]))
    }

    private func text(_ text: String) -> [String: Any] { ["type": "text", "text": text] }

    private func show(_ content: [[String: Any]]) throws -> (TranscriptCollectionController, TranscriptSelection) {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 844)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.makeKeyAndVisible()
        self.window = window
        var values = EnvironmentValues()
        values.markdownNotes = { [weak self] in self?.requests.append($0) }
        controller.update(
            messages: [try message("m-1", content)], toolIndex: [:], streamingText: "",
            streamingRequestId: nil, environment: TranscriptRowEnvironment(values: values, model: nil))
        spin(0.6)
        return (controller, try XCTUnwrap(controller.textSelection))
    }

    private func spin(_ seconds: TimeInterval = 0.2) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
        window?.rootViewController?.view.layoutIfNeeded()
    }

    private func all<T>(_ type: T.Type, in view: UIView? = nil) -> [T] {
        guard let view = view ?? window else { return [] }
        return (view as? T).map { [$0] } ?? view.subviews.flatMap { all(type, in: $0) }
    }

    /// The middle of a word that is drawn, in the transcript's coordinates.
    private func point(_ word: String, _ controller: TranscriptCollectionController) throws -> CGPoint {
        for view in all((any MarkdownTextSource).self) {
            for index in view.blockIndices {
                guard let (geometry, _) = view.geometry(ofBlock: index) else { continue }
                let range = (geometry.storage.string as NSString).range(of: word)
                guard range.length > 0, let rect = geometry.lineRects(of: range).first else { continue }
                return view.convert(CGPoint(x: rect.midX, y: rect.midY), to: controller.collectionView)
            }
        }
        throw XCTSkip("\(word) is not drawn")
    }

    private func select(
        _ from: String, _ to: String, _ controller: TranscriptCollectionController, _ selection: TranscriptSelection
    ) throws -> TranscriptSelectionView {
        let start = try point(from, controller), end = try point(to, controller)
        let view = try XCTUnwrap(selection.begin(at: start), "a selection begins at \(from)")
        view.press(.began, at: controller.collectionView.convert(start, to: view))
        view.press(.changed, at: controller.collectionView.convert(end, to: view))
        view.press(.ended, at: controller.collectionView.convert(end, to: view))
        return view
    }

    private func last() -> MarkdownSelection? {
        guard case .follow(let passage)? = requests.last else { return nil }
        return passage
    }

    func testASelectionRunsFromAHeadingThroughAListCodeAndATable() throws {
        let (controller, selection) = try show([text(Self.plan)])
        let view = try select("Plan", "everyone", controller, selection)
        let list = "Plan\n\nShip the release on Friday, once it is green.\n\nTag it\nTell everyone"
        XCTAssertEqual(last()?.text, list)
        XCTAssertEqual(last()?.start, MarkdownPoint(block: 0, offset: 0))
        XCTAssertEqual(last()?.end, MarkdownPoint(block: 3, offset: 13))
        XCTAssertGreaterThanOrEqual(view.selectionRects(for: MarkdownTextRange(view.selection)).count, 4)

        view.copy(nil)
        XCTAssertEqual(Clipboard.pasteboard.string, list)

        let whole = try select("Plan", "Last", controller, selection)
        whole.selectAll(nil)
        XCTAssertEqual(last()?.text, list
            + "\n\n./dev.py prod deploy\n\nHost\tState\neast\tready\n\nLog\n\nLast words.")
        XCTAssertFalse(whole.canPerformAction(#selector(UIResponderStandardEditActions.selectAll(_:)), withSender: nil))
    }

    /// A drag of either handle crosses blocks, and what it covers is what a note is on.
    func testAHandleMovesIntoAnotherBlock() throws {
        let (controller, selection) = try show([text(Self.plan)])
        let view = try select("release", "release", controller, selection)
        XCTAssertEqual(last()?.text, "release")
        let end = try XCTUnwrap(view.closestPosition(
            to: controller.collectionView.convert(try point("everyone", controller), to: view)))
        view.selectedTextRange = view.textRange(from: MarkdownTextPosition(view.selection.location), to: end)
        XCTAssertEqual(last()?.end.block, 3)
        XCTAssertTrue(try XCTUnwrap(last()).text.hasPrefix("release on Friday, once it is green.\n\nTag it\nTell "))
    }

    func testFingerUpIncludesTheLastMotionOfTheStartHandle() throws {
        let (controller, selection) = try show([text(Self.plan)])
        let view = try select("release", "release", controller, selection)
        let caret = view.caretRect(for: MarkdownTextPosition(view.selection.location))
        let start = CGPoint(x: caret.midX, y: caret.midY)
        let line = controller.collectionView.convert(try point("Ship", controller), to: view)
        let target = CGPoint(x: 0, y: line.y)
        view.beginDrag(at: start)
        view.drag(to: line)
        XCTAssertNotEqual(last()?.text, "Ship the release")
        view.endDrag(at: target)
        XCTAssertEqual(last()?.text, "Ship the release")
        XCTAssertEqual(last()?.start, MarkdownPoint(block: 1, offset: 0))
    }

    /// Touches off the handles go to the transcript: it scrolls, and links and buttons work.
    func testOnlyTheHandlesTakeTouches() throws {
        let (controller, selection) = try show([text(Self.plan)])
        let view = try select("Plan", "everyone", controller, selection)
        let middle = controller.collectionView.convert(try point("green", controller), to: view)
        XCTAssertNil(view.hitTest(middle, with: nil))
        let caret = view.caretRect(for: MarkdownTextPosition(NSMaxRange(view.selection)))
        XCTAssertNotNil(view.hitTest(CGPoint(x: caret.midX, y: caret.midY), with: nil))
    }

    /// A tool call drawn between two texts ends what can be selected; one that is not drawn
    /// there does not.
    func testASelectionStopsAtAToolCall() throws {
        let call: [String: Any] = ["type": "tool_use", "id": "t1", "name": "mystery", "input": ["a": "b"]]
        let content = JSONValue.array([text("One."), call, text("Two.\n\nThree.")].map {
            try! JSONDecoder().decode(JSONValue.self, from: JSONSerialization.data(withJSONObject: $0))
        })
        func texts(_ hides: Bool, _ block: Int) -> [String] {
            MarkdownMessageText(TranscriptSelection.run(content, hidesToolCalls: hides, around: block)).blocks.map(\.string)
        }
        XCTAssertEqual(texts(false, 0), ["One."])
        XCTAssertEqual(texts(false, 2), ["Two.", "Three."])
        XCTAssertEqual(texts(true, 0), ["One.", "Two.", "Three."])
    }

    /// The selection goes when its message's row does, and the blank dock with it.
    func testASelectionEndsWithItsText() throws {
        let (controller, selection) = try show([text(Self.plan)])
        _ = try select("Plan", "Friday", controller, selection)
        selection.end()
        guard case .cleared(let id, let block)? = requests.last else { return XCTFail("the dock is told") }
        XCTAssertEqual(id, "m-1")
        XCTAssertEqual(block, 0)
        XCTAssertNil(selection.current)
        XCTAssertTrue(all(TranscriptSelectionView.self).isEmpty)
    }

    /// Between two blocks there is nothing to select: a handle dragged there stays, and the
    /// dock is cleared by what it followed.
    func testTheSpaceBetweenBlocksIsNotSelectedByItself() throws {
        let (controller, selection) = try show([text(Self.plan)])
        let view = try select("Plan", "Plan", controller, selection)
        view.selectedTextRange = MarkdownTextRange(NSRange(location: 4, length: 2))
        XCTAssertEqual(view.selectedText, "Plan")
        view.selectedTextRange = nil
        guard case .cleared("m-1", 0)? = requests.last else { return XCTFail("the dock is told") }
    }

    func testFingerUpOnPinnedHandlePreservesOffscreenText() throws {
        let line = "first " + String(repeating: "word ", count: 60) + "last"
        let (controller, selection) = try show([text("```\n\(line)\n```")])
        let view = try select("first", "first", controller, selection)
        let caret = view.caretRect(for: MarkdownTextPosition(0))
        let scroll = try XCTUnwrap(view.wideBlock(at: CGPoint(x: caret.midX, y: caret.midY)))
        view.select(NSRange(location: 0, length: line.utf16.count))
        scroll.contentOffset.x = 300
        let clipped = view.caretRect(for: MarkdownTextPosition(0))
        let point = CGPoint(x: clipped.midX, y: clipped.midY)
        XCTAssertTrue(view.isOnHandle(point))
        XCTAssertEqual(view.selectedText, line)
        view.beginDrag(at: point)
        view.endDrag(at: point)
        XCTAssertEqual(view.selectedText, line)
    }

    /// With its text scrolled out of a wide block, a selection takes no touches there.
    func testAnEndOutOfSightHasNoHandle() throws {
        let (controller, selection) = try show([text("```\nfirst \(String(repeating: "word ", count: 60))\n```")])
        let view = try select("first", "first", controller, selection)
        let caret = view.caretRect(for: MarkdownTextPosition(0))
        XCTAssertTrue(view.isOnHandle(CGPoint(x: caret.midX, y: caret.midY)))
        let scroll = try XCTUnwrap(view.wideBlock(at: CGPoint(x: caret.midX, y: caret.midY)))
        scroll.contentOffset.x = 300
        XCTAssertEqual(view.selectedText, "first")
        let edge = view.caretRect(for: MarkdownTextPosition(0))
        XCTAssertFalse(view.isOnHandle(CGPoint(x: edge.midX, y: edge.midY)))
        XCTAssertTrue(view.selectionBounds.isNull)
        view.showMenu()
    }

    func testAPressOnTextWithNoWordSelectsACharacter() throws {
        let (controller, selection) = try show([text("```\n}\n```")])
        XCTAssertEqual(try select("}", "}", controller, selection).selectedText, "}")
    }

    /// A selection whose text is no longer drawn goes at the next layout.
    func testASelectionEndsWhenItsTextIsGone() throws {
        let (controller, selection) = try show([text("One.\n\nTwo.")])
        _ = try select("Two", "Two", controller, selection)
        var values = EnvironmentValues()
        values.markdownNotes = { _ in }
        controller.update(
            messages: [try message("m-1", [text("One.\n\nChanged.")])], toolIndex: [:], streamingText: "",
            streamingRequestId: nil, environment: TranscriptRowEnvironment(values: values, model: nil))
        spin(0.4)
        controller.collectionView.setNeedsLayout()
        spin()
        XCTAssertNil(selection.current)
    }

    /// The user's own messages are not selected in by the transcript.
    func testOnlyAgentTextIsSelectedByTheTranscript() throws {
        _ = try show([text("Words.")])
        XCTAssertEqual(all(MarkdownTextView.self).map(\.isSelectable), [false])
        XCTAssertEqual(all(MarkdownTextView.self).map(\.isUserInteractionEnabled), [false], "its own link gestures are off")
        XCTAssertEqual(all(MarkdownTextView.self).compactMap(\.sourceMessageID), ["m-1"])
    }

    /// Nothing is made for a selection until there is one.
    func testNothingIsAddedToARowBeforeAPress() throws {
        _ = try show([text(Self.plan)])
        XCTAssertTrue(all(TranscriptSelectionView.self).isEmpty)
    }
}
