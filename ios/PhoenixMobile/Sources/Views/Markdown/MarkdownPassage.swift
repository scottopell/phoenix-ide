import Foundation

/// A place in a message's text: a UTF-16 offset in the rendered text of a block.
struct MarkdownPoint: Equatable, Sendable {
    var block: Int
    var offset: Int
}

/// A message's text blocks in reading order, for a passage that runs from one block to
/// another (REQ-IOS-025).
struct MarkdownMessageText {
    struct Block {
        var index: Int
        var string: String
        /// It is the first text of a list's item, and not of the whole list.
        fileprivate var continuesList: Bool
        /// Its row's place among the message's, and for a table's cell, its row and column.
        fileprivate var place: (row: Int, cell: (row: Int, column: Int)?)
        /// The disclosures that hold it, for whether it is shown.
        var disclosures: [Disclosure]
    }

    struct Disclosure: Equatable {
        var number: Int
        /// As the message's source has it.
        var isOpen: Bool
    }

    /// What a passage covers of one block.
    struct Piece: Equatable {
        var block: Int
        var range: NSRange
        var text: String
    }

    let blocks: [Block]

    init(_ contents: [MarkdownContent]) {
        var blocks: [Block] = []
        var place = 0
        // The item begun since the last text: its marker's row may have no text of its own.
        var begun: (depth: Int, opensList: Bool)?
        for content in contents {
            for row in content.rows {
                defer { place += 1 }
                begun = Self.begun(begun, in: row.containers)
                let continuesList = begun.map { begun in
                    !begun.opensList || row.containers.prefix(begun.depth).contains(where: \.isItem)
                } ?? false
                var disclosures: [Disclosure] = []
                var summary = row.summary
                while let position = summary {
                    if case .summary(_, let open) = content.rows[position].kind {
                        disclosures.append(Disclosure(number: content.rows[position].disclosure ?? 0, isOpen: open))
                    }
                    summary = content.rows[position].summary
                }
                func add(_ text: MarkdownText, cell: (Int, Int)? = nil) {
                    guard let index = text.blockIndex else { return }
                    blocks.append(Block(
                        index: Int(index), string: text.string, continuesList: continuesList, place: (place, cell),
                        disclosures: disclosures))
                    begun = nil
                }
                if case .table(let table) = row.kind {
                    for (number, cells) in table.rows.enumerated() {
                        for (column, text) in cells.enumerated() { add(text, cell: (number, column)) }
                    }
                } else {
                    row.texts.forEach { add($0) }
                }
            }
        }
        // A footnote is counted after the body, wherever it stands.
        self.blocks = blocks.sorted { $0.index < $1.index }
    }

    /// What stands between two blocks in a quotation: a tab for each column between a
    /// table's cells, a line for its rows and a list's items, and otherwise a blank line.
    static func separator(_ a: Block, _ b: Block) -> String {
        if a.place.row == b.place.row, let from = a.place.cell, let to = b.place.cell {
            return from.row == to.row
                ? String(repeating: "\t", count: max(to.column - from.column, 1))
                : "\n" + String(repeating: "\t", count: to.column)
        }
        return b.continuesList ? "\n" : "\n\n"
    }

    /// The outermost item begun since the last text, once a row in `containers` follows.
    private static func begun(
        _ begun: (depth: Int, opensList: Bool)?, in containers: [MarkdownContainer]
    ) -> (depth: Int, opensList: Bool)? {
        let earlier = begun.flatMap { containers.indices.contains($0.depth) && containers[$0.depth].isItem ? $0 : nil }
        for (depth, container) in containers.enumerated() {
            guard case .item(_, _, true, let opensList) = container else { continue }
            guard let earlier, earlier.depth <= depth else { return (depth, opensList) }
            // The list's items before this one had no text.
            return earlier.depth == depth ? (depth, opensList || earlier.opensList) : earlier
        }
        return earlier
    }

    /// The blocks from `start` to `end`, each with what the passage covers of it; nil when
    /// the points are not in the message, or not in order.
    private func covered(_ start: MarkdownPoint, _ end: MarkdownPoint) -> [(block: Block, piece: Piece)]? {
        guard let first = blocks.firstIndex(where: { $0.index == start.block }),
              let last = blocks.firstIndex(where: { $0.index == end.block }), first <= last
        else { return nil }
        var covered: [(Block, Piece)] = []
        for block in blocks[first...last] {
            let text = block.string as NSString
            let lower = block.index == start.block ? start.offset : 0
            let upper = block.index == end.block ? end.offset : text.length
            guard lower >= 0, lower <= upper, upper <= text.length else { return nil }
            // An end at a block's edge covers none of it.
            guard lower < upper else { continue }
            let range = NSRange(location: lower, length: upper - lower)
            covered.append((block, Piece(block: block.index, range: range, text: text.substring(with: range))))
        }
        return covered.isEmpty ? nil : covered
    }

    /// The text from `start` to `end` as a note quotes it, leaving out the blocks that
    /// are not `shown`. Nil when it covers nothing.
    func quotation(from start: MarkdownPoint, to end: MarkdownPoint, shown: (Block) -> Bool = { _ in true }) -> String? {
        passage(from: start, to: end, shown: shown)?.text
    }

    /// The same, with where the text it covers begins and ends: a point at the edge of a
    /// block that it covers none of is moved to one that it does.
    func passage(
        from start: MarkdownPoint, to end: MarkdownPoint, shown: (Block) -> Bool = { _ in true }
    ) -> (start: MarkdownPoint, end: MarkdownPoint, text: String)? {
        guard let covered = covered(start, end)?.filter({ shown($0.block) }),
              let first = covered.first?.piece, let last = covered.last?.piece
        else { return nil }
        var text = ""
        var previous: Block?
        for (block, piece) in covered {
            if let previous { text += Self.separator(previous, block) }
            text += piece.text
            previous = block
        }
        return (
            MarkdownPoint(block: first.block, offset: first.range.location),
            MarkdownPoint(block: last.block, offset: NSMaxRange(last.range)), text)
    }

    /// The pieces that `quotation` quotes from `start` to `end`; nil when the text there is
    /// no longer the quotation. All text inside a disclosure may be left out of a
    /// quotation, as it is when the disclosure was closed.
    func pieces(from start: MarkdownPoint, to end: MarkdownPoint, quoting quotation: String) -> [Piece]? {
        guard let covered = covered(start, end) else { return nil }
        var match = Match(covered: covered, quoted: quotation as NSString)
        return match.pieces(from: 0, at: 0, after: nil, open: [])
    }

    /// Finds which disclosures were open when a passage was quoted: each is tried open,
    /// then closed.
    private struct Match {
        struct Place: Hashable {
            var block: Int
            var at: Int
            var open: Set<Int>
        }

        let covered: [(block: Block, piece: Piece)]
        let quoted: NSString
        /// Where the rest of the quotation is known not to be the rest of the blocks.
        var failed: Set<Place> = []

        mutating func pieces(from first: Int, at start: Int, after: Block?, open: Set<Int>) -> [Piece]? {
            var at = start
            var previous = after
            var pieces: [Piece] = []
            for index in first..<covered.count {
                let (block, piece) = covered[index]
                // The outermost is last.
                if let undecided = block.disclosures.last(where: { !open.contains($0.number) })?.number {
                    // What is open around it: the others are passed.
                    let around = open.intersection(block.disclosures.map(\.number))
                    let place = Place(block: index, at: at, open: around)
                    guard !failed.contains(place) else { return nil }
                    if let rest = self.pieces(from: index, at: at, after: previous, open: around.union([undecided])) {
                        return pieces + rest
                    }
                    let past = covered[index...].firstIndex { covered in
                        !covered.block.disclosures.contains { $0.number == undecided }
                    } ?? covered.count
                    if let rest = self.pieces(from: past, at: at, after: previous, open: around) { return pieces + rest }
                    failed.insert(place)
                    return nil
                }
                let expected = ((previous.map { MarkdownMessageText.separator($0, block) } ?? "") + piece.text) as NSString
                let range = NSRange(location: at, length: expected.length)
                // Compared as code units: `==` takes canonically equivalent text for equal.
                guard NSMaxRange(range) <= quoted.length,
                      quoted.compare(expected as String, options: .literal, range: range) == .orderedSame
                else { return nil }
                at = NSMaxRange(range)
                pieces.append(piece)
                previous = block
            }
            return at == quoted.length ? pieces : nil
        }
    }
}

extension MarkdownContainer {
    fileprivate var isItem: Bool { if case .item = self { true } else { false } }
}
