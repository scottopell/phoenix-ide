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

    /// Drawing happens after parsing, when the run loop is about to wait.
    func testTheTimeItTakesToDrawIsCounted() {
        struct Slow: UIViewRepresentable {
            let text: String
            func makeUIView(context: Context) -> UIView { UIView() }
            func updateUIView(_ view: UIView, context: Context) { Thread.sleep(forTimeInterval: 0.08) }
        }
        struct Screen: View {
            let stream: MarkdownStream
            var body: some View { Slow(text: stream.content?.rows.first?.texts.first?.string ?? "") }
        }
        let stream = MarkdownStream(interval: 0.02)
        _ = host(Screen(stream: stream).frame(height: 20), width: 100, size: .large)
        stream.update("a")
        settle(0.3)
        XCTAssertGreaterThanOrEqual(stream.lastCost, 0.07)
        let parses = stream.parseCount
        stream.update("a b")
        settle(0.005)
        XCTAssertEqual(stream.parseCount, parses + 1, "long since free")
    }

    /// A text that arrives before the last one is drawn waits for what that cost.
    func testATextBeforeTheDrawingWaitsForIt() {
        struct Slow: UIViewRepresentable {
            let text: String
            func makeUIView(context: Context) -> UIView { UIView() }
            func updateUIView(_ view: UIView, context: Context) {
                if text == "a" { Thread.sleep(forTimeInterval: 0.2) }
            }
        }
        struct Screen: View {
            let stream: MarkdownStream
            var body: some View { Slow(text: stream.content?.rows.first?.texts.first?.string ?? "") }
        }
        let stream = MarkdownStream(interval: 0.02)
        _ = host(Screen(stream: stream).frame(height: 20), width: 100, size: .large)
        let start = Date()
        stream.update("a")
        stream.update("a b")
        // A run of the run loop that does not wait, as when it handled a source under
        // load: it draws as it ends, not before waiting.
        RunLoop.main.run(until: Date())
        while stream.parseCount < 2, -start.timeIntervalSinceNow < 3 { settle(0.005) }
        // Drawn after 0.2 s, and as long is left free.
        XCTAssertGreaterThanOrEqual(-start.timeIntervalSinceNow, 0.38)
        XCTAssertEqual(strings(stream), ["a b"])
    }

    func testLeavingTheScreenKeepsWhatIsDrawnAndParsesNothing() {
        let stream = MarkdownStream(interval: 0.05)
        stream.update("a")
        stream.update("a b")
        stream.pause()
        settle(0.15)
        XCTAssertEqual(strings(stream), ["a"])
        XCTAssertEqual(stream.parseCount, 1)
        stream.update("a b")
        settle(0.15)
        XCTAssertEqual(strings(stream), ["a b"])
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

    /// Only a guard against the cost coming back: comparing the texts took seconds here,
    /// and a shared machine's timing of milliseconds says nothing finer.
    func testATokenAtALongTextTakesNoSeconds() {
        let stream = MarkdownStream(interval: 3_600)
        var text = String(repeating: "word ", count: 200_000)
        stream.update(text, request: "r")
        var spent: TimeInterval = 0
        for _ in 0..<1_000 {
            let previous = text
            text += "tok "
            let start = Date()
            stream.update(text, request: "r")
            spent -= start.timeIntervalSinceNow
            withExtendedLifetime(previous) {}
        }
        stream.cancel()
        print("STREAM 1,000 tokens at 1 MB", spent)
        XCTAssertLessThan(spent, 2)
    }

    func testTheSameRequestsLongerTextContinues() {
        func continues(_ length: Int, _ request: String?, after earlier: Int, _ earlierRequest: String?) -> Bool {
            MarkdownStream.continues(length: length, of: request, earlierLength: earlier, of: earlierRequest)
        }
        XCTAssertTrue(continues(2, "r", after: 1, "r"))
        XCTAssertTrue(continues(1, "r", after: 1, "r"))
        XCTAssertTrue(continues(2, nil, after: 1, nil))
        XCTAssertFalse(continues(2, "s", after: 1, "r"), "another request")
        XCTAssertFalse(continues(2, "r", after: 1, nil))
        XCTAssertFalse(continues(1, "r", after: 2, "r"), "shorter")
    }

    /// Without being told, a new request's longer text would wait for the next parse.
    func testAnotherRequestsLongerTextIsParsedAtOnce() {
        let stream = MarkdownStream(interval: 0.05)
        stream.update("first", request: "r")
        stream.update("the second, longer", request: "s")
        XCTAssertEqual(strings(stream), ["the second, longer"])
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

    // MARK: - The bubble

    @MainActor @Observable
    final class Arriving {
        var text: String
        var isShown = true
        @ObservationIgnored let stream = MarkdownStream()
        init(_ text: String) { self.text = text }
    }

    private struct BubbleScreen: View {
        let arriving: Arriving
        let request: String?
        var body: some View {
            VStack(alignment: .leading, spacing: 0) {
                if arriving.isShown { StreamingBubble(text: arriving.text, requestID: request, stream: arriving.stream) }
            }
        }
    }

    /// The texts on screen, in a window tall enough for what is to come.
    private func hostedBubble(_ arriving: Arriving, request: String? = nil) -> () -> [String] {
        let controller = UIHostingController(rootView: BubbleScreen(arriving: arriving, request: request)
            .frame(width: 390, height: 600, alignment: .top))
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 390, height: 600))
        window.windowScene = UIApplication.shared.connectedScenes.lazy
            .compactMap { $0 as? UIWindowScene }.first
        window.rootViewController = controller
        window.isHidden = false
        windows.append(window)
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return {
            for _ in 0..<4 {
                controller.view.layoutIfNeeded()
                self.settle(0.02)
            }
            return all(controller.view).compactMap { ($0 as? UITextView)?.text }
        }
    }

    func testTheBubbleShowsItsTextAtOnceAndAsItGrows() {
        let arriving = Arriving("first words")
        let shown = hostedBubble(arriving)
        XCTAssertEqual(shown(), ["first words"])
        arriving.text += " and more\n\nsecond"
        settle(0.3)
        XCTAssertEqual(shown(), ["first words and more", "second"])
    }

    func testTheBubbleComesBackAfterItHasDisappeared() {
        let arriving = Arriving("first words")
        let shown = hostedBubble(arriving)
        XCTAssertEqual(shown(), ["first words"])
        arriving.isShown = false
        XCTAssertEqual(shown(), [])
        arriving.isShown = true
        XCTAssertEqual(shown(), ["first words"])
    }

    // MARK: - Disclosures

    private let disclosure = "<details><summary>S</summary>\n\nbody\n\n</details>\n\nend"

    func testWhatIsOpenedInTheBubbleStaysWithItsMessage() throws {
        let expansion = MarkdownExpansion.shared
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(disclosure))
        let row = content.rows[0]
        guard case .summary(_, let open) = row.kind else { return XCTFail("summary") }
        func isOpen(_ id: String) -> Bool {
            expansion.isOpen(MarkdownExpansion.key(row, messageID: id), by: open)
        }
        func openInBubble(_ request: String) {
            expansion.set(
                MarkdownExpansion.key(row, messageID: MarkdownExpansion.streamingID(request)), open: true)
        }
        openInBubble("r1")
        XCTAssertTrue(isOpen(MarkdownExpansion.streamingID("r1")))
        XCTAssertFalse(isOpen(MarkdownExpansion.streamingID("r2")), "another reply's")
        XCTAssertFalse(isOpen(""))
        expansion.finish("r1", as: "m1")
        XCTAssertTrue(isOpen("m1"))
        XCTAssertFalse(isOpen(MarkdownExpansion.streamingID("r1")))
        openInBubble("r2")
        expansion.finish("r2", as: nil)
        XCTAssertFalse(isOpen(MarkdownExpansion.streamingID("r2")))
        XCTAssertFalse(isOpen("m2"))
    }

    /// A reference that arrives late moves its note to the end, and every block index
    /// after it.
    func testALateReferenceMovesNoOpenDisclosure() {
        func disclosure(_ name: String) -> String {
            "<details><summary>\(name)</summary>\n\nbody of \(name)\n\n</details>\n\n"
        }
        let start = "Start.\n\n[^n]: note\n\n" + disclosure("A") + disclosure("B") + disclosure("")
        let arriving = Arriving(start)
        let shown = hostedBubble(arriving, request: "late")
        XCTAssertEqual(shown().filter { $0.hasPrefix("body") }, [])
        let rows = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(start)).rows
            .filter { if case .summary = $0.kind { true } else { false } }
        XCTAssertEqual(rows.map(\.disclosure), [0, 1, 2])
        let id = MarkdownExpansion.streamingID("late")
        for row in rows.dropFirst() {
            MarkdownExpansion.shared.set(MarkdownExpansion.key(row, messageID: id), open: true)
        }
        XCTAssertEqual(shown().filter { $0.hasPrefix("body") }, ["body of B", "body of"])
        arriving.text += "See[^n] it."
        settle(0.3)
        let after = shown()
        XCTAssertTrue(after.contains("See1 it."), "\(after)")
        XCTAssertEqual(after.filter { $0.hasPrefix("body") }, ["body of B", "body of"])
        // Also one without a title, in the finished message.
        MarkdownExpansion.shared.finish("late", as: "m-late")
        let finished = MarkdownMessage.contents([(1, arriving.text)])[0].rows
            .filter { if case .summary = $0.kind { true } else { false } }
        XCTAssertEqual(finished.map {
            MarkdownExpansion.shared.isOpen(MarkdownExpansion.key($0, messageID: "m-late"), by: false)
        }, [false, true, true])
    }

    func testDisclosuresAreNumberedAcrossAMessage() {
        let one = "<details><summary>S</summary>\n\nb\n\n</details>"
        let contents = MarkdownMessage.contents([(0, one + "\n\n" + one), (2, "text"), (3, one)])
        XCTAssertEqual(contents.flatMap(\.rows).compactMap(\.disclosure), [0, 1, 2])
        // The same source elsewhere in a message is another entry of the cache.
        XCTAssertEqual(
            MarkdownMessage.contents([(3, one)]).flatMap(\.rows).compactMap(\.disclosure), [0])
    }

    func testTheBubbleDrawsWhatWasOpenedInItsOwnReply() throws {
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(disclosure))
        guard case .summary = content.rows[0].kind else { return XCTFail("summary") }
        XCTAssertEqual(hostedBubble(Arriving(disclosure), request: "r3")(), ["S", "end"])
        MarkdownExpansion.shared.set(
            MarkdownExpansion.key(
                content.rows[0], messageID: MarkdownExpansion.streamingID("r3")), open: true)
        XCTAssertEqual(hostedBubble(Arriving(disclosure), request: "r3")(), ["S", "body", "end"])
        XCTAssertEqual(hostedBubble(Arriving(disclosure), request: "r4")(), ["S", "end"])
    }

    // MARK: - Bounds and caches

    func testALongTailShowsItsEndWithinTheBound() throws {
        let words = (0..<3_000).map { "w\($0)" }.joined(separator: " ")
        for size in [DynamicTypeSize.large, .accessibility5] {
            let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(words))
            let (height, _) = host(MarkdownView(content: content, isStreaming: true), width: 390, size: size)
            XCTAssertLessThanOrEqual(height, MarkdownBounds.size + 200, "\(size)")
            let metrics = MarkdownMetrics(size, legibility: nil)
            let end = try XCTUnwrap(MarkdownBounds.suffix(
                MarkdownText(string: words), MarkdownRole(kind: .body), metrics))
            XCTAssertTrue(words.hasSuffix(end.string))
            XCTAssertTrue(end.string.hasSuffix("w2999"))
            XCTAssertNil(end.blockIndex)
            let start = try XCTUnwrap(MarkdownBounds.prefix(
                MarkdownText(string: words), MarkdownRole(kind: .body), metrics))
            let share = Double(end.string.utf16.count) / Double(start.string.utf16.count)
            XCTAssertGreaterThan(share, 0.6)
            XCTAssertLessThan(share, 1.15)
            // Words of several lengths, so that a line rarely ends where one does.
            let uneven = (0..<3_000).map { String(repeating: "x", count: 3 + $0 % 7) }.joined(separator: " ")
            var text = uneven
            while text.utf16.count > uneven.utf16.count - 400 {
                let shown = try XCTUnwrap(MarkdownBounds.suffix(
                    MarkdownText(string: text), MarkdownRole(kind: .body), metrics))
                XCTAssertTrue(text.hasSuffix(" " + shown.string), "\(shown.string.prefix(12))")
                text.removeLast(80)
            }
        }
    }

    /// The end of a long right-to-left paragraph that is shown while it streams keeps the
    /// paragraph's direction, though what is cut off held its first strong character.
    func testTheEndShownOfAParagraphKeepsItsDirection() throws {
        let words = "שלום " + (0..<700).map { "w\($0)" }.joined(separator: " ")
        XCTAssertLessThanOrEqual(words.utf16.count, MarkdownTailText.textViewLimit)
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(words))
        // Narrow and large, so that the bound cuts it.
        let (_, views) = host(MarkdownView(content: content, isStreaming: true), width: 160, size: .accessibility5)
        let text = try XCTUnwrap(views.compactMap { $0 as? UITextView }.first)
        XCTAssertFalse(text.text.hasPrefix("שלום"), "only the end is shown")
        let style = text.attributedText.attribute(.paragraphStyle, at: 0, effectiveRange: nil) as? NSParagraphStyle
        XCTAssertEqual(style?.baseWritingDirection, .rightToLeft)
        XCTAssertEqual(
            MarkdownTailText.layoutDirection(MarkdownText(string: "w1 w2"), MarkdownRole(kind: .body), .rightToLeft),
            .rightToLeft)
    }

    func testGrowingCodeShowsItsLastLines() {
        let code = (0..<400).map { "line \($0)" }.joined(separator: "\n")
        let metrics = MarkdownMetrics(.large, legibility: nil)
        let end = MarkdownBounds.suffix(MarkdownText(string: code), MarkdownRole(kind: .code), metrics)
        XCTAssertEqual(end?.string.split(separator: "\n").last, "line 399")
        XCTAssertLessThan(end?.string.utf16.count ?? .max, code.utf16.count)
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse("```\n" + code))
        let height = host(MarkdownView(content: content, isStreaming: true), width: 390, size: .large).0
        XCTAssertLessThanOrEqual(height, MarkdownBounds.size + 100)
    }

    /// Otherwise every line is wrapped again for every token.
    func testASuffixKeepsItsStartWhileTheTextGrowsUntilItSteps() {
        let units = [
            (MarkdownRole(kind: .body), "word "), (MarkdownRole(kind: .heading(1)), "a long heading "),
            (MarkdownRole(kind: .code), "let a = 1\n"), (MarkdownRole(kind: .body), "nospace"),
            (MarkdownRole(kind: .code), "nolineend"), (MarkdownRole(kind: .body), "line\n"),
            (MarkdownRole(kind: .body), "\u{4e2d}\u{6587}"),
        ]
        for size in [DynamicTypeSize.large, .accessibility5] {
            let metrics = MarkdownMetrics(size, legibility: nil)
            for (role, unit) in units {
                var text = ""
                var starts: [Int] = []
                var bound = 0
                while starts.count < 6, text.utf16.count < 120_000 {
                    text += unit
                    guard let shown = MarkdownBounds.suffix(MarkdownText(string: text), role, metrics) else {
                        bound = text.utf16.count
                        continue
                    }
                    XCTAssertTrue(text.hasSuffix(shown.string))
                    let start = text.utf16.count - shown.string.utf16.count
                    if start != starts.last { starts.append(start) }
                }
                let name = "\(unit.prefix(6)) \(role.kind) \(size)"
                XCTAssertEqual(starts.count, 6, name)
                XCTAssertEqual(starts, starts.sorted(), name)
                for (one, next) in zip(starts, starts.dropFirst()) {
                    XCTAssertGreaterThan(
                        Double(next - one), Double(bound) * 0.15, "\(name): steps at \(starts), bound \(bound)")
                }
            }
        }
    }

    func testASuffixMovesItsSpansAndKeepsCharactersWhole() throws {
        let body = MarkdownRole(kind: .body)
        let metrics = MarkdownMetrics(.accessibility5, legibility: nil)
        let string = String(repeating: "👩‍👩‍👧 ", count: 800) + "end"
        let end = (string as NSString).range(of: "end", options: .backwards)
        let text = MarkdownText(
            string: string, spans: [.init(range: end, style: .strong, target: nil)], blockIndex: 4)
        let shown = try XCTUnwrap(MarkdownBounds.suffix(text, body, metrics))
        XCTAssertEqual((shown.string as NSString).substring(with: shown.spans[0].range), "end")
        XCTAssertTrue(shown.string.allSatisfy { "👩‍👩‍👧 end".contains($0) })
        XCTAssertNil(MarkdownBounds.suffix(MarkdownText(string: "short"), body, metrics))
    }

    /// A tail's prefixes would push out what is drawn again.
    func testATailIsNotCached() {
        MarkdownTextCache.removeAll()
        let tail = "a tail that nothing else draws"
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(tail))
        let before = (MarkdownTextCache.buildCount, MarkdownTextCache.measureCount)
        _ = host(MarkdownView(content: content, isStreaming: true), width: 390, size: .large)
        XCTAssertEqual(MarkdownTextCache.buildCount, before.0)
        XCTAssertEqual(MarkdownTextCache.measureCount, before.1)
        _ = host(MarkdownView(content: content), width: 390, size: .large)
        XCTAssertGreaterThan(MarkdownTextCache.measureCount, before.1)
    }

    private func table(_ rows: Int) -> MarkdownTable {
        let lines = (0..<rows).map { "| row \($0) | some words here | value \($0) | a longer cell of prose, number \($0) |" }
        let source = "| a | b | c | d |\n|---|---|---|---|\n" + lines.joined(separator: "\n")
        for case .table(let table) in MarkdownParser.parse(source).blocks { return table }
        fatalError("no table")
    }

    func testAnArrivingTableIsLaidOutOncePerTextAndNotCached() {
        let metrics = MarkdownMetrics(.large, legibility: nil)
        func lay(_ table: MarkdownTable, cached: Bool) -> Int {
            let before = MarkdownTableCache.layoutCount
            _ = MarkdownTableCache.layout(
                table, metrics, available: 361, viewport: 391, isCached: cached)
            return MarkdownTableCache.layoutCount - before
        }
        XCTAssertEqual(lay(table(3), cached: false), 1)
        XCTAssertEqual(lay(table(3), cached: false), 0, "in the same pass")
        XCTAssertEqual(lay(table(4), cached: false), 1)
        XCTAssertEqual(lay(table(3), cached: false), 1, "nothing kept the first")
        XCTAssertEqual(lay(table(3), cached: true), 1)
        XCTAssertEqual(lay(table(3), cached: true), 0)
        XCTAssertGreaterThan(MarkdownTableCache.cost(table(100)), 100 * 4 * 64)
    }

    /// Printed, as a machine's speed is no test.
    func testWhatATableOfAHundredRowsCosts() {
        let metrics = MarkdownMetrics(.large, legibility: nil)
        MarkdownTextCache.removeAll()
        func time(_ work: () -> Void) -> Double {
            let start = Date()
            work()
            return -start.timeIntervalSinceNow * 1_000
        }
        let tables = (90...100).map(table)
        let first = time {
            _ = MarkdownTableCache.layout(tables[0], metrics, available: 360, viewport: 390, isCached: false)
        }
        let next = tables.dropFirst().map { table in
            time { _ = MarkdownTableCache.layout(table, metrics, available: 360, viewport: 390, isCached: false) }
        }
        print("TABLE first \(first) ms, then \(next) ms")
        XCTAssertLessThan(next.sorted()[next.count / 2], max(first, 1))
    }

    /// VoiceOver holds on to the elements it has been given.
    func testATailsElementsStayTheSameWhileItGrows() throws {
        let view = MarkdownTextView(frame: .zero, textContainer: nil)
        func speak(_ source: String) -> [MarkdownSpokenElement] {
            for case .paragraph(let text) in MarkdownParser.parse(source).blocks {
                view.spoken = MarkdownSpoken(label: nil, text: text, isHeading: false)
            }
            return view.spokenElements
        }
        let before = speak("a [b](https://x.y) c")
        let after = speak("a [b](https://x.y) c d [e](https://x.z)")
        XCTAssertEqual(before.count, 2)
        XCTAssertEqual(after.count, 3)
        XCTAssertTrue(before[0] === after[0] && before[1] === after[1])
        XCTAssertEqual(after[0].accessibilityValue, "a b c d e")
        XCTAssertEqual(after[2].accessibilityLabel, "e")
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
