import XCTest
@testable import PhoenixMobile

final class MarkdownDocumentTests: XCTestCase {
    /// One line per block: containers, kind, then texts with their index.
    private func dump(_ document: MarkdownDocument) -> [String] {
        document.blocks.map { block in
            let containers = block.containers.map { container -> String in
                switch container {
                case .quote: return ">"
                case .item(let ordinal, let starts, let task):
                    let marker = ordinal.map { "\($0)." } ?? "-"
                    let box = task.map { $0 ? "[x]" : "[ ]" } ?? ""
                    return (starts ? marker : "~") + box
                }
            }.joined(separator: " ")
            func show(_ text: MarkdownText) -> String {
                "\(text.blockIndex.map(String.init) ?? "nil"):\(text.string.replacingOccurrences(of: "\n", with: "\\n"))"
            }
            let body: String = switch block.kind {
            case .paragraph(let text): "p \(show(text))"
            case .heading(let level, let text): "h\(level) \(show(text))"
            case .code(let language, let text): "code(\(language ?? "")) \(show(text))"
            case .source(let text): "src \(show(text))"
            case .table(let table):
                "table " + table.rows.map { $0.map(show).joined(separator: " | ") }.joined(separator: " / ")
            case .rule: "rule"
            }
            return containers.isEmpty ? body : "\(containers) \(body)"
        }
    }

    private func check(
        _ source: String, _ expected: [String], file: StaticString = #filePath, line: UInt = #line
    ) {
        XCTAssertEqual(dump(.parse(source)), expected, file: file, line: line)
    }

    // MARK: - Structures

    func testEmptyAndWhitespaceMessagesHaveNoBlocks() {
        check("", [])
        check(" \n\n ", [])
    }

    func testHeadingsParagraphsAndBreaks() {
        check("# H\n\na\nb  \nc\n\n---\n\nSetext\n===", [
            "h1 0:H", "p 1:a b\\nc", "rule", "h1 2:Setext",
        ])
    }

    func testListsNestAndNumber() {
        check("3. a\n   - b\n\n     second\n4. c", [
            "3. p 0:a", "~ - p 1:b", "~ ~ p 2:second", "4. p 3:c",
        ])
    }

    func testTaskItems() {
        check("- [ ] todo **b**\n- [x] done\n- \\[ ] literal\n- [ ]", [
            "-[ ] p 0:todo b", "-[x] p 1:done", "- p 2:[ ] literal", "- p 3:[ ]",
        ])
        let block = MarkdownDocument.parse("- [ ] todo **b**").blocks[0]
        XCTAssertEqual(block.texts[0].spans, [
            .init(range: NSRange(location: 5, length: 1), style: .strong, link: nil),
        ])
    }

    func testCode() {
        check("```swift\nlet a = 1\n\nlet b\n```\n\n    indented", [
            "code(swift) 0:let a = 1\\n\\nlet b", "code() 1:indented",
        ])
        check("before\n\n```py\nx = 1", ["p 0:before", "code(py) 1:x = 1"])
        check("```\nx\n\n```", ["code() 0:x\\n"])
    }

    func testTable() {
        check("| a | b |\n|:-|-:|\n| 1 | `2` |\n| 3 |\n\nafter", [
            "table 0:a | 1:b / 2:1 | 3:2 / 4:3 | nil:", "p 5:after",
        ])
        // An empty row keeps its place; one at the end has nothing to show.
        check("| a |\n|-|\n|  |\n| 2 |\n|  |", ["table 0:a / nil: / 1:2"])
        guard case .table(let table) = MarkdownDocument.parse("| a | b |\n|:-|-:|\n| 1 | 2 |").blocks[0].kind
        else { return XCTFail("expected a table") }
        XCTAssertEqual(table.alignments, [.leading, .trailing])
        check("| a | b |\n| 1 | 2 |", ["p 0:| a | b | | 1 | 2 |"])
    }

    func testQuotes() {
        check("> q\n>\n> > nested\n>\n> - item", [
            "> p 0:q", "> > p 1:nested", "> - p 2:item",
        ])
    }

    func testInlineStylesAndOffsetsAreUTF16() {
        let text = MarkdownDocument.parse("👩‍👩‍👧 **b** _e_ `c` ~~s~~").blocks[0].texts[0]
        XCTAssertEqual(text.string, "👩‍👩‍👧 b e c s")
        let styled = text.spans.map {
            ((text.string as NSString).substring(with: $0.range), $0.style)
        }
        XCTAssertEqual(styled.map(\.0), ["b", "e", "c", "s"])
        XCTAssertEqual(styled.map(\.1), [.strong, .emphasis, .code, .strikethrough])
    }

    func testCRLFMatchesLF() {
        let source = "# H\n\n- a\n- b\n\n```\nx\ny\n```\n\n| a |\n|-|\n| 1 |"
        XCTAssertEqual(
            MarkdownDocument.parse(source),
            MarkdownDocument.parse(source.replacingOccurrences(of: "\n", with: "\r\n")))
    }

    func testHTMLStaysVisibleAsSource() {
        check("a <b>x</b> y", ["p 0:a <b>x</b> y"])
        check("<div>raw</div>\n\nend", ["src 0:<div>raw</div>", "p 1:end"])
    }

    func testEveryDetailsFormStaysSource() {
        check("<details><summary>S</summary>body</details>", [
            "src 0:<details><summary>S</summary>body</details>",
        ])
        check("<details>\n<summary>S</summary>\n\nbody **b**\n\n</details>", [
            "src 0:<details>\\n<summary>S</summary>", "p 1:body b", "src 2:</details>",
        ])
    }

    // MARK: - Structures Foundation would lose

    func testTableRowWithExcessCellsKeepsTheWholeTableAsSource() {
        check("| a |\n|-|\n| x | extra |\n\nafter", [
            "src 0:| a |\\n|-|\\n| x | extra |", "p 1:after",
        ])
        check("| a |\n|-|\n| x \\| y |", ["table 0:a / 1:x | y"])
    }

    func testExtendedAttributesStaySource() {
        check("say ^[hi](foo: 1) now", ["src 0:say ^[hi](foo: 1) now"])
        check("say `^[hi](foo: 1)` now", ["p 0:say ^[hi](foo: 1) now"])
    }

    func testFootnotesStaySourceWithTheirDefinition() {
        check("text[^1]\n\n[^1]: note\n\nend", ["src 0:text[^1]", "src 1:[^1]: note", "p 2:end"])
        check("a[^1]", ["p 0:a[^1]"])
    }

    func testDefinitions() {
        check("[r][1] end\n\n[1]: https://x.y", ["p 0:r end"])
        check("a\n\n[unused]: https://x.y\n\nb", ["p 0:a", "src 1:[unused]: https://x.y", "p 2:b"])
    }

    func testEmptyFenceIsSource() {
        check("a\n\n```swift\n```\n\nb", ["p 0:a", "src 1:```swift\\n```", "p 2:b"])
    }

    // MARK: - block_index

    func testGoldenBlockIndexTable() {
        check("- ```\n  code\n  ```\n- next", ["- code() 0:code", "- p 1:next"])
        check("- one\n\n  two\n\n  - nested\n- last", [
            "- p 0:one", "~ p 1:two", "~ - p 2:nested", "- p 3:last",
        ])
        check("> - a\n> - b\n\nend", ["> - p 0:a", "> - p 1:b", "p 2:end"])
        check("a\n\n<div>x</div>\n\nb", ["p 0:a", "src 1:<div>x</div>", "p 2:b"])
        check("| a | b |\n|-|-|\n|  | 2 |", ["table 0:a | 1:b / nil: | 2:2"])
        check("![](https://x.y/i.png) t", ["p 0:Image t"])
        check("a\n\n---\n\nb", ["p 0:a", "rule", "p 1:b"])
    }

    func testBlockIndexRunsAcrossTextContentAroundAToolUse() {
        let documents = MarkdownDocument.message([
            (ordinal: 0, source: "a\n\nb"), (ordinal: 2, source: "c"),
        ])
        XCTAssertEqual(documents.flatMap { dump($0) }, ["p 0:a", "p 1:b", "p 2:c"])
        XCTAssertEqual(documents.flatMap { $0.blocks.map(\.id) }, [
            .init(content: 0, ordinal: 0), .init(content: 0, ordinal: 1), .init(content: 2, ordinal: 0),
        ])
    }

    // MARK: - Links

    func testOnlyAbsoluteWebAndMailURLsBecomeLinks() {
        let cases: [(String, String?)] = [
            ("https://x.y/a", "https://x.y/a"), ("http://x.y", "http://x.y"),
            ("HTTPS://x.y", "HTTPS://x.y"), ("mailto:a@b.c", "mailto:a@b.c"),
            ("javascript:alert(1)", nil), ("JavaScript:alert(1)", nil),
            ("data:text/html,x", nil), ("file:///etc/passwd", nil), ("FiLe:///etc/passwd", nil),
            ("tel:123", nil), ("sms:123", nil), ("phoenix://open", nil),
            ("/c/foo", nil), ("foo/bar", nil), ("//x.y/a", nil), ("https:", nil), ("#frag", nil),
        ]
        for (destination, expected) in cases {
            for source in ["[t](\(destination))", "![t](\(destination))"] {
                let text = MarkdownDocument.parse(source).blocks.first?.texts.first
                XCTAssertEqual(text?.string, "t", source)
                XCTAssertEqual(text?.spans.first?.link?.absoluteString, expected, source)
            }
        }
    }

    func testImagesBecomeTextWithoutAttachmentCharacters() {
        for source in ["![](https://x.y/i.png)", "![alt](https://x.y/i.png)", "![](file:///i.png)"] {
            for text in MarkdownDocument.parse(source).blocks.flatMap(\.texts) {
                XCTAssertFalse(text.string.contains("\u{FFFC}"), source)
                XCTAssertFalse(text.string.isEmpty, source)
            }
        }
    }

    // MARK: - Streaming

    private let streamingFixture = """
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

    func testSettledBlocksKeepIdentityAndValueAcrossPrefixes() {
        let boundaries = streamingFixture.indices
        var previous: [MarkdownBlock] = []
        for end in boundaries {
            let blocks = MarkdownDocument.parse(String(streamingFixture[...end])).blocks
            let settled = settledCount(previous)
            XCTAssertEqual(
                Array(blocks.prefix(settled)), Array(previous.prefix(settled)),
                "after \(streamingFixture[...end].suffix(20))")
            previous = blocks
        }
        XCTAssertEqual(previous, MarkdownDocument.parse(streamingFixture).blocks)
    }

    /// Blocks before the last top-level block: a block with no containers, or
    /// the run of contained blocks at the end.
    private func settledCount(_ blocks: [MarkdownBlock]) -> Int {
        guard var index = blocks.indices.last else { return 0 }
        while index > 0, !blocks[index].containers.isEmpty, !blocks[index - 1].containers.isEmpty {
            index -= 1
        }
        return index
    }

    func testAmbiguousPrefixesEndAtTheOneShotParse() {
        for source in [
            "[r][1]\n\n[1]: https://x.y", "Title\n===", "a | b\n--|--\n1 | 2",
            "<div>\nx\n</div>\n\nend",
        ] {
            for end in source.indices { _ = MarkdownDocument.parse(String(source[...end])) }
            XCTAssertEqual(MarkdownDocument.parse(source), MarkdownDocument.parse(String(source)))
        }
    }

    // MARK: - Text preservation

    private struct Generator {
        var state: UInt64
        var counter = 0

        mutating func pick(_ upper: Int) -> Int {
            state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return Int((state >> 33) % UInt64(upper))
        }

        mutating func word() -> String {
            counter += 1
            return "w\(counter)q"
        }

        mutating func prose() -> String {
            (0...pick(3)).map { _ in
                let word = word()
                switch pick(8) {
                case 0: return "**\(word)**"
                case 1: return "_\(word)_"
                case 2: return "`\(word)`"
                case 3: return "[\(word)](https://x.y/z)"
                case 4: return "~~\(word)~~"
                case 5: return "<b>\(word)</b>"
                default: return word
                }
            }.joined(separator: " ")
        }

        mutating func block(depth: Int = 0) -> String {
            switch pick(depth > 1 ? 4 : 10) {
            case 0: return "# \(prose())"
            case 1: return prose() + "\n" + prose()
            case 2: return "```swift\n\(word())\n\n\(word())\n```"
            case 3: return prose()
            case 4: return "- \(prose())\n- \(prose())\n  - \(prose())"
            case 5: return "1. \(prose())\n\n   \(prose())\n2. \(prose())"
            case 6: return "| \(word()) | \(word()) |\n|-|-|\n| \(word()) | \(word()) |\n| \(word()) |"
            case 7: return block(depth: depth + 1).split(separator: "\n", omittingEmptySubsequences: false)
                .map { "> \($0)" }.joined(separator: "\n")
            case 8: return "<div>\n\(word())\n</div>"
            default: return "| \(word()) |\n|-|\n| \(word()) | \(word()) |"
            }
        }

        mutating func document() -> String {
            (0...pick(4)).map { _ in block() }.joined(separator: "\n\n")
        }
    }

    func testEveryWordAppearsInExactlyOneBlockIncludingWhenTruncated() throws {
        let pattern = try NSRegularExpression(pattern: "w[0-9]+q")
        func words(_ text: String) -> [String] {
            pattern.matches(in: text, range: NSRange(text.startIndex..., in: text))
                .map { (text as NSString).substring(with: $0.range) }
        }
        for seed in 1...60 {
            var generator = Generator(state: UInt64(seed) &* 0x9E37_79B9_7F4A_7C15)
            let source = generator.document()
            for end in source.indices {
                let prefix = String(source[...end])
                let document = MarkdownDocument.parse(prefix)
                let shown = document.blocks.flatMap { $0.texts.map(\.string) }
                    .joined(separator: "\u{1}")
                XCTAssertEqual(
                    words(shown).sorted(), words(prefix).sorted(),
                    "seed \(seed) prefix:\n\(prefix)")
                if words(shown).sorted() != words(prefix).sorted() { return }
            }
        }
    }

    func testBlockIndexesAreContiguousInReadingOrder() {
        for seed in 1...200 {
            var generator = Generator(state: UInt64(seed))
            let document = MarkdownDocument.parse(generator.document(), firstBlockIndex: 5)
            let indexes = document.blocks.flatMap { $0.texts.compactMap(\.blockIndex) }
            XCTAssertEqual(indexes, Array(5..<document.nextBlockIndex))
            XCTAssertEqual(document.blocks.map(\.id.ordinal), Array(document.blocks.indices))
        }
    }
}
