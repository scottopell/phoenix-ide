import PhoenixMarkdownFFI
import XCTest
@testable import PhoenixMobile

/// The Rust parser, its C boundary and the decoder together.
final class MarkdownParserTests: XCTestCase {
    private struct Vector: Decodable {
        let name: String
        let source: String
    }

    private func vectors() throws -> [Vector] {
        let url = try XCTUnwrap(
            Bundle(for: Self.self).url(forResource: "parity", withExtension: "json"))
        return try JSONDecoder().decode([Vector].self, from: Data(contentsOf: url))
    }

    func testEveryParityVectorDecodes() throws {
        let vectors = try vectors()
        XCTAssertGreaterThan(vectors.count, 100)
        for vector in vectors {
            let document = try XCTUnwrap(
                MarkdownParser.document(vector.source, firstBlockIndex: 7), vector.name)
            XCTAssertGreaterThanOrEqual(document.nextBlockIndex, 7, vector.name)
        }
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
            .footnotes([MarkdownFootnote(
                number: 1, blocks: [.paragraph(MarkdownText(string: "n", blockIndex: 8))])]),
        ]
        XCTAssertEqual(
            MarkdownParser.parse(source), MarkdownDocument(blocks: expected, nextBlockIndex: 9))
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
