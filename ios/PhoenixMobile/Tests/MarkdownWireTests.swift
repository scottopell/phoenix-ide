import XCTest
@testable import PhoenixMobile

/// Damaged buffers must throw, never trap. The sample covers every block kind.
final class MarkdownWireTests: XCTestCase {
    private func word(_ value: UInt32) -> [UInt8] {
        (0..<4).map { UInt8(truncatingIfNeeded: value >> (8 * UInt32($0))) }
    }

    private func text(_ string: String, index: UInt32?, links: [String] = [], spans: [[UInt8]] = []) -> [UInt8] {
        word(UInt32(string.utf8.count)) + Array(string.utf8) + [index == nil ? 0 : 1]
            + word(index ?? 0) + word(UInt32(links.count))
            + links.flatMap { word(UInt32($0.utf8.count)) + Array($0.utf8) }
            + word(UInt32(spans.count)) + spans.flatMap { $0 }
    }

    private var sample: [UInt8] {
        let link = word(2) + word(3) + [2, 1] + word(0)
        let note = word(3) + word(4) + [0, 2] + word(1)
        return [1] + word(9) + word(8)
            + [0] + text("👩 b1", index: 0, links: ["https://x.y"], spans: [
                word(0) + word(2) + [1, 0] + word(0),
                word(3) + word(4) + [2, 1] + word(0),
                word(4) + word(5) + [0, 2] + word(1),
            ])
            + [1, 2] + text("H", index: 1)
            + [2, 1] + word(5) + Array("swift".utf8) + text("", index: nil)
            + [3] + word(1) + [7] + text("<b>", index: 2)
            + [4, 1] + word(3) + word(0) + word(1) + [2] + word(1) + [0] + text("ab", index: 3, spans: [])
            + [5] + word(1) + [2] + word(1) + text("h", index: 4) + text("c", index: 5)
            + [6]
            + [8] + word(1) + word(1) + word(1) + [0] + text("abcd", index: 6, links: ["https://x.y"], spans: [link, note])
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
            _ = try? MarkdownWire.decode([1] + (0..<length % 200).map { _ in next() % 12 })
        }
    }

    func testALinkIndexMustExist() {
        let span = word(0) + word(1) + [0, 1] + word(1)
        let block = [0] + text("a", index: 0, links: ["https://x.y"], spans: [span])
        XCTAssertThrowsError(try MarkdownWire.decode([1] + word(1) + word(1) + block))
    }

    func testClaimedCountsCannotOverAllocate() {
        for huge in [UInt32.max, 1 << 30] {
            XCTAssertThrowsError(try MarkdownWire.decode([1] + word(0) + word(huge)))
            XCTAssertThrowsError(try MarkdownWire.decode([1] + word(0) + word(1) + [5] + word(1) + [0] + word(huge)))
        }
    }

    func testNestingIsBounded() {
        let deep = [UInt8](repeating: 0, count: 0) + (0..<10_000).flatMap { _ in [3] as [UInt8] + word(1) }
        XCTAssertThrowsError(try MarkdownWire.decode([1] + word(0) + word(1) + deep + [6]))
    }
}
