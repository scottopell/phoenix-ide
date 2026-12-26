import Accessibility
import SwiftUI
import XCTest

@testable import PhoenixMobile

/// REQ-IOS-025: Add note on a finalized agent message's text, in the edit menu and as
/// an accessibility action for the whole block.
@MainActor
final class MarkdownAddNoteTests: XCTestCase {
    private var window: UIWindow?

    /// SwiftUI builds no accessibility elements in a process that nothing inspects:
    /// on, as for an assistive client, while each test runs.
    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled")
        else { return nil }
        return (
            unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
            unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()
    private var previousAutomation: Int32 = 0

    override func setUp() async throws {
        previousAutomation = Self.automation?.get() ?? 0
        Self.automation?.set(1)
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
        Self.automation?.set(previousAutomation)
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
            .environment(\.markdownNotes, addNote.map { add in { if case .add(let selection) = $0 { add(selection) } } })
            .environment(\.markdownAnnotationMarks, marks)
            .environment(TranscriptRowState())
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

    /// The accessibility element that matches. SwiftUI makes its elements when they are
    /// first asked for, on a later pass of the run loop on a simulator, so it asks again.
    private func accessible(_ matches: (NSObject) -> Bool) -> NSObject? {
        func elements(_ object: NSObject) -> [NSObject] {
            let children = (object as? UIView)?.subviews ?? []
            var own = (object.accessibilityElements as? [NSObject]) ?? []
            let count = object.accessibilityElementCount()
            if own.isEmpty, count != NSNotFound, count > 0 {
                own = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
            }
            return [object] + (own + children).flatMap { elements($0) }
        }
        for _ in 0..<20 {
            if let window, let found = elements(window).first(where: { $0.isAccessibilityElement && matches($0) }) { return found }
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        return nil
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
        XCTAssertEqual(chosen.map(\.start.block), [0, 1])
        XCTAssertEqual(chosen.map(\.text), ["Hello world.", "Second paragraph."])
        XCTAssertEqual(chosen.map(\.start.offset), [0, 0])
        XCTAssertEqual(chosen.map(\.end), [MarkdownPoint(block: 0, offset: 12), MarkdownPoint(block: 1, offset: 17)])
    }

    func testTheEditMenuOfASelectionLeadsWithAddNote() throws {
        let views = try textViews { _ in }
        let view = try XCTUnwrap(views.first)
        let menu = view.delegate?.textView?(view, editMenuForTextIn: NSRange(location: 6, length: 5), suggestedActions: [])
        XCTAssertEqual((menu?.children.first as? UIAction)?.title, "Add note")
    }

    /// REQ-IOS-025: a selection is reported for the dock to follow, and its clearing too.
    func testASelectionIsReportedAndItsClearing() throws {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string("Hello **world**.")])])
        var requests: [MarkdownNoteRequest] = []
        let root = AgentMessageView(messageID: "m-1", content: content)
            .environment(\.markdownNotes, { requests.append($0) })
            .environment(TranscriptRowState())
            .frame(width: 360)
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        window.rootViewController = UIHostingController(rootView: root)
        window.isHidden = false
        self.window = window
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let view = try XCTUnwrap(all(window).compactMap { $0 as? MarkdownTextView }.first)
        view.selectedRange = NSRange(location: 6, length: 5)
        view.delegate?.textViewDidChangeSelection?(view)
        guard case .follow(let selection) = requests.last else { return XCTFail("\(requests)") }
        XCTAssertEqual(selection.text, "world")
        XCTAssertEqual([selection.start.offset, selection.end.offset], [6, 11])
        // A tap elsewhere clears the selection by taking first responder away.
        view.resigned()
        XCTAssertEqual(requests.last, .cleared(messageID: "m-1", blockIndex: 0))
        let count = requests.count
        view.selectedRange = NSRange(location: 3, length: 0)
        view.delegate?.textViewDidChangeSelection?(view)
        XCTAssertEqual(requests.count, count, "an empty selection the reader did not make is not reported")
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
        XCTAssertEqual(chosen.map { [$0.start.offset, $0.end.offset] }, [[0, paragraph.utf16.count]])
    }

    /// Text that still streams is not yet a message.
    func testStreamingTextOffersNoNote() throws {
        let views = try drawn(StreamingBubble(text: "Hello **world**, still coming.", requestID: "r-1", stream: MarkdownStream())) { _ in }
        let view = try XCTUnwrap(views.first)
        XCTAssertTrue(view.accessibilityCustomActions?.isEmpty ?? true)
        XCTAssertNil(view.delegate?.textView?(view, editMenuForTextIn: NSRange(location: 0, length: 5), suggestedActions: []))
    }

    /// A short summary is spoken by its disclosure button, which offers its note.
    func testADisclosureSummarySpokenByItsButtonOffersItsNote() throws {
        var chosen: [MarkdownSelection] = []
        _ = try textViews("<details><summary>Release steps</summary>\n\nbody\n\n</details>") { chosen.append($0) }
        let button = try XCTUnwrap(accessible { $0.accessibilityLabel == "Release steps" })
        let action = try XCTUnwrap(button.accessibilityCustomActions?.first { $0.name == "Add note" })
        if let handler = action.actionHandler { _ = handler(action) } else {
            _ = (action.target as? NSObject)?.perform(action.selector, with: action)
        }
        XCTAssertEqual(chosen.map(\.text), ["Release steps"])
        XCTAssertEqual(chosen.map { [$0.start.offset, $0.end.offset] }, [[0, 13]])
    }

    /// A table cell too long to be drawn whole is shown in part; its note is on all of it.
    func testTheNoteOfALongTableCellIsOnAllOfIt() throws {
        let cell = (0..<600).map { "Word\($0)" }.joined(separator: " ")
        var chosen: [MarkdownSelection] = []
        _ = try textViews("| Head |\n| --- |\n| \(cell) |") { chosen.append($0) }
        let view = try XCTUnwrap(tableCells().first { $0.string.hasPrefix("Word0") })
        XCTAssertLessThan(view.string.utf16.count, cell.utf16.count, "only a part is drawn")
        let element = try XCTUnwrap(view.spokenElements.first)
        let action = try XCTUnwrap(element.accessibilityCustomActions?.first { $0.name == "Add note" })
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
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 1, range: NSRange(location: 7, length: 9), number: 1, note: "a", quotation: "paragraph"),
            MarkdownAnnotationMark(messageID: "m-2", blockIndex: 0, range: NSRange(location: 0, length: 5), number: 2, note: "b", quotation: "Hello"),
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

    /// Every glyph's drawn rect in a text view.
    private func glyphRects(_ view: MarkdownTextView) -> [CGRect] { glyphRects(view.geometry) }

    /// Every glyph's drawn rect in a laid-out text.
    private func glyphRects(_ geometry: MarkdownTextGeometry) -> [CGRect] {
        let layout = geometry.layout
        return (0..<layout.numberOfGlyphs).compactMap { glyph in
            let character = layout.characterIndexForGlyph(at: glyph)
            let scalar = (geometry.storage.string as NSString).character(at: character)
            guard let unicode = UnicodeScalar(scalar), !CharacterSet.whitespacesAndNewlines.contains(unicode) else { return nil }
            return inked(geometry, character)
        }
    }

    /// A character's rect without the room made after it.
    private func inked(_ view: MarkdownTextView, _ character: Int) -> CGRect { inked(view.geometry, character) }

    private func inked(_ geometry: MarkdownTextGeometry, _ character: Int) -> CGRect {
        var rect = geometry.rect(of: NSRange(location: character, length: 1))
        // The room is on the glyph's right, in either direction.
        rect.size.width -= geometry.storage.attribute(.kern, at: character, effectiveRange: nil) as? CGFloat ?? 0
        return rect
    }

    /// The drawn cells of the tables in the window.
    private func tableCells() -> [MarkdownTableCellText] {
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return window.map { all($0).compactMap { $0 as? MarkdownTableCanvasView }.flatMap(\.cells) } ?? []
    }

    /// REQ-IOS-025: each passage's number is drawn after it, in room made in the line,
    /// covering no text, with every number where passages end together; VoiceOver
    /// speaks each number with its note.
    func testNumbersAreDrawnBesideTheirPassagesWithoutCoveringText() throws {
        let paragraph = "Ship the release on Friday at noon, after the migration has run on staging, and keep the old build for a day."
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(paragraph)])])
        let text = paragraph as NSString
        let marks = [
            // Mid-line, two on one line, and two that end together.
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 0, range: text.range(of: "release"), number: 1, note: "Which release?", quotation: "release"),
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 0, range: text.range(of: "Friday"), number: 2, note: "A holiday.", quotation: "Friday"),
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 0, range: text.range(of: "noon"), number: 3, note: "Too early.", quotation: "noon"),
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 0, range: text.range(of: "at noon"), number: 4, note: "Time zone?", quotation: "at noon"),
        ]
        let views = try drawn(AgentMessageView(messageID: "m-1", content: content), nil, marks: marks)
        let view = try XCTUnwrap(views.first)
        view.layoutIfNeeded()
        XCTAssertEqual(view.text, paragraph, "the text is not changed")
        XCTAssertEqual(view.badges.map(\.numbers), [[1], [2], [3, 4]])
        let frames = view.badgeFrames
        XCTAssertEqual(frames.count, 3)
        let glyphs = glyphRects(view)
        for frame in frames {
            XCTAssertTrue(view.bounds.contains(frame), "\(frame) inside \(view.bounds)")
            for glyph in glyphs { XCTAssertFalse(frame.insetBy(dx: 0.5, dy: 0.5).intersects(glyph), "\(frame) covers \(glyph)") }
        }
        for (first, second) in zip(frames, frames.dropFirst()) { XCTAssertFalse(first.intersects(second)) }
        // Each number follows its passage on the same line.
        for (badge, frame) in zip(view.badges, frames) {
            let end = inked(view, badge.end)
            XCTAssertEqual(frame.midY, end.midY, accuracy: 4)
            XCTAssertGreaterThanOrEqual(frame.minX, end.maxX - 0.5)
            XCTAssertLessThanOrEqual(frame.minX, end.maxX + MarkdownAnnotationBadge.spacing + 0.5)
        }
        let spoken = view.accessibilityCustomContent.map { "\($0.label): \($0.value)" }
        XCTAssertEqual(spoken, ["Note 1: Which release?", "Note 2: A holiday.", "Note 3: Too early.", "Note 4: Time zone?"])
        XCTAssertTrue(view.accessibilityCustomContent.allSatisfy { $0.importance == .high })
    }

    /// Wherever the lines break, a number stays inside the view and covers no text.
    func testNumbersCoverNoTextAtAnyWidth() throws {
        let paragraph = "Ship the release on Friday at noon, after the migration has run on staging, and keep the old build for a day."
        let text = paragraph as NSString
        let words = paragraph.split(separator: " ").map(String.init)
        let marks = words.enumerated().map { index, word in
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 0, range: text.range(of: word), number: index + 1, note: word, quotation: word)
        }
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(paragraph)])])
        for width in stride(from: 160, through: 360, by: 25) {
            let views = try drawn(AgentMessageView(messageID: "m-1", content: content).frame(width: CGFloat(width)), nil, marks: marks)
            let view = try XCTUnwrap(views.first)
            view.layoutIfNeeded()
            let glyphs = glyphRects(view)
            XCTAssertEqual(view.badgeFrames.count, view.badges.count)
            for frame in view.badgeFrames {
                XCTAssertTrue(view.bounds.insetBy(dx: -0.5, dy: -0.5).contains(frame), "width \(width): \(frame) inside \(view.bounds)")
                for glyph in glyphs where frame.insetBy(dx: 0.5, dy: 0.5).intersects(glyph) {
                    XCTFail("width \(width): \(frame) covers \(glyph)")
                }
            }
        }
    }

    /// A passage that is no longer the text at its range is drawn nowhere.
    func testAPassageThatNoLongerMatchesIsNotDrawn() throws {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string("Second paragraph.")])])
        let marks = [MarkdownAnnotationMark(
            messageID: "m-1", blockIndex: 0, range: NSRange(location: 7, length: 9), number: 1, note: "a", quotation: "sentence!")]
        let views = try drawn(AgentMessageView(messageID: "m-1", content: content), nil, marks: marks)
        let view = try XCTUnwrap(views.first)
        view.layoutIfNeeded()
        XCTAssertEqual(view.highlighted, [])
        XCTAssertEqual(view.badges, [])
        XCTAssertEqual(view.text, "Second paragraph.")
    }

    /// A short summary is spoken by its disclosure button, which speaks its notes too.
    func testADisclosureSummarySpokenByItsButtonSpeaksItsNotes() throws {
        let marks = [MarkdownAnnotationMark(
            messageID: "m-1", blockIndex: 0, range: NSRange(location: 0, length: 7), number: 5,
            note: "Which steps?", quotation: "Release")]
        _ = try drawn(AgentMessageView(
            messageID: "m-1", content: .array([.object(["type": .string("text"), "text": .string("<details><summary>Release steps</summary>\n\nbody\n\n</details>")])])),
            nil, marks: marks)
        let button = try XCTUnwrap(accessible { $0.accessibilityLabel == "Release steps" })
        // SwiftUI's element answers the selector without the Swift protocol.
        let notes = button.value(forKey: "accessibilityCustomContent") as? [AXCustomContent] ?? []
        XCTAssertEqual(notes.map { "\($0.label): \($0.value)" }, ["Note 5: Which steps?"])
    }

    /// In a table cell, room is made for each number in the cell's line, and the cell is
    /// sized with it: numbers cover no text, inside the cell.
    func testNumbersInATableCellCoverNoTextAndStayInTheCell() throws {
        let cell = "Ship the release on Friday at noon after the migration has run on staging"
        let text = cell as NSString
        let words = cell.split(separator: " ").map(String.init)
        let marks = words.enumerated().map { index, word in
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 1, range: text.range(of: word), number: index + 1, note: word, quotation: word)
        }
        _ = try drawn(AgentMessageView(
            messageID: "m-1", content: .array([.object(["type": .string("text"), "text": .string("| When |\n| --- |\n| \(cell) |")])])),
            nil, marks: marks)
        let view = try XCTUnwrap(tableCells().first { $0.string == cell })
        let canvas = try XCTUnwrap(view.canvas)
        canvas.layoutIfNeeded()
        // Repeated words share their first occurrence's badge.
        XCTAssertEqual(view.badges.count, Set(marks.map(\.range.location)).count)
        XCTAssertEqual(canvas.badgeFrames.count, view.badges.count)
        let used = view.geometry.layout.usedRect(for: view.geometry.container)
        XCTAssertLessThanOrEqual(used.maxY, view.frame.height + 0.5, "no line is cut off")
        let glyphs = glyphRects(view.geometry)
        for frame in canvas.badgeFrames {
            XCTAssertTrue(view.frame.insetBy(dx: -0.5, dy: -0.5).contains(frame), "\(frame) inside \(view.frame)")
            for glyph in glyphs where frame.insetBy(dx: 0.5, dy: 0.5).intersects(glyph) { XCTFail("\(frame) covers \(glyph)") }
        }
    }

    /// A short summary with a link is spoken by its button, which speaks every note on
    /// it; its link speaks none twice.
    func testASummaryWithALinkSpeaksItsNotesOnItsButton() throws {
        let summary = "c [d](https://x.y/a) e"
        let marks = [MarkdownAnnotationMark(
            messageID: "m-1", blockIndex: 0, range: NSRange(location: 4, length: 1), number: 1, note: "on e", quotation: "e")]
        let views = try drawn(AgentMessageView(
            messageID: "m-1", content: .array([.object(["type": .string("text"), "text": .string("<details><summary>\(summary)</summary>\n\nbody\n\n</details>")])])),
            nil, marks: marks)
        let button = try XCTUnwrap(accessible { $0.accessibilityLabel == "c d e" })
        let notes = button.value(forKey: "accessibilityCustomContent") as? [AXCustomContent] ?? []
        XCTAssertEqual(notes.map { "\($0.label): \($0.value)" }, ["Note 1: on e"])
        let text = try XCTUnwrap(views.first { $0.text == "c d e" })
        XCTAssertEqual(text.accessibilityCustomContent.count, 0, "spoken once, by the button")
    }

    /// Many passages ending together share one short badge; VoiceOver speaks them all.
    func testManyNumbersOnOneCharacterMakeOneShortBadge() throws {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string("Ship it.")])])
        let marks = (1...50).map {
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 0, range: NSRange(location: 5, length: 2), number: $0, note: "n\($0)", quotation: "it")
        }
        let views = try drawn(AgentMessageView(messageID: "m-1", content: content), nil, marks: marks)
        let view = try XCTUnwrap(views.first)
        view.layoutIfNeeded()
        XCTAssertEqual(view.badges.map(\.label), ["1+49"])
        XCTAssertLessThan(try XCTUnwrap(view.badgeFrames.first).width, 60)
        XCTAssertEqual(view.accessibilityCustomContent.count, 50)
    }

    /// In a right-to-left paragraph a number goes before its passage as it is read, on
    /// the right of its first character, in room made there, and covers no text.
    func testNumbersInARightToLeftParagraphGoOnItsSide() throws {
        let paragraph = "שלום עולם"
        let text = paragraph as NSString
        let marks = ["שלום", "עולם"].enumerated().map { index, word in
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 0, range: text.range(of: word), number: index + 1, note: word, quotation: word)
        }
        let views = try drawn(AgentMessageView(
            messageID: "m-1", content: .array([.object(["type": .string("text"), "text": .string(paragraph)])])), nil, marks: marks)
        let view = try XCTUnwrap(views.first)
        view.layoutIfNeeded()
        XCTAssertEqual(view.badges.count, 2)
        // Hebrew glyphs' bounding rects are wider than what they draw and overlap their
        // neighbours, so the room is measured from where the glyphs are placed: in a
        // right-to-left run, a character's advance ends where the one before it begins,
        // and the room made after it is the last part of that advance.
        let layout = view.layoutManager
        func x(_ character: Int) -> CGFloat {
            let glyph = layout.glyphIndexForCharacter(at: character)
            return layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).minX
                + layout.location(forGlyphAt: glyph).x + view.textContainerInset.left
        }
        let used = layout.lineFragmentUsedRect(forGlyphAt: 0, effectiveRange: nil)
        for (first, second) in zip(view.badgeFrames, view.badgeFrames.dropFirst()) { XCTAssertFalse(first.intersects(second)) }
        for (badge, frame) in zip(view.badges, view.badgeFrames) {
            XCTAssertTrue(view.bounds.insetBy(dx: -0.5, dy: -0.5).contains(frame), "\(frame) inside \(view.bounds)")
            let roomEnd = badge.end > 0 ? x(badge.end - 1) : used.maxX + view.textContainerInset.left
            let room = view.textStorage.attribute(.kern, at: badge.end, effectiveRange: nil) as? CGFloat ?? 0
            XCTAssertGreaterThanOrEqual(frame.minX, roomEnd - room - 0.5, "\(frame) after the character's own advance")
            XCTAssertLessThanOrEqual(frame.maxX, roomEnd + 0.5, "\(frame) before the next glyph")
            XCTAssertTrue(badge.isRightToLeft)
            XCTAssertEqual(badge.end, text.range(of: badge.notes[0]).location, "at the passage's first character")
            XCTAssertGreaterThan(frame.minX, x(badge.end), "on the right of its first character, before it as it is read")
        }
    }

    /// A jump to a passage far along a wide code block scrolls the block to it.
    func testAJumpScrollsAWideCodeBlockToThePassage() throws {
        // Wider than the view, and short enough to be drawn whole.
        let line = (0..<40).map { "word\($0)" }.joined(separator: "_") + "_target"
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string("```\n\(line)\n```")])])
        let range = (line as NSString).range(of: "target")
        let jump = MarkdownJump(messageID: "m-1", blockIndex: 0, range: range)
        let views = try drawn(AgentMessageView(messageID: "m-1", content: content).environment(\.markdownJump, jump), nil)
        let code = try XCTUnwrap(views.first)
        var wide: UIScrollView?
        var view = code.superview
        while let current = view {
            if let scroll = current as? UIScrollView, scroll.contentSize.width > scroll.bounds.width { wide = scroll; break }
            view = current.superview
        }
        let block = try XCTUnwrap(wide, "the code block scrolls sideways")
        XCTAssertEqual(code.text, line, "drawn whole")
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
        let passage = code.convert(code.rect(of: range), to: block)
        XCTAssertTrue(block.bounds.contains(passage), "\(passage) in view of \(block.bounds)")
    }

    /// A jump to a passage beyond what the transcript draws of a long block opens its
    /// Show all sheet.
    func testAJumpPastTheDrawnPartOfABlockOpensShowAll() throws {
        let paragraph = (0..<800).map { "Word\($0)" }.joined(separator: " ")
        let range = (paragraph as NSString).range(of: "Word799")
        let jump = MarkdownJump(messageID: "m-1", blockIndex: 0, range: range)
        MarkdownShowAllRequest.shared.jump = nil
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(paragraph)])])
        let views = try drawn(AgentMessageView(messageID: "m-1", content: content).environment(\.markdownJump, jump), nil)
        XCTAssertLessThan(try XCTUnwrap(views.first).text.utf16.count, NSMaxRange(range), "beyond what is drawn")
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        XCTAssertNil(MarkdownShowAllRequest.shared.jump, "taken by its Show all")
        let sheet = try XCTUnwrap(window?.rootViewController?.presentedViewController, "which is shown")
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let full = try XCTUnwrap(all(sheet.view).compactMap { $0 as? MarkdownTextView }.first { $0.isScrollEnabled })
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        let passage = full.rect(of: range)
        XCTAssertGreaterThan(full.contentOffset.y, 0, "scrolled to the passage")
        XCTAssertTrue(full.bounds.intersects(passage), "\(passage) in view of \(full.bounds)")
    }

    /// A jump is acted on once: a block drawn again, as when its disclosure closes and
    /// opens, does not open Show all again.
    func testAJumpIsActedOnOnce() throws {
        let paragraph = (0..<800).map { "Word\($0)" }.joined(separator: " ")
        let jump = MarkdownJump(messageID: "m-1", blockIndex: 0, range: (paragraph as NSString).range(of: "Word799"))
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(paragraph)])])
        MarkdownShowAllRequest.shared.jump = nil
        _ = try drawn(AgentMessageView(messageID: "m-1", content: content).environment(\.markdownJump, jump), nil)
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        XCTAssertNotNil(window?.rootViewController?.presentedViewController, "the first time")
        window?.isHidden = true
        window = nil
        _ = try drawn(AgentMessageView(messageID: "m-1", content: content).environment(\.markdownJump, jump), nil)
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        XCTAssertNil(MarkdownShowAllRequest.shared.jump)
        XCTAssertNil(window?.rootViewController?.presentedViewController, "not again")
    }
}
