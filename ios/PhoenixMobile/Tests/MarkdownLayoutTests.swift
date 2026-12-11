import SwiftUI
import XCTest
@testable import PhoenixMobile

/// Hosted layout, delegate and counter tests of the Markdown views.
@MainActor
final class MarkdownLayoutTests: XCTestCase {
    private let widths: [CGFloat] = [320, 390, 1024]
    private let sizes: [DynamicTypeSize] = [.large, .accessibility5]

    /// Every structure, in one message.
    private let source = """
        # Heading one

        A paragraph with **bold**, _emphasis_, `code`, ~~struck~~ and a \
        [link](https://example.com), long enough to wrap at every width that is tested here, twice.

        - item
          - nested
        - [x] done

        3. third

           second paragraph

        > quote **bold**
        >
        > > nested

        ---

        ```swift
        let a = 1
        let b = 2
        ```

        <div>raw</div>

        עברית עם English ומילים

        note[^1]

        [^1]: The note.
        """

    private func content(_ source: String) -> MarkdownContent {
        MarkdownMessage.contents([(0, source)])[0]
    }

    private final class Host {
        let window: UIWindow
        let controller: UIHostingController<AnyView>
        private let width: CGFloat
        private let size: DynamicTypeSize

        private static func sized(_ view: some View, _ width: CGFloat, _ size: DynamicTypeSize) -> AnyView {
            AnyView(view
                .frame(width: width, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
                .environment(\.dynamicTypeSize, size))
        }

        func update(_ view: some View) {
            controller.rootView = Self.sized(view, width, size)
            settle()
        }

        init(_ view: some View, width: CGFloat, size: DynamicTypeSize = .large) {
            self.width = width
            self.size = size
            controller = UIHostingController(rootView: Self.sized(view, width, size))
            controller.safeAreaRegions = []
            let height = controller.sizeThatFits(in: CGSize(width: width, height: 1_000_000)).height
            window = UIWindow(frame: CGRect(x: 0, y: 0, width: width, height: max(height, 1)))
            // Without a scene, a hosted view does not process later updates.
            window.windowScene = UIApplication.shared.connectedScenes.lazy
                .compactMap { $0 as? UIWindowScene }.first
            window.rootViewController = controller
            window.isHidden = false
            controller.view.frame = window.bounds
            settle()
        }

        func settle() {
            for _ in 0..<4 {
                controller.view.layoutIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.02))
            }
        }

        private func views(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { views($0) } }

        var textViews: [MarkdownTextView] { views(controller.view).compactMap { $0 as? MarkdownTextView } }

        /// The drawn cells of every table.
        var tableCells: [MarkdownTableCellText] {
            views(controller.view).compactMap { $0 as? MarkdownTableCanvasView }.flatMap(\.cells)
        }

        var scrollViews: [UIScrollView] {
            views(controller.view).compactMap { $0 as? UIScrollView }
                .filter { !($0 is UITextView) }
        }
    }

    // MARK: - Layout

    func testEveryTextViewIsAsTallAsItsTextAndInsideTheWidth() {
        for width in widths {
            for size in sizes {
                let host = Host(MarkdownView(content: content(source)), width: width, size: size)
                XCTAssertGreaterThan(host.textViews.count, 12)
                for view in host.textViews {
                    let name = "\(view.text.prefix(20)) at \(width) \(size)"
                    view.layoutManager.ensureLayout(for: view.textContainer)
                    let used = view.layoutManager.usedRect(for: view.textContainer)
                    XCTAssertEqual(view.bounds.height, used.height, accuracy: 1, name)
                    let frame = view.convert(view.bounds, to: host.controller.view)
                    if view.text.contains("let a") { continue }
                    XCTAssertGreaterThanOrEqual(frame.minX, -0.5, name)
                    XCTAssertLessThanOrEqual(frame.maxX, width + 0.5, name)
                    XCTAssertGreaterThan(frame.width, 20, name)
                }
            }
        }
    }

    func testTextViewsShowExactlyTheParsedText() {
        let host = Host(MarkdownView(content: content(source)), width: 390)
        let shown = host.textViews.map(\.text!).filter { $0 != "Footnotes" }
        let parsed = content(source).rows.flatMap(\.texts).map(\.string)
        XCTAssertEqual(shown.sorted(), parsed.sorted())
        for view in host.textViews {
            XCTAssertFalse(view.isEditable)
            XCTAssertTrue(view.isSelectable)
            XCTAssertNil(view.textLayoutManager, "TextKit 1")
            XCTAssertEqual(view.dataDetectorTypes, [])
            let all = NSRange(location: 0, length: view.attributedText.length)
            view.attributedText.enumerateAttributes(in: all) { attributes, _, _ in
                XCTAssertNil(attributes[.attachment])
                XCTAssertNil(attributes[NSAttributedString.Key("NSImageURL")])
            }
        }
    }

    func testALongCodeLineScrollsInsideItsBox() throws {
        let line = String(repeating: "x", count: 20_000)
        let host = Host(MarkdownView(content: content("```\n\(line)\n```")), width: 320)
        let scroll = try XCTUnwrap(host.scrollViews.first)
        XCTAssertLessThanOrEqual(scroll.bounds.width, 320)
        XCTAssertGreaterThan(scroll.contentSize.width, 1_000)
        let shown = try XCTUnwrap(host.textViews.first)
        XCTAssertLessThanOrEqual(shown.bounds.width, MarkdownBounds.size + 20)
        XCTAssertTrue(line.hasPrefix(shown.text))
        XCTAssertEqual(
            host.controller.sizeThatFits(in: CGSize(width: 320, height: 1_000_000)).width, 320,
            accuracy: 1)
    }

    func testCodeSizeMatchesItsLayout() {
        for source in ["a", "a\nb\n\nc", "\tx\n\t\ty", "名前 = 1\nlet a = 2", "👩‍👩‍👧 x", ""] {
            for size in sizes {
                let metrics = MarkdownMetrics(size, legibility: nil)
                let text = MarkdownText(string: source, spans: [], blockIndex: 0)
                let claimed = MarkdownCodeSize.size(source, metrics)
                let laidOut = MarkdownLayout.measure(
                    MarkdownTextCache.attributed(text, MarkdownRole(kind: .code), metrics),
                    width: 100_000)
                XCTAssertGreaterThanOrEqual(claimed.width + 0.5, laidOut.width, source)
                if !source.isEmpty {
                    XCTAssertEqual(claimed.height, laidOut.height, accuracy: 1, source)
                }
            }
        }
    }

    /// Every line end TextKit knows, in a view of the claimed size.
    func testNoLineEndOrFormFeedHidesText() throws {
        for end in ["\n", "\u{B}", "\u{C}", "\r", "\r\n", "\u{85}", "\u{2028}", "\u{2029}"] {
            let string = "one\(end)two\(end)three"
            for kind in [MarkdownRole.Kind.code, .body] {
                let text = MarkdownText(string: string, spans: [], blockIndex: 0)
                let metrics = MarkdownMetrics(.large, legibility: nil)
                let role = MarkdownRole(kind: kind)
                let size = kind == .code
                    ? MarkdownCodeSize.size(string, metrics)
                    : MarkdownTextCache.size(text, role, metrics, width: 300)
                let host = Host(
                    SelectableTextBlock(text: text, role: role, sizing: .fixed(size)), width: 320)
                let view = try XCTUnwrap(host.textViews.first)
                let name = "\(kind) \(string.unicodeScalars.map { String($0.value, radix: 16) })"
                let layout = view.layoutManager
                layout.ensureLayout(for: view.textContainer)
                XCTAssertEqual(
                    NSMaxRange(layout.glyphRange(for: view.textContainer)), layout.numberOfGlyphs, name)
                let last = layout.glyphIndexForCharacter(at: string.utf16.count - 1)
                let rect = layout.boundingRect(
                    forGlyphRange: NSRange(location: last, length: 1), in: view.textContainer)
                XCTAssertGreaterThan(rect.width, 1, name)
                XCTAssertLessThanOrEqual(rect.maxY, view.bounds.height + 1, name)
                XCTAssertLessThanOrEqual(rect.maxX, view.bounds.width + 1, name)
            }
        }
    }

    /// A paragraph's direction is its first strong character's, as with the web's
    /// `dir="auto"`.
    func testADirectionIsTheFirstStrongCharacters() {
        XCTAssertEqual(MarkdownTextCache.writingDirection("שלום עולם"), .rightToLeft)
        XCTAssertEqual(MarkdownTextCache.writingDirection("مرحبا"), .rightToLeft)
        XCTAssertEqual(MarkdownTextCache.writingDirection("12. «שלום» abc"), .rightToLeft)
        XCTAssertEqual(MarkdownTextCache.writingDirection("abc שלום"), .leftToRight)
        XCTAssertEqual(MarkdownTextCache.writingDirection("日本語 שלום"), .leftToRight)
        XCTAssertEqual(MarkdownTextCache.writingDirection("\u{200F}abc"), .rightToLeft)
        XCTAssertEqual(MarkdownTextCache.writingDirection("12 + 3"), .natural)
        // A combining mark is not strong, whatever its script: the letter after it is.
        XCTAssertEqual(MarkdownTextCache.writingDirection("\u{064E} abc"), .leftToRight)
        XCTAssertEqual(MarkdownTextCache.writingDirection("\u{05B8} שלום"), .rightToLeft)
        // A strong character that is not a letter.
        XCTAssertEqual(MarkdownTextCache.writingDirection("\u{2801} שלום"), .leftToRight)
        // What an isolate holds is passed over.
        XCTAssertEqual(MarkdownTextCache.writingDirection("\u{2067}שלום\u{2069} abc"), .leftToRight)
        XCTAssertEqual(MarkdownTextCache.writingDirection("\u{2068}abc\u{2069} שלום"), .rightToLeft)
    }

    /// A long tail, drawn while it streams, is laid out in the direction the finished
    /// text view gives it.
    func testALongTailHasTheDirectionOfTheFinishedText() {
        XCTAssertEqual(MarkdownTailText.layoutDirection(MarkdownText(string: "שלום"), MarkdownRole(kind: .body)), .rightToLeft)
        XCTAssertEqual(MarkdownTailText.layoutDirection(MarkdownText(string: "abc"), MarkdownRole(kind: .body)), .leftToRight)
        XCTAssertEqual(MarkdownTailText.layoutDirection(MarkdownText(string: "שלום"), MarkdownRole(kind: .code)), .leftToRight)
        XCTAssertNil(MarkdownTailText.layoutDirection(MarkdownText(string: "12"), MarkdownRole(kind: .body)))
    }

    /// Right-to-left paragraphs, headings, list items and table cells are drawn against
    /// the right edge, and left-to-right ones against the left.
    func testRightToLeftBlocksAreDrawnAgainstTheRightEdge() throws {
        let source = """
        שלום עולם

        Hello world

        # כותרת

        - פריט ברשימה

        שלום and some English

        English and then שלום

        | שם | name |
        |---|---|
        | שלום | hello |
        """
        let host = Host(
            MarkdownView(content: content(source)).environment(\.markdownMessageID, "m-1"), width: 390)
        var seen: [String: CGFloat] = [:]
        for view in host.textViews {
            let rect = view.rect(of: NSRange(location: 0, length: (view.text as NSString).length))
            let fromLeft = rect.minX - view.textContainerInset.left
            let fromRight = view.bounds.width - view.textContainerInset.right - rect.maxX
            let rightToLeft = MarkdownTextCache.writingDirection(view.text) == .rightToLeft
            seen[view.text] = rightToLeft ? fromRight : fromLeft
            XCTAssertLessThan(rightToLeft ? fromRight : fromLeft, 6, "\(view.text) against its edge")
            if view.bounds.width - rect.width > 40 {
                XCTAssertGreaterThan(rightToLeft ? fromLeft : fromRight, 20, "\(view.text) not against the other")
            }
        }
        for cell in host.tableCells {
            let rect = cell.geometry.rect(of: NSRange(location: 0, length: cell.length))
            let fromLeft = rect.minX - cell.frame.minX
            let fromRight = cell.frame.maxX - rect.maxX
            let rightToLeft = MarkdownTextCache.writingDirection(cell.string) == .rightToLeft
            seen[cell.string] = rightToLeft ? fromRight : fromLeft
            XCTAssertLessThan(rightToLeft ? fromRight : fromLeft, 6, "\(cell.string) against its edge")
        }
        for text in ["שלום עולם", "Hello world", "כותרת", "פריט ברשימה", "שלום and some English",
                     "English and then שלום", "שלום", "hello"] {
            XCTAssertNotNil(seen[text], "\(text) drawn: \(seen.keys)")
        }
    }

    func testMeasuredWidthIsTheLinesAndNotTheContainer() {
        let metrics = MarkdownMetrics(.large, legibility: nil)
        for string in ["שלום עולם", "مرحبا", "abc", "abc\nשלום"] {
            let size = MarkdownTextCache.size(
                MarkdownText(string: string), MarkdownRole(kind: .cell), metrics, width: 1_000_000)
            XCTAssertGreaterThan(size.width, 10, string)
            XCTAssertLessThan(size.width, 200, string)
        }
    }

    // MARK: - Bounds

    func testLongTextsAreDrawnUpToABoundAndShownWhole() throws {
        let words = String(repeating: "word and more ", count: 4_000)
        let lines = (0..<3_000).map { "line \($0)" }.joined(separator: "\n")
        let wide = String(repeating: "日本語", count: 5_000)
        let unbroken = String(repeating: "x", count: 20_000)
        for size in sizes {
            let metrics = MarkdownMetrics(size, legibility: nil)
            for kind in [MarkdownRole.Kind.body, .heading(1), .code] {
                let role = MarkdownRole(kind: kind)
                for string in [words, lines, wide, unbroken] {
                    let text = MarkdownText(string: string, spans: [], blockIndex: 7)
                    let name = "\(kind) \(size) \(string.prefix(6))"
                    let shown = try XCTUnwrap(MarkdownBounds.prefix(text, role, metrics), name)
                    XCTAssertEqual(shown.blockIndex, 7)
                    XCTAssertTrue(string.hasPrefix(shown.string), name)
                    let drawn = kind == .code
                        ? MarkdownCodeSize.size(shown.string, metrics)
                        : MarkdownTextCache.size(shown, role, metrics, width: 276)
                    XCTAssertLessThanOrEqual(max(drawn.width, drawn.height) * 3, 16_384, name)
                    XCTAssertGreaterThan(shown.string.utf16.count, 50, name)
                }
            }
        }
        let host = Host(
            SelectableTextBlock(
                text: MarkdownText(string: lines), role: MarkdownRole(kind: .code), sizing: .scrolls)
                .frame(height: 600),
            width: 390)
        let view = try XCTUnwrap(host.textViews.first)
        XCTAssertEqual(view.text, lines)
        XCTAssertTrue(view.isScrollEnabled)
        XCTAssertEqual(view.bounds.height, 600, accuracy: 1)
        XCTAssertGreaterThan(view.contentSize.height, 600)
    }

    func testABoundedTextKeepsItsSpansAndWholeCharacters() throws {
        let metrics = MarkdownMetrics(.large, legibility: nil)
        let role = MarkdownRole(kind: .code)
        let family = "👩‍👩‍👧"
        let string = String(repeating: family, count: 2_000)
        let length = string.utf16.count
        let shown = try XCTUnwrap(MarkdownBounds.prefix(
            MarkdownText(string: string, spans: [
                .init(range: NSRange(location: 0, length: length), style: .strong, target: nil),
                .init(range: NSRange(location: length - 1, length: 1), style: .code, target: nil),
            ]),
            role, metrics))
        XCTAssertEqual(shown.string.utf16.count % family.utf16.count, 0)
        XCTAssertEqual(shown.spans.map(\.style), [.strong])
        XCTAssertEqual(shown.spans[0].range, NSRange(location: 0, length: shown.string.utf16.count))
        XCTAssertNil(MarkdownBounds.prefix(MarkdownText(string: "short"), role, metrics))
        let fits = String(repeating: "let a = 1\n", count: 20)
        XCTAssertNil(MarkdownBounds.prefix(MarkdownText(string: fits), role, metrics))
    }

    func testDeepNestingKeepsTextVisible() throws {
        let source = (0..<30).map { String(repeating: "  ", count: $0) + "- l\($0)q" }
            .joined(separator: "\n")
        let host = Host(MarkdownView(content: content(source)), width: 320, size: .accessibility5)
        for view in host.textViews { XCTAssertGreaterThan(view.bounds.width, 10, view.text) }
        XCTAssertEqual(host.textViews.count, 30)
    }

    // MARK: - Counters

    func testWarmRowsNeitherParseNorBuildNorMeasure() {
        let sources = (0..<400).map { "Paragraph \($0) with **bold** and `code`.\n\n- item \($0)" }
        let contents = { sources.map { MarkdownMessage.contents([(0, $0)])[0] } }
        let view = { VStack { ForEach(Array(contents().enumerated()), id: \.offset) { _, content in
            MarkdownView(content: content)
        } } }
        _ = Host(view(), width: 390)
        let before = (
            MarkdownMessage.parseCount, MarkdownTextCache.buildCount, MarkdownTextCache.measureCount)
        _ = Host(view(), width: 390)
        XCTAssertEqual(MarkdownMessage.parseCount, before.0)
        XCTAssertEqual(MarkdownTextCache.buildCount, before.1)
        XCTAssertEqual(MarkdownTextCache.measureCount, before.2)
    }

    func testALongCodeBlockIsNeverMeasured() throws {
        let code = (0..<1_000).map { "let value\($0) = compute(\($0), with: \"fifty characters\")" }
            .joined(separator: "\n")
        XCTAssertGreaterThan(code.count, 50_000)
        let content = content("```swift\n\(code)\n```")
        let before = MarkdownTextCache.measureCount
        let host = Host(MarkdownView(content: content), width: 390)
        XCTAssertEqual(MarkdownTextCache.measureCount, before)
        let limit = 3_500 / MarkdownCodeSize.lineHeight(MarkdownMetrics(.large, legibility: nil))
        XCTAssertEqual(try XCTUnwrap(host.textViews.first).text.split(separator: "\n").count, Int(limit))
        XCTAssertTrue(code.hasPrefix(try XCTUnwrap(host.textViews.first).text))
    }

    func testCachedHeightsFollowWidthSizeAndLegibility() {
        let text = content("word word word word word word word word word word").rows[0].texts[0]
        let role = MarkdownRole(kind: .body)
        func height(_ width: CGFloat, _ size: DynamicTypeSize, _ weight: LegibilityWeight?) -> CGFloat {
            MarkdownTextCache.size(
                text, role, MarkdownMetrics(size, legibility: weight), width: width).height
        }
        XCTAssertGreaterThan(height(100, .large, nil), height(390, .large, nil))
        XCTAssertGreaterThan(height(390, .accessibility5, nil), height(390, .large, nil))
        XCTAssertGreaterThanOrEqual(height(100, .large, .bold), height(100, .large, nil))
        let font = role.font(MarkdownMetrics(.large, legibility: .bold))
        XCTAssertNotEqual(font, role.font(MarkdownMetrics(.large, legibility: nil)))
    }

    // MARK: - Text view behavior

    private func textView(_ source: String) throws -> (Host, MarkdownTextView) {
        let host = Host(
            MarkdownView(content: content(source)).environment(\.markdownMessageID, "m-1"), width: 390)
        return (host, try XCTUnwrap(host.textViews.first))
    }

    func testReapplyingAnEqualBlockKeepsTheSelection() throws {
        let view = { (text: String) in
            MarkdownView(content: self.content("Selected words stay selected."))
                .environment(\.markdownMessageID, text)
        }
        let host = Host(view("a"), width: 390)
        let text = try XCTUnwrap(host.textViews.first)
        text.selectedRange = NSRange(location: 2, length: 5)
        let coordinator = try XCTUnwrap(text.delegate as? SelectableTextBlock.Coordinator)
        let before = (coordinator.updates, coordinator.assignments)
        host.update(view("b"))
        XCTAssertGreaterThan(coordinator.updates, before.0)
        XCTAssertEqual(coordinator.assignments, before.1, "assigning text drops a selection")
        XCTAssertEqual(coordinator.messageID, "b")
        XCTAssertTrue(host.textViews.first === text)
        XCTAssertEqual(text.selectedRange, NSRange(location: 2, length: 5))
    }

    func testSelectionReportsMessageBlockRangeAndText() throws {
        let (_, view) = try textView("👩 **bold** text")
        let coordinator = try XCTUnwrap(view.delegate as? SelectableTextBlock.Coordinator)
        XCTAssertEqual(
            coordinator.selection(NSRange(location: 3, length: 4), in: view.text),
            MarkdownSelection(
                messageID: "m-1", blockIndex: 0, range: NSRange(location: 3, length: 4), text: "bold"))
        XCTAssertNil(coordinator.selection(NSRange(location: 3, length: 0), in: view.text))
        XCTAssertNil(coordinator.selection(NSRange(location: 3, length: 400), in: view.text))
    }

    func testOnlyTheTextsOwnLinksOpen() throws {
        let (_, view) = try textView("[a](https://x.y) [b](javascript:alert)")
        let coordinator = try XCTUnwrap(view.delegate as? SelectableTextBlock.Coordinator)
        XCTAssertTrue(coordinator.isLink(try XCTUnwrap(URL(string: "https://x.y"))))
        XCTAssertFalse(coordinator.isLink(try XCTUnwrap(URL(string: "javascript:alert"))))
        XCTAssertFalse(coordinator.isLink(try XCTUnwrap(URL(string: "https://other.example"))))
        XCTAssertNotNil(coordinator.action(for: try XCTUnwrap(URL(string: "https://x.y"))))
        XCTAssertNil(coordinator.action(for: try XCTUnwrap(URL(string: "https://other.example"))))
        var links = 0
        let all = NSRange(location: 0, length: view.attributedText.length)
        view.attributedText.enumerateAttribute(.link, in: all) { value, range, _ in
            guard value != nil else { return }
            links += 1
            let style = view.attributedText.attribute(
                .underlineStyle, at: range.location, effectiveRange: nil) as? Int
            XCTAssertEqual(style, NSUnderlineStyle.single.rawValue, "not by color alone")
        }
        XCTAssertEqual(links, 1)
    }

    func testCopyIsPlainTextAndPasteIsNotOffered() throws {
        let (_, view) = try textView("plain **bold** [link](https://x.y)")
        view.selectedRange = NSRange(location: 6, length: 9)
        withOwnPasteboard { pasteboard in
            view.copy(nil)
            XCTAssertEqual(pasteboard.string, "bold link")
            for type in pasteboard.types {
                XCTAssertFalse(type.contains("rtf") || type.contains("html"), type)
            }
        }
        view.isEditable = true
        XCTAssertFalse(view.canPerformAction(#selector(UIResponderStandardEditActions.paste(_:)), withSender: nil))
    }

    func testCanonicallyEquivalentRowsAreRedrawn() {
        func row(_ string: String) -> MarkdownRowView {
            MarkdownRowView(
                row: content(string).rows[0], previous: nil, next: nil, startsNotes: false)
        }
        XCTAssertTrue(row("caf\u{E9}") == row("caf\u{E9}"))
        XCTAssertFalse(row("caf\u{E9}") == row("cafe\u{301}"))
    }

    func testVoiceOverHearsMarkersAndHeadings() throws {
        let host = Host(
            MarkdownView(content: content("# H\n\n- a\n- [x] b\n- [ ] c\n\n2. d\n\n> e\n\n- f\n\n  g")),
            width: 390)
        func label(_ text: String) throws -> String? {
            try XCTUnwrap(host.textViews.first { $0.text == text }, text).accessibilityLabel
        }
        XCTAssertTrue(
            try XCTUnwrap(host.textViews.first { $0.text == "H" }).accessibilityTraits.contains(.header))
        XCTAssertEqual(try label("a"), "Bullet")
        XCTAssertEqual(try label("b"), "Completed")
        XCTAssertEqual(try label("c"), "Not completed")
        XCTAssertEqual(try label("d"), "2.")
        XCTAssertEqual(try label("e"), "Quote")
        XCTAssertNotEqual(try label("g"), "Bullet", "a later paragraph of an item has no marker")
    }

    func testASummarysTextSpeaksOnlyItsLinks() throws {
        let host = Host(
            MarkdownView(content: content(
                "<details><summary>a b</summary>\n\nx\n\n</details>\n\n"
                    + "<details><summary>c [d](https://x.y/a) e</summary>\n\nx\n\n</details>")),
            width: 390)
        func view(_ text: String) throws -> MarkdownTextView {
            try XCTUnwrap(host.textViews.first { $0.text == text } as? MarkdownTextView, text)
        }
        for text in ["a b", "c d e"] {
            XCTAssertTrue(try view(text).ownsSpeech)
            XCTAssertFalse(try view(text).isAccessibilityElement, text)
        }
        XCTAssertEqual(try view("a b").accessibilityElementCount(), 0)
        XCTAssertEqual(try view("c d e").spokenElements.map(\.accessibilityLabel), ["d"])
        XCTAssertEqual(try view("c d e").spokenElements[0].accessibilityTraits, .link)
    }

    func testALongSummaryIsSpokenByItsTextAndItsButtonIsShort() throws {
        let limit = MarkdownSummaryRow.spokenLimit
        for (count, long) in [(limit, false), (limit + 1, true)] {
            let string = String(repeating: "s", count: count)
            let host = Host(
                MarkdownView(content: content("<details><summary>\(string)</summary>\n\nx\n\n</details>")),
                width: 390)
            let view = try XCTUnwrap(host.textViews.first as? MarkdownTextView)
            XCTAssertEqual(view.spoken?.linksOnly, !long)
            XCTAssertEqual(
                MarkdownSummaryRow.spoken(MarkdownText(string: string)),
                long ? String(repeating: "s", count: limit) + "\u{2026}" : string)
        }
    }

    func testForgettingWhatWasOpenedClosesIt() throws {
        let content = disclosure()
        guard case .summary(_, let open) = content.rows[1].kind else { return XCTFail("summary") }
        let key = MarkdownExpansion.key(content.rows[1], messageID: "d-forget")
        MarkdownExpansion.shared.set(key, open: true)
        XCTAssertTrue(MarkdownExpansion.shared.isOpen(key, by: open))
        MarkdownExpansion.shared.removeAll()
        XCTAssertFalse(MarkdownExpansion.shared.isOpen(key, by: open))
    }

    func testALongSummaryIsBounded() throws {
        let summary = String(repeating: "word ", count: 8_000)
        let host = Host(
            MarkdownView(content: content("<details><summary>\(summary)</summary>\n\nx\n\n</details>")),
            width: 390)
        let shown = try XCTUnwrap(host.textViews.first)
        XCTAssertLessThan(shown.text.utf16.count, summary.utf16.count / 2)
        XCTAssertTrue(summary.hasPrefix(shown.text))
        XCTAssertLessThanOrEqual(shown.bounds.height, MarkdownBounds.size)
    }

    func testATextWithLinksSpeaksItsLabelAndItsLinks() throws {
        var opened: [URL] = []
        let url = try XCTUnwrap(URL(string: "https://x.y/a"))
        let host = Host(
            MarkdownView(content: content("- [a **b**](https://x.y/a)\n- c [d](https://x.y/a) e\n\n# [h](https://x.y/a)\n\nplain"))
                .environment(\.openURL, OpenURLAction { opened.append($0); return .handled }),
            width: 390)
        func view(_ text: String) throws -> MarkdownTextView {
            try XCTUnwrap(host.textViews.first { $0.text == text } as? MarkdownTextView, text)
        }
        func spoken(_ text: String) throws -> [String] {
            try view(text).spokenElements.map { "\($0.accessibilityLabel ?? "")|\($0.accessibilityValue ?? "")" }
        }
        XCTAssertEqual(try spoken("a b"), ["Bullet|a b"])
        XCTAssertEqual(try spoken("c d e"), ["Bullet|c d e", "d|"])
        XCTAssertEqual(try spoken("h"), ["h|"])
        XCTAssertEqual(try view("h").spokenElements[0].accessibilityTraits, [.header, .link])
        XCTAssertFalse(try view("a b").isAccessibilityElement)
        XCTAssertEqual(try view("a b").accessibilityElementCount(), 1)
        XCTAssertFalse(try view("plain").ownsSpeech)
        let partial = try view("c d e")
        XCTAssertTrue(partial.spokenElements[1].accessibilityActivate())
        XCTAssertEqual(opened, [url])
        XCTAssertTrue(partial.spokenElements[0].accessibilityActivate(), "or a touch follows")
        XCTAssertEqual(opened, [url])
        let link = partial.rect(of: NSRange(location: 2, length: 1))
        XCTAssertGreaterThan(link.minX, 0)
        XCTAssertLessThan(link.width, partial.bounds.width / 4)
    }

    func testIndentedTextIsBoundedByItsOwnWidth() {
        let text = MarkdownText(string: String(repeating: "word ", count: 6_000))
        let role = MarkdownRole(kind: .body)
        for size in [DynamicTypeSize.large, .accessibility5] {
            let metrics = MarkdownMetrics(size, legibility: nil)
            let shown = MarkdownBounds.prefix(text, role, metrics, column: 100)
            let height = shown.map { MarkdownTextCache.size($0, role, metrics, width: 100).height }
            XCTAssertLessThanOrEqual((height ?? .infinity) * 3, 16_384)
        }
    }

    func testLinkAndQuoteColorsHaveContrast() {
        for style in [UIUserInterfaceStyle.light, .dark] {
            let traits = UITraitCollection(userInterfaceStyle: style)
            let bubble = UIColor.secondarySystemBackground.resolvedColor(with: traits)
            let fill = UIColor.tertiarySystemFill.resolvedColor(with: traits)
            let quote = over(fill, bubble)
            for (color, background) in [
                (MarkdownColor.link, bubble), (MarkdownColor.link, quote), (MarkdownColor.muted, quote),
            ] {
                let a = luminance(color.resolvedColor(with: traits)), b = luminance(background)
                XCTAssertGreaterThanOrEqual((max(a, b) + 0.05) / (min(a, b) + 0.05), 4.5, "\(style.rawValue)")
            }
        }
    }

    private func components(_ color: UIColor) -> (CGFloat, CGFloat, CGFloat, CGFloat) {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        color.getRed(&r, green: &g, blue: &b, alpha: &a)
        return (r, g, b, a)
    }

    private func over(_ top: UIColor, _ bottom: UIColor) -> UIColor {
        let t = components(top), b = components(bottom)
        func mix(_ x: CGFloat, _ y: CGFloat) -> CGFloat { x * t.3 + y * (1 - t.3) }
        return UIColor(red: mix(t.0, b.0), green: mix(t.1, b.1), blue: mix(t.2, b.2), alpha: 1)
    }

    private func luminance(_ color: UIColor) -> CGFloat {
        let c = components(color)
        func linear(_ x: CGFloat) -> CGFloat { x <= 0.03928 ? x / 12.92 : pow((x + 0.055) / 1.055, 2.4) }
        return 0.2126 * linear(c.0) + 0.7152 * linear(c.1) + 0.0722 * linear(c.2)
    }

    // MARK: - Disclosures

    private func disclosure(_ attributes: String = "") -> MarkdownContent {
        content("a\n\n<details\(attributes)><summary>Summary</summary>\n\nbody\n\n</details>\n\nb")
    }

    private func host(_ content: MarkdownContent, message: String) -> Host {
        Host(MarkdownView(content: content).environment(\.markdownMessageID, message), width: 390)
    }

    func testADisclosureIsClosedUnlessTheSourceOpensIt() {
        XCTAssertEqual(
            host(disclosure(), message: "d-1").textViews.map(\.text), ["a", "Summary", "b"])
        XCTAssertEqual(
            host(disclosure(" open"), message: "d-1b").textViews.map(\.text),
            ["a", "Summary", "body", "b"])
    }

    func testOpeningIsKeptOutsideTheRow() throws {
        let content = disclosure()
        guard case .summary = content.rows[1].kind else { return XCTFail("summary") }
        let key = MarkdownExpansion.key(content.rows[1], messageID: "d-2")
        let shown = host(content, message: "d-2")
        MarkdownExpansion.shared.set(key, open: true)
        shown.settle()
        XCTAssertEqual(shown.textViews.map(\.text), ["a", "Summary", "body", "b"])
        // A new view of the same message is open; another message is not.
        XCTAssertEqual(host(content, message: "d-2").textViews.count, 4)
        XCTAssertEqual(host(content, message: "d-3").textViews.count, 3)
        MarkdownExpansion.shared.set(key, open: false)
        shown.settle()
        XCTAssertEqual(shown.textViews.map(\.text), ["a", "Summary", "b"])
    }

    func testTwoDisclosuresOpenSeparately() {
        let one = "<details><summary>S</summary>b</details>"
        let content = content("\(one)\n\n<details><summary></summary>c</details>\n\n\(one)")
        let keys = content.rows.compactMap { row -> MarkdownExpansion.Key? in
            guard case .summary = row.kind else { return nil }
            return MarkdownExpansion.key(row, messageID: "d-4")
        }
        XCTAssertEqual(Set(keys).count, 3)
    }

    func testCollapsedBodiesStillCount() {
        let indexes = disclosure().rows.flatMap { $0.texts.map(\.blockIndex) }
        XCTAssertEqual(indexes, [0, 1, 2, 3])
    }

    // MARK: - Spacing

    func testSpacingFollowsTheWebsCollapsedMargins() {
        func gaps(_ source: String) -> [CGFloat] {
            let rows = content(source).rows
            return rows.indices.map {
                MarkdownSpacing.gap(rows[$0], after: $0 > 0 ? rows[$0 - 1] : nil)
            }
        }
        XCTAssertEqual(gaps("a\n\nb"), [0, 8])
        XCTAssertEqual(gaps("a\n\n## b\n\nc"), [0, 16, 8])
        XCTAssertEqual(gaps("a\n\n- b\n- c\n\nd"), [0, 8, 4, 8].map { CGFloat($0) })
        XCTAssertEqual(gaps("a\n\n---\n\nb"), [0, 16, 16])
        XCTAssertEqual(gaps("> a\n>\n> b\n\nc"), [0, 0, 12])
    }
}

/// A pasteboard of the test's own for `Clipboard`, which no other app or host writes.
@MainActor
func withOwnPasteboard(_ body: (UIPasteboard) throws -> Void) rethrows {
    let name = UIPasteboard.Name("phoenix-tests-\(UUID().uuidString)")
    let own = UIPasteboard(name: name, create: true)!
    let previous = Clipboard.pasteboard
    Clipboard.pasteboard = own
    defer {
        Clipboard.pasteboard = previous
        UIPasteboard.remove(withName: name)
    }
    try body(own)
}
