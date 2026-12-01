import XCTest
@testable import PhoenixMobile

/// Damaged buffers must throw, never trap. The sample covers every block kind.
final class MarkdownWireTests: XCTestCase {
    private func word(_ value: UInt32) -> [UInt8] {
        (0..<4).map { UInt8(truncatingIfNeeded: value >> (8 * UInt32($0))) }
    }

    /// Joins parts. A chain of `+` over arrays is too slow to type-check.
    private func join(_ parts: [UInt8]...) -> [UInt8] {
        var bytes: [UInt8] = []
        for part in parts { bytes.append(contentsOf: part) }
        return bytes
    }

    private func string(_ value: String) -> [UInt8] {
        join(word(UInt32(value.utf8.count)), Array(value.utf8))
    }

    private func span(_ lower: UInt32, _ upper: UInt32, style: UInt8, kind: UInt8, _ value: UInt32) -> [UInt8] {
        join(word(lower), word(upper), [style, kind], word(value))
    }

    private func text(_ value: String, index: UInt32?, links: [String] = [], spans: [[UInt8]] = []) -> [UInt8] {
        var bytes = string(value)
        bytes.append(index == nil ? 0 : 1)
        bytes.append(contentsOf: word(index ?? 0))
        bytes.append(contentsOf: word(UInt32(links.count)))
        for link in links { bytes.append(contentsOf: string(link)) }
        bytes.append(contentsOf: word(UInt32(spans.count)))
        for span in spans { bytes.append(contentsOf: span) }
        return bytes
    }

    private func document(next: UInt32, blocks: [UInt8]...) -> [UInt8] {
        var bytes = join([2], word(next), word(UInt32(blocks.count)))
        for block in blocks { bytes.append(contentsOf: block) }
        return bytes
    }

    private var sample: [UInt8] {
        let links = ["https://x.y"]
        let paragraph = text("👩 b1", index: 0, links: links, spans: [
            span(0, 2, style: 1, kind: 0, 0),
            span(3, 4, style: 2, kind: 1, 0),
            span(4, 5, style: 0, kind: 2, 1),
        ])
        let note = text("abcd", index: 6, links: links, spans: [
            span(2, 3, style: 2, kind: 1, 0),
            span(3, 4, style: 0, kind: 2, 1),
        ])
        return document(
            next: 9,
            blocks: join([0], paragraph),
            join([1, 2], text("H", index: 1)),
            join([2, 1], string("swift"), text("", index: nil)),
            join([3], word(1), [7], text("<b>", index: 2)),
            join([4, 1], word(3), word(0), word(1), [2], word(1), [0], text("ab", index: 3)),
            join([5], word(1), [2], word(1), text("h", index: 4), text("c", index: 5)),
            [6],
            join([8], word(1), word(1), word(1), [0], note),
            join([9, 1], text("S", index: 7), word(1), [0], text("B", index: 8)))
    }

    func testSampleDecodes() throws {
        let document = try MarkdownWire.decode(sample)
        XCTAssertEqual(document.nextBlockIndex, 9)
        XCTAssertEqual(document.blocks.count, 9)
        guard case .paragraph(let text) = document.blocks[0] else { return XCTFail("paragraph") }
        XCTAssertEqual(text.string, "👩 b1")
        XCTAssertEqual(text.spans.map(\.range), [
            NSRange(location: 0, length: 2), NSRange(location: 3, length: 1), NSRange(location: 4, length: 1),
        ])
        XCTAssertEqual(text.spans.map(\.target), [nil, .link(URL(string: "https://x.y")!), .footnote(1)])
        guard case .list(let start, let items) = document.blocks[4] else { return XCTFail("list") }
        XCTAssertEqual(start, 3)
        XCTAssertEqual(items.map(\.task), [true])
        guard case .table(let table) = document.blocks[5] else { return XCTFail("table") }
        XCTAssertEqual(table.alignments, [.center])
        XCTAssertEqual(table.rows.map { $0.map(\.string) }, [["h"], ["c"]])
    }

    func testEveryTruncationThrows() {
        for length in 0..<sample.count {
            XCTAssertThrowsError(try MarkdownWire.decode(Array(sample.prefix(length))), "\(length)")
        }
    }

    func testEveryByteMayBeCorrupted() {
        for index in sample.indices {
            for value in [0, 1, 2, 9, 0x7F, 0x80, 0xFF] as [UInt8] {
                var damaged = sample
                damaged[index] = value
                _ = try? MarkdownWire.decode(damaged)
            }
        }
    }

    func testRandomBuffersReturn() {
        var state: UInt64 = 0x9E37_79B9_7F4A_7C15
        func next() -> UInt8 {
            state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return UInt8(truncatingIfNeeded: state >> 33)
        }
        for length in 0..<3_000 {
            var bytes: [UInt8] = [2]
            for _ in 0..<length % 200 { bytes.append(next() % 12) }
            _ = try? MarkdownWire.decode(bytes)
        }
    }

    private func refuses(
        _ bytes: [UInt8], _ failure: MarkdownWire.Failure, line: UInt = #line
    ) {
        XCTAssertThrowsError(try MarkdownWire.decode(bytes), line: line) {
            XCTAssertEqual($0 as? MarkdownWire.Failure, failure, line: line)
        }
    }

    private func refuses(
        block: [UInt8], _ failure: MarkdownWire.Failure, line: UInt = #line
    ) {
        refuses(document(next: 1, blocks: block), failure, line: line)
    }

    /// The string, with the spans given and one link.
    private func paragraph(_ string: String, _ spans: [UInt8]...) -> [UInt8] {
        join([0], text(string, index: 0, links: ["https://x.y"], spans: spans))
    }

    func testEveryFieldIsReadAsItIsWritten() throws {
        func decode(_ block: [UInt8]) throws -> MarkdownBlock {
            let document = try MarkdownWire.decode(document(next: 0x0403_0201, blocks: block))
            XCTAssertEqual(document.nextBlockIndex, 0x0403_0201)
            return try XCTUnwrap(document.blocks.first)
        }
        let a = text("a", index: 0x0102_0304)
        let expected = MarkdownText(string: "a", blockIndex: 0x0102_0304)
        XCTAssertEqual(try decode(join([0], a)), .paragraph(expected))
        XCTAssertEqual(try decode(join([0], text("a", index: nil))), .paragraph(MarkdownText(string: "a")))
        XCTAssertEqual(
            try decode(join([0], text("a", index: 0))),
            .paragraph(MarkdownText(string: "a", blockIndex: 0)))
        // The index is nil because the flag says so, whatever the word holds.
        let unflagged = join(string("a"), [0], word(5), word(0), word(0))
        XCTAssertEqual(try decode(join([7], unflagged)), .source(MarkdownText(string: "a")))
        for level in 1...6 {
            XCTAssertEqual(
                try decode(join([1, UInt8(level)], a)), .heading(level: level, expected))
        }
        XCTAssertEqual(try decode(join([2, 0], a)), .code(language: nil, expected))
        XCTAssertEqual(try decode(join([2, 1], string("x"), a)), .code(language: "x", expected))
        XCTAssertEqual(try decode(join([3], word(1), [6])), .quote([.rule]))
        let items = join(word(3), [0], word(0), [1], word(0), [2], word(1), [6])
        let decoded = [
            MarkdownItem(task: nil, blocks: []),
            MarkdownItem(task: false, blocks: []),
            MarkdownItem(task: true, blocks: [.rule]),
        ]
        let low = word(0x0403_0201), high = word(0x0807_0605)
        XCTAssertEqual(
            try decode(join([4, 1], low, high, items)), .list(start: 0x0807_0605_0403_0201, decoded))
        XCTAssertEqual(try decode(join([4, 1], word(0), word(0), items)), .list(start: 0, decoded))
        XCTAssertEqual(try decode(join([4, 0], low, high, items)), .list(start: nil, decoded))
        for (flag, open) in [(0, false), (1, true)] as [(UInt8, Bool)] {
            let body = join(a, word(1), [6])
            XCTAssertEqual(
                try decode(join([9, flag], body)), .details(open: open, summary: expected, [.rule]))
        }
        let empty = text("", index: nil)
        let row = join(empty, a, empty, empty)
        let cells = [MarkdownText(string: ""), expected, MarkdownText(string: ""), MarkdownText(string: "")]
        XCTAssertEqual(
            try decode(join([5], word(4), [0, 1, 2, 3], word(1), row, row)),
            .table(MarkdownTable(
                alignments: [.unspecified, .left, .center, .right], rows: [cells, cells])))
        XCTAssertEqual(
            try decode(join([8], word(2), word(1), word(0), word(0x0102_0304), word(1), [6])),
            .footnotes([
                MarkdownFootnote(number: 1, blocks: []),
                MarkdownFootnote(number: 0x0102_0304, blocks: [.rule]),
            ]))
    }

    func testEveryStyleAndTargetIsReadAsItIsWritten() throws {
        let styles: [(UInt8, MarkdownText.Style)] = [
            (1, .emphasis), (2, .strong), (4, .code), (8, .strikethrough), (15, .all), (0, []),
        ]
        let url = try XCTUnwrap(URL(string: "https://x.y"))
        let targets: [(UInt8, UInt32, MarkdownText.Target?)] = [
            (0, 0, nil), (1, 0, .link(url)), (2, 258, .footnote(258)),
        ]
        for (bits, style) in styles {
            for (kind, value, target) in targets {
                let bytes = paragraph("abc", span(1, 3, style: bits, kind: kind, value))
                let document = try MarkdownWire.decode(document(next: 1, blocks: bytes))
                let range = NSRange(location: 1, length: 2)
                let text = MarkdownText(
                    string: "abc",
                    spans: [.init(range: range, style: style, target: target)],
                    blockIndex: 0)
                XCTAssertEqual(document.blocks, [.paragraph(text)])
            }
        }
    }

    func testOtherVersionsAreRefused() {
        for version in [0, 1, 3, 255] as [UInt8] {
            refuses([version] + sample.dropFirst(), .version)
        }
    }

    func testSpansAreInOrderAndInTheText() {
        let one = span(0, 2, style: 1, kind: 0, 0)
        refuses(block: paragraph("abcd", one, span(1, 3, style: 1, kind: 0, 0)), .span)
        refuses(block: paragraph("abcd", span(2, 1, style: 1, kind: 0, 0)), .span)
        refuses(block: paragraph("abcd", span(0, 5, style: 1, kind: 0, 0)), .span)
        refuses(block: paragraph("abcd", span(5, 5, style: 1, kind: 0, 0)), .span)
        // Units, not bytes: the mark takes three bytes and one unit.
        refuses(block: paragraph("\u{FEFF}", span(0, 2, style: 1, kind: 0, 0)), .span)
    }

    func testUnknownValuesAreRefused() {
        let a = text("a", index: 0)
        refuses(block: [10], .tag)
        refuses(block: join([9, 2], a, word(0)), .tag)
        for level in [0, 7, 255] as [UInt8] { refuses(block: join([1, level], a), .tag) }
        refuses(block: join([2, 2], string("x"), a), .tag)
        refuses(block: join([4, 2], word(0), word(0), word(0)), .tag)
        refuses(block: join([4, 0], word(0), word(0), word(1), [3], word(0)), .tag)
        refuses(block: join([5], word(1), [4], word(0), a), .tag)
        refuses(block: join([0], string("a"), [2], word(0), word(0), word(0)), .tag)
        refuses(block: paragraph("a", span(0, 1, style: 16, kind: 0, 0)), .tag)
        refuses(block: paragraph("a", span(0, 1, style: 0, kind: 3, 0)), .tag)
        refuses(block: paragraph("a", span(0, 1, style: 0, kind: 1, 1)), .tag)
        refuses(block: paragraph("a", span(0, 1, style: 0, kind: 1, .max)), .tag)
    }

    func testTextThatIsNotUTF8IsRefused() {
        for bytes in [[0xFF], [0xC3], [0xC0, 0x80], [0xED, 0xA0, 0x80], [0x61, 0xE2, 0x82]] as [[UInt8]] {
            let string = join(word(UInt32(bytes.count)), bytes)
            refuses(block: join([0], string, [0], word(0), word(0), word(0)), .text)
        }
    }

    func testBytesLeftOverAreRefused() {
        refuses(sample + [0], .trailing)
    }

    func testEveryCountIsBoundedByTheBytesLeft() {
        refuses(join([2], word(0), word(1)), .truncated)
        refuses(block: join([0], word(5), [0x61]), .truncated)
        refuses(block: join([4, 0], word(0), word(0), word(2), [0], word(0)), .truncated)
        refuses(block: join([8], word(2), word(1), word(0)), .truncated)
        refuses(block: join([5], word(3), [0]), .truncated)
        let noLinks = join(string("a"), [0], word(0))
        refuses(block: join([0], noLinks, word(2), string("")), .truncated)
        refuses(block: join([0], noLinks, word(0), word(2), span(0, 1, style: 1, kind: 0, 0)), .truncated)
        // A row is as many cells as there are columns, and there is always a header.
        let cell = text("", index: nil)
        refuses(block: join([5], word(1), [0], word(1), cell), .truncated)
        refuses(block: join([5], word(2), [0, 0], word(1), cell, cell, cell), .truncated)
        refuses(block: join([5], word(1), [0], word(0)), .truncated)
        refuses(block: join([5], word(0), word(1)), .truncated)
        // Rows are claimed before any is read, and leave less for what is in them.
        refuses(block: join([5], word(1), [0], word(.max), cell), .claims)
        let wide = text(String(repeating: "x", count: 100), index: nil)
        refuses(block: join([5], word(1), [0], word(6), wide), .claims)
        XCTAssertEqual(
            try MarkdownWire.decode(document(next: 0, blocks: join([5], word(0), word(0)))).blocks,
            [.table(MarkdownTable(alignments: [], rows: [[]]))])
    }

    /// A count is refused before its elements are read: each first element here
    /// would be refused for another reason.
    func testEveryCountKnowsTheSizeOfItsElements() {
        let pad = [UInt8](repeating: 0, count: 8)
        refuses(block: join([4, 0], word(0), word(0), word(2), [3], pad), .truncated)
        refuses(block: join([8], word(2), word(1), word(1), [10], [0, 0, 0, 0, 0, 0]), .truncated)
        let noLinks = join(string("a"), [0], word(0))
        refuses(block: join([0], noLinks, word(2), word(1), [0xFF, 0, 0]), .truncated)
        let backwards = span(2, 1, style: 0, kind: 0, 0)
        refuses(block: join([0], noLinks, word(0), word(2), backwards, pad, [0, 0, 0, 0, 0]), .truncated)
        let badCell = join(string("a"), [2], word(0), [0, 0, 0, 0, 0, 0])
        refuses(block: join([5], word(1), [0], word(1), badCell), .claims)
    }

    /// A claim is of all its elements' bytes, not of their number.
    func testAClaimTakesTheBytesOfItsElements() {
        let size = 1_000
        let list = join([4, 0], word(0), word(0), word(120), [0], word(1))
        let head = join([2], word(0), word(1), list, list)
        refuses(head + [UInt8](repeating: 10, count: size - head.count), .claims)
    }

    /// Counts that each fit in what is left may not claim it again and again.
    func testNestedCountsCannotClaimTheSameBytes() {
        var bytes: [UInt8] = [2, 0, 0, 0, 0]
        let size = 1 << 20
        bytes.append(contentsOf: word(1))
        for _ in 0..<100 {
            bytes.append(contentsOf: join([4, 0], word(0), word(0)))
            bytes.append(contentsOf: word(UInt32((size - bytes.count) / 5 - 2)))
            bytes.append(contentsOf: join([0], word(1)))
        }
        bytes.append(contentsOf: [UInt8](repeating: 0, count: size - bytes.count))
        refuses(bytes, .claims)
    }

    private func nested(_ depth: Int, in container: [UInt8]) -> [UInt8] {
        var block: [UInt8] = []
        for _ in 0..<depth { block.append(contentsOf: container) }
        block.append(6)
        return document(next: 0, blocks: block)
    }

    func testTheDeepestBufferDecodesOnASmallStack() {
        let containers: [[UInt8]] = [
            join([3], word(1)),
            join([4, 0], word(0), word(0), word(1), [0], word(1)),
            join([8], word(1), word(1), word(1)),
            join([9, 1], text("s", index: 0), word(1)),
        ]
        let done = expectation(description: "decoded on a small stack")
        let thread = Thread {
            for container in containers {
                let deepest = self.nested(MarkdownWire.maxDepth, in: container)
                // Compared and released here too: both recurse.
                let first = try? MarkdownWire.decode(deepest)
                XCTAssertNotNil(first)
                XCTAssertEqual(first, try? MarkdownWire.decode(deepest))
                self.refuses(self.nested(MarkdownWire.maxDepth + 1, in: container), .depth)
            }
            done.fulfill()
        }
        thread.stackSize = 512 * 1024
        thread.start()
        wait(for: [done], timeout: 60)
    }

    func testTheParsersDeepestDocumentIsWellInsideTheLimit() {
        func depth(_ blocks: [MarkdownBlock]) -> Int {
            blocks.map { block in
                switch block {
                case .quote(let inner): 1 + depth(inner)
                case .list(_, let items): 1 + depth(items.flatMap(\.blocks))
                case .footnotes(let notes): 1 + depth(notes.flatMap(\.blocks))
                case .details(_, _, let inner): 1 + depth(inner)
                case .paragraph, .heading, .code, .table, .rule, .source: 0
                }
            }.max() ?? 0
        }
        for unit in ["> ", "- ", "> - ", "1. "] {
            for lead in ["", "t[^a]\n\n[^a]: ", "<details><summary>s</summary>\n\n"] {
                let tail = lead.hasPrefix("<") ? "x\n\n</details>" : "x"
                let source = lead + String(repeating: unit, count: 80) + tail
                let blocks = MarkdownParser.document(source, firstBlockIndex: 0)?.blocks ?? []
                XCTAssertGreaterThan(depth(blocks), 60)
                XCTAssertLessThan(depth(blocks), 70)
            }
        }
    }

    func testClaimedCountsCannotOverAllocate() {
        for huge in [UInt32.max, 1 << 30] {
            let blocks = join([2], word(0), word(huge))
            XCTAssertThrowsError(try MarkdownWire.decode(blocks))
            let table = join([5], word(1), [0], word(huge))
            XCTAssertThrowsError(try MarkdownWire.decode(document(next: 0, blocks: table)))
        }
    }

    func testNestingIsBounded() {
        var deep: [UInt8] = []
        for _ in 0..<10_000 { deep.append(contentsOf: join([3], word(1))) }
        deep.append(6)
        XCTAssertThrowsError(try MarkdownWire.decode(document(next: 0, blocks: deep))) {
            XCTAssertEqual($0 as? MarkdownWire.Failure, .depth)
        }
    }
}
