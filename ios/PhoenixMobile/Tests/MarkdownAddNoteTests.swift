import SwiftUI
import XCTest

@testable import PhoenixMobile

/// REQ-IOS-025: Add note on a finalized agent message's text, in the edit menu and as
/// an accessibility action for the whole block.
@MainActor
final class MarkdownAddNoteTests: XCTestCase {
    private var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private func textViews(
        _ text: String = "Hello **world**.\n\nSecond paragraph.", addNote: ((MarkdownSelection) -> Void)?
    ) throws -> [MarkdownTextView] {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(text)])])
        return try drawn(AgentMessageView(messageID: "m-1", content: content), addNote)
    }

    private func drawn(
        _ root: some View, _ addNote: ((MarkdownSelection) -> Void)?, marks: [MarkdownAnnotationMark] = []
    ) throws -> [MarkdownTextView] {
        let view = root
            .environment(\.markdownAddNote, addNote)
            .environment(\.markdownAnnotationMarks, marks)
            .frame(width: 360)
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        window.rootViewController = UIHostingController(rootView: view)
        window.isHidden = false
        self.window = window
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return all(window).compactMap { $0 as? MarkdownTextView }
            .sorted { $0.convert($0.bounds, to: nil).minY < $1.convert($1.bounds, to: nil).minY }
    }

    func testEachBlockOffersAddNoteForItsWholeText() throws {
        var chosen: [MarkdownSelection] = []
        let views = try textViews { chosen.append($0) }
        XCTAssertEqual(views.count, 2)
        for view in views {
            let action = try XCTUnwrap(view.accessibilityCustomActions?.first { $0.name == "Add note" })
            XCTAssertTrue(action.actionHandler?(action) ?? false)
        }
        XCTAssertEqual(chosen.map(\.messageID), ["m-1", "m-1"])
        XCTAssertEqual(chosen.map(\.blockIndex), [0, 1])
        XCTAssertEqual(chosen.map(\.text), ["Hello world.", "Second paragraph."])
        XCTAssertEqual(chosen.map(\.range), [NSRange(location: 0, length: 12), NSRange(location: 0, length: 17)])
    }

    func testTheEditMenuOfASelectionLeadsWithAddNote() throws {
        let views = try textViews { _ in }
        let view = try XCTUnwrap(views.first)
        let menu = view.delegate?.textView?(view, editMenuForTextIn: NSRange(location: 6, length: 5), suggestedActions: [])
        XCTAssertEqual((menu?.children.first as? UIAction)?.title, "Add note")
    }

    func testNothingIsOfferedWhereNotesAreNot() throws {
        let views = try textViews(addNote: nil)
        let view = try XCTUnwrap(views.first)
        XCTAssertTrue(view.accessibilityCustomActions?.isEmpty ?? true)
        XCTAssertNil(view.delegate?.textView?(view, editMenuForTextIn: NSRange(location: 6, length: 5), suggestedActions: []))
    }

    /// A paragraph too long to be drawn whole is shown in part; its note is on all of it.
    func testTheNoteOfALongBlockIsOnAllOfIt() throws {
        let paragraph = (0..<800).map { "Word\($0)" }.joined(separator: " ")
        var chosen: [MarkdownSelection] = []
        let views = try textViews(paragraph) { chosen.append($0) }
        let view = try XCTUnwrap(views.first)
        XCTAssertLessThan(view.text.utf16.count, paragraph.utf16.count, "only a part is drawn")
        let action = try XCTUnwrap(view.accessibilityCustomActions?.first { $0.name == "Add note" })
        XCTAssertTrue(action.actionHandler?(action) ?? false)
        XCTAssertEqual(chosen.map(\.text), [paragraph])
        XCTAssertEqual(chosen.map(\.range), [NSRange(location: 0, length: paragraph.utf16.count)])
    }

    /// Text that still streams is not yet a message.
    func testStreamingTextOffersNoNote() throws {
        let views = try drawn(StreamingBubble(text: "Hello **world**, still coming.", requestID: "r-1")) { _ in }
        let view = try XCTUnwrap(views.first)
        XCTAssertTrue(view.accessibilityCustomActions?.isEmpty ?? true)
        XCTAssertNil(view.delegate?.textView?(view, editMenuForTextIn: NSRange(location: 0, length: 5), suggestedActions: []))
    }

    /// A short summary is spoken by its disclosure button, which offers its note.
    func testADisclosureSummarySpokenByItsButtonOffersItsNote() throws {
        var chosen: [MarkdownSelection] = []
        _ = try textViews("<details><summary>Release steps</summary>\n\nbody\n\n</details>") { chosen.append($0) }
        func elements(_ object: NSObject) -> [NSObject] {
            let children = (object as? UIView)?.subviews ?? []
            let own = (object.accessibilityElements as? [NSObject]) ?? []
            return [object] + (own + children).flatMap { elements($0) }
        }
        let button = try XCTUnwrap(elements(try XCTUnwrap(window)).first {
            $0.isAccessibilityElement && $0.accessibilityLabel == "Release steps"
        })
        let action = try XCTUnwrap(button.accessibilityCustomActions?.first { $0.name == "Add note" })
        if let handler = action.actionHandler { _ = handler(action) } else {
            _ = (action.target as? NSObject)?.perform(action.selector, with: action)
        }
        XCTAssertEqual(chosen.map(\.text), ["Release steps"])
        XCTAssertEqual(chosen.map(\.range), [NSRange(location: 0, length: 13)])
    }

    /// A table cell too long to be drawn whole is shown in part; its note is on all of it.
    func testTheNoteOfALongTableCellIsOnAllOfIt() throws {
        let cell = (0..<600).map { "Word\($0)" }.joined(separator: " ")
        var chosen: [MarkdownSelection] = []
        let views = try textViews("| Head |\n| --- |\n| \(cell) |") { chosen.append($0) }
        let view = try XCTUnwrap(views.first { $0.text.hasPrefix("Word0") })
        XCTAssertLessThan(view.text.utf16.count, cell.utf16.count, "only a part is drawn")
        let action = try XCTUnwrap(view.accessibilityCustomActions?.first { $0.name == "Add note" })
        XCTAssertTrue(action.actionHandler?(action) ?? false)
        XCTAssertEqual(chosen.map(\.text), [cell])
    }

    /// Text that is no block of the message, such as the Footnotes heading, offers no note.
    func testTextOutsideAnyBlockOffersNoNote() throws {
        let views = try textViews("A claim.[^1]\n\n[^1]: The source.") { _ in }
        let heading = try XCTUnwrap(views.first { $0.text == "Footnotes" })
        XCTAssertTrue(heading.accessibilityCustomActions?.isEmpty ?? true)
        let note = try XCTUnwrap(views.first { $0.text.contains("The source") })
        XCTAssertNotNil(note.accessibilityCustomActions?.first { $0.name == "Add note" }, "a footnote is a block")
    }

    /// REQ-IOS-025: each annotated passage is drawn highlighted, in its own message's
    /// block only, and the text is left as it was.
    func testAnnotatedPassagesAreHighlightedInTheirBlock() throws {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string("Hello **world**.\n\nSecond paragraph.")])])
        let marks = [
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 1, range: NSRange(location: 7, length: 9), number: 1),
            MarkdownAnnotationMark(messageID: "m-2", blockIndex: 0, range: NSRange(location: 0, length: 5), number: 2),
        ]
        let views = try drawn(AgentMessageView(messageID: "m-1", content: content), nil, marks: marks)
        XCTAssertEqual(views.count, 2)
        XCTAssertEqual(views[0].highlighted, [], "another message's passage")
        XCTAssertNil(views[0].highlightBounds)
        XCTAssertEqual(views[1].highlighted, [NSRange(location: 7, length: 9)])
        let word = try XCTUnwrap(views[1].position(from: views[1].beginningOfDocument, offset: 7)
            .flatMap { start in views[1].position(from: start, offset: 9).flatMap { views[1].textRange(from: start, to: $0) } })
        let expected = views[1].firstRect(for: word)
        let drawn = try XCTUnwrap(views[1].highlightBounds)
        XCTAssertEqual(drawn.minX, expected.minX, accuracy: 1)
        XCTAssertEqual(drawn.maxX, expected.maxX, accuracy: 1)
        XCTAssertEqual(views[1].text, "Second paragraph.")
        XCTAssertNil(views[1].textStorage.attribute(.backgroundColor, at: 7, effectiveRange: nil), "the text is not changed")
    }
}
