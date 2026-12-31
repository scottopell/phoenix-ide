import XCTest
@testable import PhoenixMobile

/// Golden rows and `block_index`, from source through the Rust parser.
@MainActor
final class MarkdownRowsTests: XCTestCase {
    private func rows(_ source: String, first: UInt32 = 0) -> [MarkdownRow] {
        MarkdownContent(
            ordinal: 0, document: MarkdownParser.parse(source, firstBlockIndex: first)).rows
    }

    private func show(_ text: MarkdownText) -> String {
        let index = text.blockIndex.map { String($0) } ?? "nil"
        return index + ":" + text.string.replacingOccurrences(of: "\n", with: "\\n")
    }

    private func show(_ container: MarkdownContainer) -> String {
        switch container {
        case .quote(let starts):
            return starts ? ">" : "."
        case .item(let ordinal, let task, let starts, _):
            let marker = ordinal.map { "\($0)." } ?? "-"
            let box = task.map { $0 ? "[x]" : "[ ]" } ?? ""
            return (starts ? marker : "~") + box
        case .note(let number, let starts):
            return starts ? "^\(number)" : "~"
        case .details(let starts):
            return starts ? "v" : "|"
        }
    }

    /// One line per row: containers, kind, then texts with their index.
    private func dump(_ rows: [MarkdownRow]) -> [String] {
        rows.map { row in
            let body: String
            switch row.kind {
            case .paragraph(let text): body = "p " + show(text)
            case .heading(let level, let text): body = "h\(level) " + show(text)
            case .code(let language, let text): body = "code(\(language ?? "")) " + show(text)
            case .source(let text): body = "src " + show(text)
            case .table(let table):
                let lines = table.rows.map { $0.map { show($0) }.joined(separator: " | ") }
                body = "table " + lines.joined(separator: " / ")
            case .summary(let text, let open): body = (open ? "open " : "shut ") + show(text)
            case .rule: body = "rule"
            case .empty: body = "empty"
            }
            return (row.containers.map { show($0) } + [body]).joined(separator: " ")
        }
    }

    private func check(
        _ source: String, _ expected: [String], file: StaticString = #filePath, line: UInt = #line
    ) {
        XCTAssertEqual(dump(rows(source)), expected, file: file, line: line)
    }

    // MARK: - Structures

    func testEmptyAndWhitespaceMessagesHaveNoRows() {
        check("", [])
        check(" \n\n ", [])
    }

    func testHeadingsParagraphsAndBreaks() {
        check("# H\n\na\nb  \nc\n\n---\n\nSetext\n===", [
            "h1 0:H", "p 1:a b\\nc", "rule", "h1 2:Setext",
        ])
    }

    func testMathStaysReadableAsProseInMessagesAndDocuments() {
        let example = #"""
            $$
            \text{Reachable} \subseteq \text{Acceptable}
            $$
            """#
        let cases = [
            (example, #"$$ \text{Reachable} \subseteq \text{Acceptable} $$"#),
            ("$$x^2$$", "$$x^2$$"),
            ("Before $x^2$ after.", "Before $x^2$ after."),
        ]
        for (source, visibleText) in cases {
            let expected: [MarkdownRow.Kind] = [.paragraph(MarkdownText(string: visibleText, blockIndex: 0))]
            let message = MarkdownMessage.contents([(ordinal: 0, source: source)]).first
            let streaming = MarkdownStream.parsed(source)
            let document = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(source))
            XCTAssertEqual(message?.rows.map(\.kind), expected, "finalized message: \(source)")
            XCTAssertEqual(streaming?.rows.map(\.kind), expected, "streaming message: \(source)")
            XCTAssertEqual(document.rows.map(\.kind), expected, "Markdown document: \(source)")
        }
    }

    func testListsNestAndNumber() {
        check("3. a\n   - b\n\n     second\n4. c", [
            "3. p 0:a", "~ - p 1:b", "~ ~ p 2:second", "4. p 3:c",
        ])
        check("- - a\n  - b\n- c", ["- - p 0:a", "~ - p 1:b", "- p 2:c"])
        check("- a\n-\n- c", ["- p 0:a", "- empty", "- p 1:c"])
        check("- > a\n  > b\n\n  c", ["- > p 0:a b", "~ p 1:c"])
    }

    func testOnlyTheFirstItemOpensItsList() {
        let opens = rows("- a\n- b\n\n1. c\n2. d").map { row -> Bool in
            guard case .item(_, _, _, let opens)? = row.containers.first else { return false }
            return opens
        }
        XCTAssertEqual(opens, [true, false, true, false])
    }

    func testTaskItems() throws {
        check("- [ ] todo **b**\n- [x] done\n- \\[ ] literal", [
            "-[ ] p 0:todo b", "-[x] p 1:done", "- p 2:[ ] literal",
        ])
        let text = try XCTUnwrap(rows("- [ ] todo **b**").first?.texts.first)
        XCTAssertEqual(
            text.spans, [.init(range: NSRange(location: 5, length: 1), style: .strong, target: nil)])
    }

    func testCode() {
        check("```swift\nlet a = 1\n\nlet b\n```\n\n    indented", [
            "code(swift) 0:let a = 1\\n\\nlet b", "code() 1:indented",
        ])
        check("before\n\n```py\nx = 1", ["p 0:before", "code(py) 1:x = 1"])
        check("```\nx\n\n```", ["code() 0:x\\n"])
        check("a\n\n```swift\n```\n\nb", ["p 0:a", "code(swift) nil:", "p 1:b"])
    }

    func testTable() {
        check("| a | b |\n|:-|-:|\n| 1 | `2` |\n| 3 |\n\nafter", [
            "table 0:a | 1:b / 2:1 | 3:2 / 4:3 | nil:", "p 5:after",
        ])
        check("| a |\n|-|\n|  |\n| 2 |\n|  |", ["table 0:a / nil: / 1:2 / nil:"])
        check("| a | b |\n| 1 | 2 |", ["p 0:| a | b | | 1 | 2 |"])
        // As on the web, cells beyond the header's columns are dropped.
        check("| a |\n|-|\n| x | extra |\n\nafter", ["table 0:a / 1:x", "p 2:after"])
        check("| a |\n|-|\n| x \\| y |", ["table 0:a / 1:x | y"])
    }

    func testQuotes() {
        check("> q\n>\n> > nested\n>\n> - item", [
            "> p 0:q", ". > p 1:nested", ". - p 2:item",
        ])
    }

    func testAnEmptyQuoteKeepsTheMarkerAroundIt() {
        check(">", ["> empty"])
        check("- >", ["- > empty"])
        check("- >\n\n  text", ["- > empty", "~ p 0:text"])
        check("- a\n- >\n- b", ["- p 0:a", "- > empty", "- p 1:b"])
        check("3. >\n4. b", ["3. > empty", "4. p 0:b"])
        check("> >\n>\n> a", ["> > empty", ". p 0:a"])
    }

    func testAnEmptyQuoteKeepsItsListOpen() {
        let opens = rows("- >\n- b").map { row -> Bool in
            guard case .item(_, _, _, let opens)? = row.containers.first else { return false }
            return opens
        }
        XCTAssertEqual(opens, [true, false])
    }

    /// The task box of an item whose only content is an empty quote, which the
    /// rows take from the item and not from its text.
    func testAnEmptyQuoteKeepsTheTaskBox() {
        let rows = MarkdownContent(ordinal: 0, document: MarkdownDocument(
            blocks: [.list(start: nil, [.init(task: true, blocks: [.quote([])])])],
            nextBlockIndex: 0)).rows
        XCTAssertEqual(dump(rows), ["-[x] > empty"])
    }

    func testTheCacheIsBounded() {
        XCTAssertEqual(MarkdownMessage.cacheCostLimit, MarkdownMessage.cacheLimit)
        XCTAssertEqual(MarkdownMessage.cacheLimit, 16 * 1024 * 1024)
    }

    func testInlineStylesAndOffsetsAreUTF16() {
        let text = rows("👩‍👩‍👧 **b** _e_ `c` ~~s~~")[0].texts[0]
        XCTAssertEqual(text.string, "👩‍👩‍👧 b e c s")
        XCTAssertEqual(
            text.spans.map { (text.string as NSString).substring(with: $0.range) },
            ["b", "e", "c", "s"])
        XCTAssertEqual(text.spans.map(\.style), [.strong, .emphasis, .code, .strikethrough])
    }

    func testCRLFMatchesLF() {
        let source = "# H\n\n- a\n- b\n\n```\nx\ny\n```\n\n| a |\n|-|\n| 1 |"
        XCTAssertEqual(
            rows(source), rows(source.replacingOccurrences(of: "\n", with: "\r\n")))
    }

    func testHTMLStaysVisibleAsSource() {
        check("a <b>x</b> y", ["p 0:a <b>x</b> y"])
        check("<div>raw</div>\n\nend", ["src 0:<div>raw</div>", "p 1:end"])
    }

    func testFootnotesFollowTheBody() {
        check("text[^1]\n\n[^1]: note\n\n    more\n\nend", [
            "p 0:text1", "p 1:end", "^1 p 2:note", "~ p 3:more",
        ])
        check("a[^1]", ["p 0:a[^1]"])
        check("a\n\n[^n]: note\n\n    more\n\nend", [
            "p 0:a", "p 1:[^n]: note", "p 2:more", "p 3:end",
        ])
        let content = MarkdownContent(
            ordinal: 0, document: MarkdownParser.parse("a[^1]\n\n[^1]: n"))
        XCTAssertEqual(content.notesStart, 1)
        XCTAssertNil(MarkdownContent(ordinal: 0, document: MarkdownParser.parse("a")).notesStart)
    }

    func testDisclosuresHoldTheirBodiesRows() {
        check("<details><summary>S *e*</summary>\n\n- a\n\nb\n\n</details>\n\nend", [
            "v shut 0:S e", "| - p 1:a", "| p 2:b", "p 3:end",
        ])
        check("<details open><summary></summary>b</details>", ["v open nil:", "| p 0:b"])
        check("a\n<details><summary>S", ["p 0:a <details><summary>S"])
        let rows = rows("x\n\n<details><summary>S</summary>b</details>\n\ny")
        XCTAssertEqual(rows.map(\.summary), [nil, nil, 1, nil])
    }

    func testDefinitions() {
        check("[r][1] end\n\n[1]: https://x.y", ["p 0:r end"])
        check("a\n\n[unused]: https://x.y\n\nb", ["p 0:a", "p 1:b"])
    }

    // MARK: - block_index

    func testGoldenBlockIndexTable() {
        check("- ```\n  code\n  ```\n- next", ["- code() 0:code", "- p 1:next"])
        check("- one\n\n  two\n\n  - nested\n- last", [
            "- p 0:one", "~ p 1:two", "~ - p 2:nested", "- p 3:last",
        ])
        check("> - a\n> - b\n\nend", ["> - p 0:a", ". - p 1:b", "p 2:end"])
        check("> a\n\n<!-- -->\n\n> b", ["> p 0:a", "src 1:<!-- -->", "> p 2:b"])
        check("a\n\n<div>x</div>\n\nb", ["p 0:a", "src 1:<div>x</div>", "p 2:b"])
        check("| a | b |\n|-|-|\n|  | 2 |", ["table 0:a | 1:b / nil: | 2:2"])
        check("![](https://x.y/i.png) t", ["p 0:Image t"])
        check("a\n\n---\n\nb", ["p 0:a", "rule", "p 1:b"])
    }

    func testBlockIndexRunsAcrossTextContentAroundAToolUse() {
        let contents = MarkdownMessage.contents([(0, "a\n\nb"), (2, "c")])
        let rows = contents.flatMap(\.rows)
        XCTAssertEqual(dump(rows), ["p 0:a", "p 1:b", "p 2:c"])
        XCTAssertEqual(rows.map(\.id), [
            .init(content: 0, ordinal: 0), .init(content: 0, ordinal: 1),
            .init(content: 2, ordinal: 0),
        ])
    }

    func testBlockIndexesAreContiguousAndRowsNumberedInOrder() {
        let source = """
            # H

            - a
              - b
            - [x] c

            > q[^1]

            | a | b |
            |-|-|
            |  | d |

            [^1]: n
            """
        let document = MarkdownParser.parse(source, firstBlockIndex: 5)
        let rows = MarkdownContent(ordinal: 3, document: document).rows
        let indexes = rows.flatMap { $0.texts.compactMap(\.blockIndex) }
        XCTAssertEqual(indexes, Array(5..<document.nextBlockIndex))
        XCTAssertEqual(rows.map(\.id.ordinal), Array(rows.indices.dropLast()) + [0])
        XCTAssertEqual(rows.map(\.id.isNote), rows.indices.map { $0 == rows.count - 1 })
        XCTAssertEqual(Set(rows.map(\.id.content)), [3])
    }

    // MARK: - Links

    /// Web and mail URLs, and for a link (never an image) the paths into Phoenix.
    func testOnlyAbsoluteWebAndMailURLsAndPhoenixPathsBecomeLinks() {
        let cases: [(String, String?)] = [
            ("https://x.y/a", "https://x.y/a"), ("http://x.y", "http://x.y"),
            ("HTTPS://x.y", "HTTPS://x.y"), ("mailto:a@b.c", "mailto:a@b.c"),
            ("javascript:alert(1)", nil), ("JavaScript:alert(1)", nil),
            ("data:text/html,x", nil), ("file:///etc/passwd", nil), ("FiLe:///etc/passwd", nil),
            ("tel:123", nil), ("sms:123", nil), ("phoenix://open", nil),
            ("foo/bar", nil), ("//x.y/a", nil), ("https:", nil), ("#frag", nil),
        ]
        for (destination, expected) in cases {
            for source in ["[t](\(destination))", "![t](\(destination))"] {
                let text = rows(source).first?.texts.first
                XCTAssertEqual(text?.string, "t", source)
                let target = expected.flatMap { URL(string: $0) }.map(MarkdownText.Target.link)
                XCTAssertEqual(text?.spans.first?.target, target, source)
            }
        }
        let link = rows("[t](/c/foo)").first?.texts.first
        XCTAssertEqual(link?.spans.first?.target, URL(string: "/c/foo").map(MarkdownText.Target.link))
        XCTAssertNil(rows("![t](/c/foo)").first?.texts.first?.spans.first?.target)
    }

    func testImagesBecomeTextWithoutAttachmentCharacters() {
        for source in ["![](https://x.y/i.png)", "![alt](https://x.y/i.png)", "![](file:///i.png)"] {
            for text in rows(source).flatMap(\.texts) {
                XCTAssertFalse(text.string.contains("\u{FFFC}"), source)
                XCTAssertFalse(text.string.isEmpty, source)
            }
        }
    }

    // MARK: - Streaming

    func testSettledRowsKeepIdentityAndValueAcrossPrefixes() {
        let source = """
            # Title

            First paragraph with **bold** text.

            - one
            - two
              - nested

            1. first
            2. second

            > quoted

            ```swift
            let a = 1

            let b = 2
            ```

            Last paragraph.
            """
        var previous: [MarkdownRow] = []
        for end in source.indices {
            let next = rows(String(source[...end]))
            let settled = settledCount(previous)
            XCTAssertEqual(
                Array(next.prefix(settled)), Array(previous.prefix(settled)),
                "after \(source[...end].suffix(20))")
            previous = next
        }
        XCTAssertEqual(previous, rows(source))
        XCTAssertGreaterThan(settledCount(previous), 5)
    }

    /// Rows before the last top-level block: a row with no containers, or the
    /// run of contained rows at the end.
    private func settledCount(_ rows: [MarkdownRow]) -> Int {
        guard var index = rows.indices.last else { return 0 }
        while index > 0, !rows[index].containers.isEmpty, !rows[index - 1].containers.isEmpty {
            index -= 1
        }
        return index
    }

    func testNotesKeepTheirIdentityWhileTheBodyGrows() {
        let head = "a[^1] b[^2]\n\n[^1]: one\n\n[^2]: two\n\n"
        let body = "# More\n\ntext\n\n- x\n- y\n\nlast"
        var previous: [MarkdownRow] = []
        for end in body.indices {
            let all = rows(head + body[...end])
            let notes = all.filter(\.id.isNote)
            XCTAssertEqual(notes.map(\.id), [
                .init(content: 0, ordinal: 0, isNote: true),
                .init(content: 0, ordinal: 1, isNote: true),
            ])
            XCTAssertEqual(notes.map(\.texts[0].string), ["one", "two"])
            let shown = all.filter { !$0.id.isNote }
            let settled = settledCount(previous)
            XCTAssertEqual(Array(shown.prefix(settled)), Array(previous.prefix(settled)))
            XCTAssertEqual(Set(all.map(\.id)).count, all.count)
            previous = shown
        }
        XCTAssertGreaterThan(previous.count, 4)
    }

    // MARK: - Cache

    func testTheCacheCountsWhatItKeepsAndEvicts() {
        let source = String(repeating: "-\n", count: 10_000)
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(source))
        let cost = MarkdownMessage.cost(source, content)
        XCTAssertGreaterThan(cost, 100 * content.rows.count)
        MarkdownMessage.removeAllCached()
        let parsed = { (ordinal: Int) -> Int in
            let before = MarkdownMessage.parseCount
            _ = MarkdownMessage.contents([(ordinal, source)])
            return MarkdownMessage.parseCount - before
        }
        XCTAssertEqual(parsed(0), 1)
        XCTAssertEqual(parsed(0), 0)
        let fill = 3 * MarkdownMessage.cacheLimit / cost
        for ordinal in 1...fill { XCTAssertEqual(parsed(ordinal), 1) }
        XCTAssertEqual((0...fill).map(parsed).contains(1), true, "nothing was evicted")
        MarkdownMessage.removeAllCached()
    }

    func testACachedSourceIsNotParsedAgain() {
        MarkdownMessage.removeAllCached()
        let sources: [(ordinal: Int, source: String)] = [(0, "a **b**"), (2, "c")]
        let first = MarkdownMessage.contents(sources)
        let count = MarkdownMessage.parseCount
        XCTAssertEqual(MarkdownMessage.contents(sources), first)
        XCTAssertEqual(MarkdownMessage.parseCount, count)
        // The same text elsewhere in the message has another identity.
        for ordinal in [1, 3] {
            let row = MarkdownMessage.contents([(ordinal, "c")])[0].rows[0]
            XCTAssertEqual(row.id, MarkdownRowID(content: ordinal, ordinal: 0))
            XCTAssertEqual(row.texts[0].blockIndex, 0)
        }
        // After another text it has other indexes.
        XCTAssertEqual(
            MarkdownMessage.contents([(0, "x"), (2, "c")])[1].rows[0].texts[0].blockIndex, 1)
    }

    func testTheCacheDistinguishesCanonicallyEquivalentSources() {
        let composed = MarkdownMessage.contents([(0, "\u{E9}")])[0].rows[0].texts[0].string
        let decomposed = MarkdownMessage.contents([(0, "e\u{301}")])[0].rows[0].texts[0].string
        XCTAssertEqual(composed.utf16.count, 1)
        XCTAssertEqual(decomposed.utf16.count, 2)
    }
}
