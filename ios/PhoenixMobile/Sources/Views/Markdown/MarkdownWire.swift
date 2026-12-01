import Foundation

/// Decodes the buffer `phx_md_parse` returns (`phoenix-markdown-ffi`'s
/// `encode`). Every read is bounds-checked, and all counts together are limited
/// by the buffer, so a damaged one throws rather than traps or over-allocates.
struct MarkdownWire {
    enum Failure: Error {
        case truncated, claims, version, tag, text, span, depth, trailing
    }

    static let version: UInt8 = 2
    /// Above the parser's own nesting limit: each container is at most two levels.
    static let maxDepth = 128

    private let bytes: [UInt8]
    private var offset = 0
    /// Bytes that no count has claimed. Each element has bytes of its own.
    private var unclaimed: Int

    static func decode(_ bytes: [UInt8]) throws -> MarkdownDocument {
        var wire = MarkdownWire(bytes: bytes)
        guard try wire.byte() == version else { throw Failure.version }
        let next = try wire.word()
        let blocks = try wire.blocks(depth: 0)
        guard wire.offset == bytes.count else { throw Failure.trailing }
        return MarkdownDocument(blocks: blocks, nextBlockIndex: next)
    }

    private init(bytes: [UInt8]) {
        self.bytes = bytes
        unclaimed = bytes.count
    }

    private var remaining: Int { bytes.count - offset }

    private mutating func byte() throws -> UInt8 {
        guard remaining >= 1 else { throw Failure.truncated }
        defer { offset += 1 }
        return bytes[offset]
    }

    private mutating func word() throws -> UInt32 {
        guard remaining >= 4 else { throw Failure.truncated }
        defer { offset += 4 }
        return (0..<4).reduce(0) { $0 | UInt32(bytes[offset + $1]) << (8 * UInt32($1)) }
    }

    private mutating func long() throws -> UInt64 {
        let low = try word()
        return try UInt64(low) | UInt64(word()) << 32
    }

    private mutating func flag() throws -> Bool {
        switch try byte() {
        case 0: false
        case 1: true
        default: throw Failure.tag
        }
    }

    /// A count of elements that take at least `size` bytes each, without their children.
    private mutating func count(of size: Int) throws -> Int {
        let value = Int(try word())
        guard value <= remaining / size else { throw Failure.truncated }
        try claim(value, of: size)
        return value
    }

    private mutating func claim(_ count: Int, of size: Int) throws {
        guard count <= unclaimed / size else { throw Failure.claims }
        unclaimed -= count * size
    }

    private mutating func string() throws -> String {
        let length = try count(of: 1)
        let part = bytes[offset..<offset + length]
        offset += length
        // Foundation's `String(bytes:encoding:)` drops a leading U+FEFF, which spans count.
        var iterator = part.makeIterator()
        var decoder = UTF8()
        while true {
            switch decoder.decode(&iterator) {
            case .scalarValue: continue
            case .emptyInput: return String(decoding: part, as: UTF8.self)
            case .error: throw Failure.text
            }
        }
    }

    private mutating func blocks(depth: Int) throws -> [MarkdownBlock] {
        guard depth <= Self.maxDepth else { throw Failure.depth }
        let total = try count(of: 1)
        return try (0..<total).map { _ in try block(depth: depth) }
    }

    private mutating func block(depth: Int) throws -> MarkdownBlock {
        switch try byte() {
        case 0:
            return .paragraph(try text())
        case 1:
            let level = Int(try byte())
            guard (1...6).contains(level) else { throw Failure.tag }
            return .heading(level: level, try text())
        case 2:
            let language = try flag() ? try string() : nil
            return .code(language: language, try text())
        case 3:
            return .quote(try blocks(depth: depth + 1))
        case 4:
            let ordered = try flag()
            let start = try long()
            let total = try count(of: 5)
            let items = try (0..<total).map { _ in
                let task: Bool? = switch try byte() {
                case 0: nil
                case 1: false
                case 2: true
                default: throw Failure.tag
                }
                return MarkdownItem(task: task, blocks: try blocks(depth: depth + 1))
            }
            return .list(start: ordered ? start : nil, items)
        case 5:
            return .table(try table())
        case 6:
            return .rule
        case 7:
            return .source(try text())
        case 8:
            let total = try count(of: 8)
            return .footnotes(try (0..<total).map { _ in
                MarkdownFootnote(number: try word(), blocks: try blocks(depth: depth + 1))
            })
        case 9:
            let open = try flag()
            let summary = try text()
            return .details(open: open, summary: summary, try blocks(depth: depth + 1))
        default:
            throw Failure.tag
        }
    }

    private mutating func table() throws -> MarkdownTable {
        let columns = try count(of: 1)
        let alignments = try (0..<columns).map { _ in
            guard let alignment = MarkdownAlignment(rawValue: try byte()) else { throw Failure.tag }
            return alignment
        }
        // A cell takes at least 17 bytes; a table without columns has no rows.
        let rows = Int(try word())
        guard columns > 0 || rows == 0 else { throw Failure.truncated }
        guard columns > 0 else { return MarkdownTable(alignments: [], rows: [[]]) }
        try claim(rows + 1, of: 17 * columns)
        return MarkdownTable(
            alignments: alignments,
            rows: try (0...rows).map { _ in try (0..<columns).map { _ in try text() } })
    }

    private mutating func text() throws -> MarkdownText {
        let string = try string()
        let indexed = try flag()
        let index = try word()
        let units = string.utf16.count
        var end = 0
        let links = try (0..<count(of: 4)).map { _ in URL(string: try self.string()) }
        let total = try count(of: 14)
        let spans = try (0..<total).map { _ in
            let lower = Int(try word()), upper = Int(try word())
            guard end <= lower, lower <= upper, upper <= units else { throw Failure.span }
            end = upper
            let style = MarkdownText.Style(rawValue: try byte())
            guard style.isSubset(of: .all) else { throw Failure.tag }
            let kind = try byte()
            let value = try word()
            let target: MarkdownText.Target?
            switch kind {
            case 0: target = nil
            case 1:
                guard Int(value) < links.count else { throw Failure.tag }
                // Foundation may refuse a URL the parser allowed: plain text then.
                target = links[Int(value)].map(MarkdownText.Target.link)
            case 2: target = .footnote(value)
            default: throw Failure.tag
            }
            return MarkdownText.Span(
                range: NSRange(location: lower, length: upper - lower),
                style: style,
                target: target)
        }
        return MarkdownText(string: string, spans: spans, blockIndex: indexed ? index : nil)
    }
}
