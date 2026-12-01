import SwiftUI
import XCTest
@testable import PhoenixMobile

@MainActor
final class MarkdownStreamTests: XCTestCase {
    private func settle(_ seconds: TimeInterval) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
    }

    private func strings(_ stream: MarkdownStream) -> [String] {
        stream.content?.rows.flatMap { $0.texts.map(\.string) } ?? []
    }

    // MARK: - Pace

    func testTheFirstTextIsShownAtOnceAndTheLastAlways() {
        let stream = MarkdownStream(interval: 0.1)
        stream.update("a")
        XCTAssertEqual(strings(stream), ["a"])
        var text = "a"
        for _ in 0..<50 {
            text += "b"
            stream.update(text)
        }
        XCTAssertEqual(stream.parseCount, 1, "later texts wait")
        settle(0.3)
        XCTAssertEqual(strings(stream), [text])
        XCTAssertEqual(stream.parseCount, 2, "and are parsed once")
    }

    func testItParsesAtMostTenTimesASecond() {
        let stream = MarkdownStream(interval: 0.1)
        var text = ""
        let start = Date()
        while Date().timeIntervalSince(start) < 1 {
            text += "word "
            stream.update(text)
            settle(0.005)
        }
        XCTAssertLessThanOrEqual(stream.parseCount, 12)
        XCTAssertGreaterThanOrEqual(stream.parseCount, 3)
    }

    /// Prefixes would push finished messages out of the cache.
    func testStreamingTextIsNotCached() {
        MarkdownMessage.removeAllCached()
        let before = MarkdownMessage.parseCount
        let stream = MarkdownStream(interval: 0)
        stream.update("a prefix")
        XCTAssertEqual(MarkdownMessage.parseCount, before)
        _ = MarkdownMessage.contents([(0, "a prefix")])
        XCTAssertEqual(MarkdownMessage.parseCount, before + 1)
    }

    func testAClearedTextIsNotDrawnLater() {
        let stream = MarkdownStream(interval: 0.05)
        stream.update("a")
        stream.update("a b")
        stream.update("")
        XCTAssertNil(stream.content)
        settle(0.15)
        XCTAssertNil(stream.content)
        XCTAssertEqual(stream.parseCount, 1)
    }

    func testAnotherRequestsTextReplacesTheWaitingOne() {
        let stream = MarkdownStream(interval: 0.05)
        stream.update("first")
        stream.update("first more")
        stream.update("second")
        XCTAssertEqual(strings(stream), ["second"])
        settle(0.15)
        XCTAssertEqual(strings(stream), ["second"])
    }

    // MARK: - Same result as a finished message

    private let source = """
        # Heading

        A paragraph with **bold**, _emphasis_, `code`, ~~struck~~ and a [link](https://x.y).

        - item
          - nested

        > quote

        ```swift
        let a = 1

        let b = 2
        ```

        | a | b |
        |---|---|
        | 1 | two words |

        <details><summary>S</summary>

        body

        </details>

        The last paragraph, which is long enough to wrap over more than one line at 320.
        """

    func testEveryPrefixEndsAtTheOneShotResult() {
        let stream = MarkdownStream(interval: 0)
        var text = ""
        for character in source {
            text.append(character)
            stream.update(text)
            XCTAssertEqual(
                stream.content,
                MarkdownContent(ordinal: 0, document: MarkdownParser.parse(text)), text)
        }
    }

    private var windows: [UIWindow] = []

    private func host(_ view: some View, width: CGFloat, size: DynamicTypeSize) -> (CGFloat, [UIView]) {
        let controller = UIHostingController(rootView: view
            .frame(width: width)
            .fixedSize(horizontal: false, vertical: true)
            .environment(\.dynamicTypeSize, size)
            .environment(\.markdownViewport, width))
        controller.safeAreaRegions = []
        let height = controller.sizeThatFits(in: CGSize(width: width, height: 1_000_000)).height
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: width, height: max(height, 1)))
        window.windowScene = UIApplication.shared.connectedScenes.lazy
            .compactMap { $0 as? UIWindowScene }.first
        window.rootViewController = controller
        window.isHidden = false
        windows.append(window)
        for _ in 0..<4 {
            controller.view.layoutIfNeeded()
            settle(0.02)
        }
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return (height, all(controller.view))
    }

    /// Finishing a message must not move what is already on screen.
    func testTheTailIsAsTallAsTheFinishedText() {
        let tails = [
            "A paragraph that is long enough to wrap over more than one line at every width, twice or more at the narrowest of them.",
            "Short.",
            "## A heading that is also long enough to wrap at the narrowest width",
            "**bold** and _emphasis_ with ~~struck~~ words that go on and on until the line has to wrap",
            "with `inline code` in it, and more words so that it wraps onto a second line as well",
            "```\nlet a = 1\n\nlet b = 2\n```",
            "- item text that is long enough to wrap onto a second line at 320 points wide",
            "> quoted text that is long enough to wrap onto a second line at 320 points wide",
            "<div>raw</div>",
        ]
        for width in [320, 390, 1024] as [CGFloat] {
            for size in [DynamicTypeSize.large, .accessibility5] {
                for tail in tails {
                    let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(tail))
                    let streaming = host(
                        MarkdownView(content: content, isStreaming: true), width: width, size: size).0
                    let finished = host(MarkdownView(content: content), width: width, size: size).0
                    XCTAssertEqual(streaming, finished, accuracy: 1, "\(tail) at \(width) \(size)")
                }
            }
        }
    }

    func testOnlyALongLastRowIsNotATextView() {
        let long = String(repeating: "word ", count: 1_000)
        for (last, views) in [("three", 3), (long, 2)] {
            let content = MarkdownContent(
                ordinal: 0, document: MarkdownParser.parse("one\n\ntwo\n\n" + last))
            let streaming = MarkdownView(content: content, isStreaming: true)
            let shown = host(streaming, width: 390, size: .large).1.compactMap { $0 as? UITextView }
            XCTAssertEqual(shown.count, views)
            XCTAssertEqual(shown.prefix(2).map(\.text), ["one", "two"])
        }
    }

    /// Settled rows keep their views, and so a selection in them.
    func testASettledRowKeepsItsSelectionWhileTextArrives() throws {
        let stream = MarkdownStream(interval: 0)
        struct Screen: View {
            let stream: MarkdownStream
            var body: some View {
                if let content = stream.content { MarkdownView(content: content, isStreaming: true) }
            }
        }
        stream.update("settled words\n\nta")
        let views = host(Screen(stream: stream), width: 390, size: .large).1
        let settled = try XCTUnwrap(views.compactMap { $0 as? MarkdownTextView }.first)
        let coordinator = try XCTUnwrap(settled.delegate as? SelectableTextBlock.Coordinator)
        settled.selectedRange = NSRange(location: 0, length: 7)
        let before = coordinator.assignments
        for word in ["tail", "tail that", "tail that grows"] {
            stream.update("settled words\n\n" + word)
            settle(0.05)
        }
        XCTAssertEqual(coordinator.assignments, before)
        XCTAssertEqual(settled.selectedRange, NSRange(location: 0, length: 7))
        XCTAssertNotNil(settled.window)
    }

    func testTheTailHasTheSameTextAndAttributes() throws {
        let metrics = MarkdownMetrics(.large, legibility: nil)
        let text = MarkdownParser.parse("a **b** [c](https://x.y) ~~d~~ t[^1]\n\n[^1]: n").blocks
            .compactMap { block -> MarkdownText? in
                if case .paragraph(let text) = block { text } else { nil }
            }[0]
        let tail = MarkdownTailText.attributed(text, MarkdownRole(kind: .body), metrics)
        XCTAssertEqual(String(tail.characters), text.string)
        let links = tail.runs.compactMap(\.link)
        XCTAssertEqual(links, [try XCTUnwrap(URL(string: "https://x.y"))])
        XCTAssertEqual(tail.runs.filter { $0.strikethroughStyle != nil }.count, 1)
    }
}
