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
        fileprivate var row: MarkdownRow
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
        for content in contents {
            for row in content.rows {
                defer { place += 1 }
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
                        index: Int(index), string: text.string, row: row, place: (place, cell), disclosures: disclosures))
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
        guard let depth = b.row.containers.firstIndex(where: { if case .item(_, _, true, _) = $0 { true } else { false } }),
              case .item(_, _, _, let opensList) = b.row.containers[depth]
        else { return "\n\n" }
        let isNested = b.row.containers.prefix(depth).contains { if case .item = $0 { true } else { false } }
        return opensList && !isNested ? "\n\n" : "\n"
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
        guard let covered = covered(start, end)?.filter({ shown($0.block) }), !covered.isEmpty else { return nil }
        var text = ""
        var previous: Block?
        for (block, piece) in covered {
            if let previous { text += Self.separator(previous, block) }
            text += piece.text
            previous = block
        }
        return text
    }

    /// The pieces that `quotation` quotes from `start` to `end`; nil when the text there is
    /// no longer the quotation. Text inside a disclosure may be left out of a quotation, as
    /// it is when the disclosure was closed.
    func pieces(from start: MarkdownPoint, to end: MarkdownPoint, quoting quotation: String) -> [Piece]? {
        guard let covered = covered(start, end) else { return nil }
        let quoted = quotation as NSString
        var at = 0
        var pieces: [Piece] = []
        var previous: Block?
        for (block, piece) in covered {
            let expected = ((previous.map { Self.separator($0, block) } ?? "") + piece.text) as NSString
            let range = NSRange(location: at, length: expected.length)
            // Compared as code units: `==` takes canonically equivalent text for equal.
            if NSMaxRange(range) <= quoted.length,
               quoted.compare(expected as String, options: .literal, range: range) == .orderedSame {
                at = NSMaxRange(range)
                pieces.append(piece)
                previous = block
            } else if block.disclosures.isEmpty {
                return nil
            }
        }
        return at == quoted.length && !pieces.isEmpty ? pieces : nil
    }
}
