import PhoenixMarkdownFFI
import XCTest
@testable import PhoenixMobile

/// The Rust parser, its C boundary and the decoder together.
final class MarkdownParserTests: XCTestCase {
    private struct Vector: Decodable {
        let name: String
        let source: String
    }

    private func resource(_ name: String) throws -> Data {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: name, withExtension: "json"))
        return try Data(contentsOf: url)
    }

    /// `decoded.json` is what the Rust parser made of each vector, before encoding.
    func testEveryParityVectorDecodesToWhatTheParserMade() throws {
        let vectors = try JSONDecoder().decode([Vector].self, from: resource("parity"))
        let decoded = try XCTUnwrap(
            JSONSerialization.jsonObject(with: resource("decoded")) as? [[String: Any]])
        XCTAssertGreaterThan(vectors.count, 100)
        XCTAssertEqual(vectors.map(\.name), decoded.map { $0["name"] as? String })
        for (vector, expected) in zip(vectors, decoded) {
            let document = try XCTUnwrap(
                MarkdownParser.document(vector.source, firstBlockIndex: 7), vector.name)
            XCTAssertEqual(document.nextBlockIndex, expected["next"] as? UInt32, vector.name)
            let blocks = try XCTUnwrap(expected["blocks"] as? NSArray)
            let shown = MarkdownShown.blocks(document.blocks) as NSArray
            XCTAssertEqual(shown, MarkdownShown.readingURLs(blocks) as? NSArray, vector.name)
        }
    }

    /// What the vectors do not reach.
    func testEveryAlignmentAndALongListStartCrossTheBoundary() {
        let source = "|a|b|c|d|\n|-|:-|:-:|-:|\n\n999999999. [ ] x\n"
        let cells = ["a", "b", "c", "d"].enumerated().map {
            MarkdownText(string: $1, blockIndex: UInt32($0))
        }
        let item = MarkdownItem(
            task: false, blocks: [.paragraph(MarkdownText(string: "x", blockIndex: 4))])
        XCTAssertEqual(
            MarkdownParser.document(source, firstBlockIndex: 0),
            MarkdownDocument(
                blocks: [
                    .table(MarkdownTable(
                        alignments: [.unspecified, .left, .center, .right], rows: [cells])),
                    .list(start: 999_999_999, [item]),
                ],
                nextBlockIndex: 5))
    }

    // U+FEFF counts in the parser's ranges wherever it is not first in the source.
    func testAByteOrderMarkInTextIsKept() throws {
        let mark = "\u{FEFF}"
        func check(_ source: String, _ expected: [MarkdownBlock], line: UInt = #line) {
            let document = MarkdownParser.document(source, firstBlockIndex: 0)
            let shown = document.map { MarkdownShown.blocks($0.blocks) as NSArray }
            XCTAssertEqual(shown, MarkdownShown.blocks(expected) as NSArray, line: line)
        }
        func bold(_ string: String, at location: Int, index: UInt32) -> MarkdownText {
            let range = NSRange(location: location, length: 1)
            return MarkdownText(
                string: string,
                spans: [.init(range: range, style: .strong, target: nil)],
                blockIndex: index)
        }
        func plain(_ string: String, _ index: UInt32) -> MarkdownText {
            MarkdownText(string: string, blockIndex: index)
        }
        check("a\n\n\(mark)**b**", [
            .paragraph(plain("a", 0)), .paragraph(bold("\(mark)b", at: 1, index: 1)),
        ])
        check("\(mark)\(mark)**b** c", [.paragraph(bold("\(mark)b c", at: 1, index: 0))])
        check("a\n\n**\(mark)**", [
            .paragraph(plain("a", 0)), .paragraph(bold(mark, at: 0, index: 1)),
        ])
        check("\(mark)\(mark)", [.paragraph(plain(mark, 0))])
        check("```\(mark)x\n\(mark)c\n```", [
            .code(language: "\(mark)x", plain("\(mark)c", 0)),
        ])
        check("```\n\(mark)\n```", [.code(language: nil, plain(mark, 0))])
        check("| \(mark)**h** |\n|-|\n| \(mark) |", [
            .table(MarkdownTable(
                alignments: [.unspecified],
                rows: [[bold("\(mark)h", at: 1, index: 0)], [plain(mark, 1)]])),
        ])
        check("a\n\n<b>\n\(mark)", [
            .paragraph(plain("a", 0)), .source(plain("<b>\n\(mark)", 1)),
        ])
    }

    func testBuffersAreFreed() {
        func inUse() -> Int {
            var statistics = malloc_statistics_t()
            malloc_zone_statistics(nil, &statistics)
            return statistics.size_in_use
        }
        let source = String(repeating: "a", count: 1 << 20)
        func parse() { autoreleasepool { _ = MarkdownParser.document(source, firstBlockIndex: 0) } }
        parse()
        let before = inUse()
        for _ in 0..<20 { parse() }
        XCTAssertLessThan(inUse() - before, 10 << 20)
    }

    func testEveryBlockKindCrossesTheBoundary() throws {
        let source = """
            # H

            👩 **b** [l](https://x.y) t[^1]

            ```swift
            x
            ```

            > q

            3. [x] i

            | h |
            |:-:|
            | c |

            ---

            <b>

            <details open><summary>S</summary>

            B

            </details>

            [^1]: n
            """
        let link = MarkdownText.Target.link(try XCTUnwrap(URL(string: "https://x.y")))
        let expected: [MarkdownBlock] = [
            .heading(level: 1, MarkdownText(string: "H", blockIndex: 0)),
            .paragraph(MarkdownText(
                string: "👩 b l t1",
                spans: [
                    .init(range: NSRange(location: 3, length: 1), style: .strong, target: nil),
                    .init(range: NSRange(location: 5, length: 1), style: [], target: link),
                    .init(range: NSRange(location: 8, length: 1), style: [], target: .footnote(1)),
                ],
                blockIndex: 1)),
            .code(language: "swift", MarkdownText(string: "x", blockIndex: 2)),
            .quote([.paragraph(MarkdownText(string: "q", blockIndex: 3))]),
            .list(start: 3, [MarkdownItem(
                task: true, blocks: [.paragraph(MarkdownText(string: "i", blockIndex: 4))])]),
            .table(MarkdownTable(
                alignments: [.center],
                rows: [
                    [MarkdownText(string: "h", blockIndex: 5)],
                    [MarkdownText(string: "c", blockIndex: 6)],
                ])),
            .rule,
            .source(MarkdownText(string: "<b>", blockIndex: 7)),
            .details(
                open: true, summary: MarkdownText(string: "S", blockIndex: 8),
                [.paragraph(MarkdownText(string: "B", blockIndex: 9))]),
            .footnotes([MarkdownFootnote(
                number: 1, blocks: [.paragraph(MarkdownText(string: "n", blockIndex: 10))])]),
        ]
        XCTAssertEqual(
            MarkdownParser.parse(source), MarkdownDocument(blocks: expected, nextBlockIndex: 11))
    }

    func testARefusedSourceIsShownAsItIs() {
        let source = String(repeating: "a", count: 4 * 1024 * 1024 + 1)
        XCTAssertNil(MarkdownParser.document(source, firstBlockIndex: 2))
        let document = MarkdownParser.parse(source, firstBlockIndex: 2)
        XCTAssertEqual(document.nextBlockIndex, 3)
        guard case .source(let text)? = document.blocks.first else { return XCTFail("source") }
        XCTAssertEqual(text.string.utf8.count, source.utf8.count)
        XCTAssertEqual(text.blockIndex, 2)
    }

    func testTheLastBlockIndexDoesNotOverflow() {
        let refused = String(repeating: "a", count: 4 * 1024 * 1024 + 1)
        for source in [refused, "a"] {
            for first in [UInt32.max - 1, UInt32.max] {
                let document = MarkdownParser.parse(source, firstBlockIndex: first)
                XCTAssertEqual(document.nextBlockIndex, .max)
            }
        }
    }

    func testAMessageTooDeepToParseIsOneSourceBlock() {
        let limit = Int(PHX_MD_MAX_LINE_DEPTH)
        for marker in ["- ", "> ", "1. "] {
            let source = String(repeating: marker, count: limit + 1) + "x\n\nafter"
            let text = MarkdownText(string: source, blockIndex: 4)
            XCTAssertEqual(
                MarkdownParser.document(source, firstBlockIndex: 4),
                MarkdownDocument(blocks: [.source(text)], nextBlockIndex: 5))
            let allowed = String(repeating: marker, count: limit) + "x\n\nafter"
            let blocks = MarkdownParser.parse(allowed).blocks
            XCTAssertEqual(blocks.count, 2, marker)
        }
    }

    /// A link's index means something only within its own text.
    func testEachTextHasItsOwnTargets() throws {
        let source = "[a](https://one.example) [b](https://two.example)\n\n[c](https://two.example)"
        let texts = MarkdownParser.parse(source).blocks.compactMap { block -> MarkdownText? in
            if case .paragraph(let text) = block { text } else { nil }
        }
        let one = try XCTUnwrap(URL(string: "https://one.example"))
        let two = try XCTUnwrap(URL(string: "https://two.example"))
        XCTAssertEqual(texts.map { $0.spans.map(\.target) }, [[.link(one), .link(two)], [.link(two)]])
    }

    func testEmptyAndDeepSourcesReturn() {
        XCTAssertEqual(
            MarkdownParser.parse("", firstBlockIndex: 4),
            MarkdownDocument(blocks: [], nextBlockIndex: 4))
        let done = expectation(description: "parsed on a small stack")
        let thread = Thread {
            for unit in ["> ", "- ", "> - ", "[^a]: "] {
                let source = String(repeating: unit, count: 10_000)
                XCTAssertNotNil(MarkdownParser.document(source, firstBlockIndex: 0), unit)
            }
            done.fulfill()
        }
        thread.stackSize = 512 * 1024
        thread.start()
        wait(for: [done], timeout: 60)
    }

    func testNoticesAreBundled() throws {
        let url = try XCTUnwrap(ThirdPartyNotices.url)
        XCTAssertTrue(try String(contentsOf: url, encoding: .utf8).contains("pulldown-cmark"))
    }
}
