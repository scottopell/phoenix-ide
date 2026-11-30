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
        var bytes = join([1], word(next), word(UInt32(blocks.count)))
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
            join([8], word(1), word(1), word(1), [0], note))
    }

    func testSampleDecodes() throws {
        let document = try MarkdownWire.decode(sample)
        XCTAssertEqual(document.nextBlockIndex, 9)
        XCTAssertEqual(document.blocks.count, 8)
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
        XCTAssertThrowsError(try MarkdownWire.decode(sample + [0]))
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
            var bytes: [UInt8] = [1]
            for _ in 0..<length % 200 { bytes.append(next() % 12) }
            _ = try? MarkdownWire.decode(bytes)
        }
    }

    func testALinkIndexMustExist() {
        let bad = span(0, 1, style: 0, kind: 1, 1)
        let block = join([0], text("a", index: 0, links: ["https://x.y"], spans: [bad]))
        XCTAssertThrowsError(try MarkdownWire.decode(document(next: 1, blocks: block)))
    }

    func testClaimedCountsCannotOverAllocate() {
        for huge in [UInt32.max, 1 << 30] {
            let blocks = join([1], word(0), word(huge))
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
