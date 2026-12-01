import Foundation

/// Identity of a row within one message: which text content block it came from
/// and its position there. Never derived from content (REQ-IOS-010).
struct MarkdownRowID: Hashable, Sendable {
    var content: Int
    var ordinal: Int
    /// Notes are numbered by themselves, so that they stay the same rows while
    /// the body before them grows.
    var isNote = false
}

/// What encloses a row. `starts` is true for the first row inside it, which
/// carries an item's or note's marker.
enum MarkdownContainer: Equatable, Sendable {
    case quote(starts: Bool)
    /// `opensList` is true in the first item of its list.
    case item(ordinal: UInt64?, task: Bool?, starts: Bool, opensList: Bool)
    case note(number: UInt32, starts: Bool)
    /// A disclosure: its summary's row, then its body's.
    case details(starts: Bool)

    var starts: Bool {
        switch self {
        case .quote(let starts), .item(_, _, let starts, _), .note(_, let starts),
             .details(let starts): starts
        }
    }

    var continued: MarkdownContainer {
        switch self {
        case .quote: .quote(starts: false)
        case .item(let ordinal, let task, _, let opensList):
            .item(ordinal: ordinal, task: task, starts: false, opensList: opensList)
        case .note(let number, _): .note(number: number, starts: false)
        case .details: .details(starts: false)
        }
    }
}

/// One row of a message: a leaf block with the containers around it, outermost
/// first. A flat list, so that rows settle and are reused one by one.
struct MarkdownRow: Equatable, Identifiable, Sendable {
    enum Kind: Equatable, Sendable {
        case paragraph(MarkdownText)
        case heading(level: Int, MarkdownText)
        case code(language: String?, MarkdownText)
        case source(MarkdownText)
        case table(MarkdownTable)
        case rule
        /// What a disclosure shows when it is closed.
        case summary(MarkdownText, open: Bool)
        /// An item or quote with no content, which still shows its marker.
        case empty
    }

    var id: MarkdownRowID
    var containers: [MarkdownContainer]
    var kind: Kind
    /// For a summary, how many disclosures of the message come before it. What else
    /// arrives does not change it, as it can change a `block_index`.
    var disclosure: Int?
    /// For a row in a disclosure's body, the position of its summary's row.
    var summary: Int?

    var texts: [MarkdownText] {
        switch kind {
        case .paragraph(let text), .heading(_, let text), .code(_, let text), .source(let text),
             .summary(let text, _):
            [text]
        case .table(let table): table.rows.flatMap { $0 }
        case .rule, .empty: []
        }
    }
}

/// The rows of one text content block.
struct MarkdownContent: Equatable, Sendable {
    var ordinal: Int
    var rows: [MarkdownRow]
    /// Where the footnotes begin in `rows`, when there are any.
    var notesStart: Int?
    var nextBlockIndex: UInt32
    var nextDisclosure: Int

    init(ordinal: Int, document: MarkdownDocument, firstDisclosure: Int = 0) {
        self.ordinal = ordinal
        nextDisclosure = firstDisclosure
        nextBlockIndex = document.nextBlockIndex
        rows = []
        for block in document.blocks {
            if case .footnotes = block { notesStart = rows.count }
            append(block, in: [])
        }
    }

    private mutating func append(_ block: MarkdownBlock, in containers: [MarkdownContainer]) {
        switch block {
        case .paragraph(let text): add(.paragraph(text), containers)
        case .heading(let level, let text): add(.heading(level: level, text), containers)
        case .code(let language, let text): add(.code(language: language, text), containers)
        case .source(let text): add(.source(text), containers)
        case .table(let table): add(.table(table), containers)
        case .rule: add(.rule, containers)
        case .quote(let blocks):
            // An empty quote still carries the marker of the item around it.
            if blocks.isEmpty { add(.empty, containers + [.quote(starts: true)]) }
            for (index, block) in blocks.enumerated() {
                append(
                    block,
                    in: (index == 0 ? containers : continued(containers))
                        + [.quote(starts: index == 0)])
            }
        case .list(let start, let items):
            for (index, item) in items.enumerated() {
                let ordinal = start.map { $0 &+ UInt64(index) }
                enclose(item.blocks, in: index == 0 ? containers : continued(containers)) {
                    .item(ordinal: ordinal, task: item.task, starts: $0, opensList: index == 0)
                }
            }
        case .details(let open, let text, let blocks):
            let position = rows.count
            add(.summary(text, open: open), containers + [.details(starts: true)])
            rows[position].disclosure = nextDisclosure
            nextDisclosure += 1
            let body = continued(containers) + [.details(starts: false)]
            for block in blocks { append(block, in: body) }
            for row in rows.indices.dropFirst(position + 1) { rows[row].summary = position }
        case .footnotes(let notes):
            for note in notes {
                enclose(note.blocks, in: containers) { .note(number: note.number, starts: $0) }
            }
        }
    }

    private mutating func enclose(
        _ blocks: [MarkdownBlock], in containers: [MarkdownContainer],
        as container: (Bool) -> MarkdownContainer
    ) {
        if blocks.isEmpty { add(.empty, containers + [container(true)]) }
        for (index, block) in blocks.enumerated() {
            append(
                block,
                in: (index == 0 ? containers : continued(containers)) + [container(index == 0)])
        }
    }

    /// The same containers, whose markers an earlier row has already shown.
    private func continued(_ containers: [MarkdownContainer]) -> [MarkdownContainer] {
        containers.map(\.continued)
    }

    private mutating func add(_ kind: MarkdownRow.Kind, _ containers: [MarkdownContainer]) {
        rows.append(MarkdownRow(
            id: MarkdownRowID(
                content: ordinal, ordinal: rows.count - (notesStart ?? 0), isNote: notesStart != nil),
            containers: containers, kind: kind))
    }
}

/// Parsed message text, kept by source so that drawing a row again never parses.
enum MarkdownMessage {
    private final class Key: NSObject {
        let source: String
        let ordinal: Int
        let first: UInt32
        let firstDisclosure: Int

        init(_ source: String, _ ordinal: Int, _ first: UInt32, _ firstDisclosure: Int) {
            self.source = source
            self.ordinal = ordinal
            self.first = first
            self.firstDisclosure = firstDisclosure
        }

        override var hash: Int { source.hashValue ^ ordinal ^ Int(first) }

        override func isEqual(_ object: Any?) -> Bool {
            guard let other = object as? Key else { return false }
            // Swift compares strings by canonical equivalence, and equivalent
            // sources differ in their UTF-16 offsets.
            return ordinal == other.ordinal && first == other.first
                && firstDisclosure == other.firstDisclosure
                && source.utf8.elementsEqual(other.source.utf8)
        }
    }

    private final class Value {
        let content: MarkdownContent
        init(_ content: MarkdownContent) { self.content = content }
    }

    static let cacheLimit = 16 * 1024 * 1024
    /// What the cache was given, for the tests.
    static var cacheCostLimit: Int { cache.totalCostLimit }

    private static let cache: NSCache<Key, Value> = {
        let cache = NSCache<Key, Value>()
        cache.totalCostLimit = cacheLimit
        return cache
    }()

    /// About how many bytes an entry keeps. Markers alone make rows, so the
    /// source's length says little.
    static func cost(_ source: String, _ content: MarkdownContent) -> Int {
        content.rows.reduce(source.utf8.count) { total, row in
            row.texts.reduce(total + 192 + 32 * row.containers.count) { total, text in
                total + 64 + text.string.utf8.count + 96 * text.spans.count
            }
        }
    }

    /// How many sources have been parsed, for the performance gates.
    @MainActor private(set) static var parseCount = 0

    /// Every text content block of a message, keyed by its position in the
    /// content array. `block_index` runs across them.
    @MainActor
    static func contents(_ sources: [(ordinal: Int, source: String)]) -> [MarkdownContent] {
        var next: UInt32 = 0
        var disclosure = 0
        return sources.map { ordinal, source in
            let content = content(
                source, ordinal: ordinal, firstBlockIndex: next, firstDisclosure: disclosure)
            next = content.nextBlockIndex
            disclosure = content.nextDisclosure
            return content
        }
    }

    @MainActor
    private static func content(
        _ source: String, ordinal: Int, firstBlockIndex: UInt32, firstDisclosure: Int
    ) -> MarkdownContent {
        let key = Key(source, ordinal, firstBlockIndex, firstDisclosure)
        if let hit = cache.object(forKey: key) { return hit.content }
        parseCount += 1
        let content = MarkdownContent(
            ordinal: ordinal,
            document: MarkdownParser.parse(source, firstBlockIndex: firstBlockIndex),
            firstDisclosure: firstDisclosure)
        cache.setObject(Value(content), forKey: key, cost: cost(source, content))
        return content
    }

    @MainActor
    static func removeAllCached() { cache.removeAllObjects() }
}
