import UIKit

/// Where a line may end: after spaces and hyphens, between Chinese and Japanese
/// characters, between Thai words.
enum MarkdownLineBreaks {
    /// The runs between the places where a line may end, without the spaces
    /// after them.
    static func pieces(_ string: String) -> [NSRange] {
        let text = string as NSString
        let whole = CFRange(location: 0, length: text.length)
        guard whole.length > 0, let tokenizer = CFStringTokenizerCreate(
            nil, string as CFString, whole, kCFStringTokenizerUnitLineBreak, nil)
        else { return [] }
        var runs: [NSRange] = []
        while !CFStringTokenizerAdvanceToNextToken(tokenizer).isEmpty {
            let token = CFStringTokenizerGetCurrentTokenRange(tokenizer)
            let range = NSRange(location: token.location, length: token.length)
            // The web does not end a line after a slash.
            if let last = runs.last, NSMaxRange(last) == range.location,
               text.character(at: NSMaxRange(last) - 1) == 0x2F {
                runs[runs.count - 1] = NSUnionRange(last, range)
            } else {
                runs.append(range)
            }
        }
        return runs.compactMap { run in
            var length = run.length
            while length > 0, isBreakingSpace(text.character(at: run.location + length - 1)) {
                length -= 1
            }
            return length > 0 ? NSRange(location: run.location, length: length) : nil
        }
    }

    private static func isBreakingSpace(_ unit: UInt16) -> Bool {
        switch unit {
        case 0xA0, 0x2007, 0x202F, 0xFEFF: false
        case 0x200B: true
        default: Unicode.Scalar(unit).map(MarkdownColumnKind.isSpace) ?? false
        }
    }
}

/// What a column holds, as `classifyTableColumn` on the web decides it.
enum MarkdownColumnKind: String, Equatable, Sendable, Decodable {
    case numeric, atomic, compact, prose, label

    /// From the rendered text of the column's body cells.
    static func classify(_ values: [String]) -> MarkdownColumnKind {
        let values = values.map(trimmed).filter { !$0.isEmpty }
        if values.isEmpty { return .label }
        if values.allSatisfy(isNumeric) { return .numeric }
        if values.allSatisfy({ words($0) == 1 && $0.utf16.count <= 24 }) { return .atomic }
        if values.allSatisfy({ words($0) <= 4 && $0.utf16.count <= 28 }) { return .compact }
        if values.contains(where: { words($0) >= 8 }) { return .prose }
        return .label
    }

    /// Numeric and atomic columns never wrap.
    var wraps: Bool { self != .numeric && self != .atomic }

    /// Takes the width left over; the others keep to their content.
    var stretches: Bool { self == .label || self == .prose }

    /// The web's limits, in pixels: `min(rem, vw)`.
    func limits(viewport: CGFloat, _ metrics: MarkdownMetrics) -> (min: CGFloat, max: CGFloat) {
        func limit(_ rem: CGFloat, _ vw: CGFloat) -> CGFloat {
            min(metrics.rem(rem * 16), vw / 100 * viewport)
        }
        switch self {
        case .numeric, .atomic: return (0, .infinity)
        case .compact: return (limit(5.5, 26), limit(11, 42))
        case .label: return (limit(5.5, 24), limit(16, 48))
        case .prose: return (limit(10, 44), limit(30, 76))
        }
    }

    /// JavaScript's `\s`.
    static func isSpace(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.value {
        case 0x09...0x0D, 0x20, 0xA0, 0x1680, 0x2000...0x200A, 0x2028, 0x2029, 0x202F, 0x205F,
             0x3000, 0xFEFF: true
        default: false
        }
    }

    private static func trimmed(_ value: String) -> String {
        var scalars = Substring(value).unicodeScalars
        while let first = scalars.first, isSpace(first) { scalars.removeFirst() }
        while let last = scalars.last, isSpace(last) { scalars.removeLast() }
        return String(String.UnicodeScalarView(scalars))
    }

    private static func words(_ value: String) -> Int {
        value.unicodeScalars.split(whereSeparator: isSpace).count
    }

    private static let numericPattern = try? NSRegularExpression(
        // JavaScript's `\s` and its ASCII case folding, which ICU's are not.
        pattern: "\\A[+\u{2212}-]?(?:[0-9][0-9,.]*)(?:_*[\u{2013}\u{2014}-]_*[0-9][0-9,.]*)?_*(?:%|[mM]?[sS]|[kKmMgG][iI][bB]|[rR][oO][wW][sS]?)?\\z"
            .replacingOccurrences(of: "_", with: "[\\s\\x0B\\uFEFF]"))

    private static func isNumeric(_ value: String) -> Bool {
        let range = NSRange(location: 0, length: value.utf16.count)
        return numericPattern?.firstMatch(in: value, range: range) != nil
    }
}

/// Where a table's columns and rows are, for one available width.
struct MarkdownTableLayout {
    var kinds: [MarkdownColumnKind]
    /// Cell widths and heights, padding included.
    var widths: [CGFloat]
    var heights: [CGFloat]

    var width: CGFloat { widths.reduce(0, +) }
    var height: CGFloat { heights.reduce(0, +) }

    static func padding(_ metrics: MarkdownMetrics) -> CGSize {
        CGSize(width: metrics.space(12), height: metrics.space(8))
    }

    static func role(row: Int) -> MarkdownRole {
        MarkdownRole(kind: row == 0 ? .headerCell : .cell)
    }

    /// A column's narrowest and preferred widths.
    struct Column: Equatable {
        var least: CGFloat
        var most: CGFloat
        var stretches: Bool
    }

    /// On the web, every kind but label and prose has `width: 1%`, so automatic
    /// layout keeps it at its least width.
    static func column(
        _ kind: MarkdownColumnKind, natural: CGFloat, word: CGFloat,
        limits: (min: CGFloat, max: CGFloat)
    ) -> Column {
        guard kind.wraps else { return Column(least: natural, most: natural, stretches: false) }
        let least = max(limits.min, word)
        let most = kind.stretches ? max(least, min(natural, limits.max)) : least
        return Column(least: least, most: most, stretches: kind.stretches)
    }

    /// Shares `available` out as the web's automatic table layout does: never
    /// below the least width, so that a table which does not fit scrolls.
    static func share(_ available: CGFloat, among columns: [Column]) -> [CGFloat] {
        let least = columns.map(\.least).reduce(0, +)
        let most = columns.map(\.most).reduce(0, +)
        if least >= available { return columns.map(\.least) }
        if most >= available {
            let part = (available - least) / (most - least)
            return columns.map { $0.least + ($0.most - $0.least) * part }
        }
        let extra = available - most
        let stretching = columns.filter(\.stretches).map(\.most).reduce(0, +)
        return columns.map { column in
            if stretching == 0 { return column.most + extra / CGFloat(columns.count) }
            return column.most + (column.stretches ? extra * column.most / stretching : 0)
        }
    }

    @MainActor
    static func make(
        _ table: MarkdownTable, _ metrics: MarkdownMetrics, available: CGFloat, viewport: CGFloat,
        badges: [[[MarkdownAnnotationBadge]]] = []
    ) -> MarkdownTableLayout {
        func badgesOf(_ row: Int, _ column: Int) -> [MarkdownAnnotationBadge] {
            badges.indices.contains(row) && badges[row].indices.contains(column) ? badges[row][column] : []
        }
        let padding = padding(metrics)
        let kinds = table.alignments.indices.map { column in
            MarkdownColumnKind.classify(table.rows.dropFirst().map { $0[column].string })
        }
        let columns = kinds.enumerated().map { index, kind -> Column in
            let limits = kind.limits(viewport: viewport, metrics)
            var natural: CGFloat = 0
            var word: CGFloat = 0
            for (row, cells) in table.rows.enumerated() {
                let role = role(row: row)
                natural = max(natural, MarkdownAnnotationBadge.size(
                    cells[index], role, metrics, width: unwrapped, badges: badgesOf(row, index)).width)
                if kind.wraps {
                    word = max(word, MarkdownTextCache.widestWord(cells[index], role, metrics))
                }
            }
            // A fraction more than measured, so that rounding never wraps.
            let full = natural + 2 * padding.width + 1
            return column(
                kind, natural: full, word: word + 2 * padding.width + 1, limits: limits)
        }
        let widths = share(available, among: columns)
        // A row whose cells are all empty is as tall as one with text.
        let lines = [0, 1].map {
            MarkdownTextCache.size(
                MarkdownText(string: "x"), role(row: $0), metrics, width: unwrapped).height
        }
        let heights = table.rows.enumerated().map { row, cells in
            let text = zip(cells, widths).enumerated().map { column, cell in
                MarkdownAnnotationBadge.size(
                    cell.0, role(row: row), metrics, width: cell.1 - 2 * padding.width,
                    badges: badgesOf(row, column)).height
            }.max() ?? 0
            return max(text, lines[min(row, 1)]) + 2 * padding.height
        }
        return MarkdownTableLayout(kinds: kinds, widths: widths, heights: heights)
    }

    /// The header, and the second, fourth, ... body row, as `tr:nth-child(even)`.
    static func fill(row: Int) -> UIColor? {
        row == 0 ? .tertiarySystemFill : row.isMultiple(of: 2) ? .quaternarySystemFill : nil
    }

    /// Wide enough for any one line.
    static let unwrapped: CGFloat = 1_000_000
}

extension MarkdownTable {
    /// The table as Markdown, without the cells' inline styles.
    var plainText: String {
        func line(_ cells: [String]) -> String { "| " + cells.joined(separator: " | ") + " |" }
        func escaped(_ text: MarkdownText) -> String {
            text.string.replacingOccurrences(of: "\n", with: " ")
                .components(separatedBy: " ").map(Self.escaped).joined(separator: " ")
        }
        let delimiter = alignments.map { alignment in
            switch alignment {
            case .unspecified: "---"
            case .left: ":---"
            case .center: ":---:"
            case .right: "---:"
            }
        }
        var lines = rows.map { line($0.map(escaped)) }
        lines.insert(line(delimiter), at: min(1, lines.count))
        return lines.joined(separator: "\n")
    }

    private static let address = try? NSRegularExpression(
        pattern: "(?<![A-Za-z0-9])(?:https?://|www\\.)\\S++|(?<![A-Za-z0-9._+-])[A-Za-z0-9._+-]++@[A-Za-z0-9-]++(?:\\.[A-Za-z0-9-]++)+",
        options: .caseInsensitive)

    /// A word so that Markdown reads it as that word. An address in it is read as
    /// one with its punctuation, and would be changed by escapes.
    private static func escaped(_ word: String) -> String {
        let text = word as NSString
        let whole = NSRange(location: 0, length: text.length)
        var result = ""
        var cursor = 0
        func add(_ end: Int, _ special: Set<Character>) {
            let part = text.substring(with: NSRange(location: cursor, length: end - cursor))
            for character in part {
                if special.contains(character) { result.append("\\") }
                result.append(character)
            }
            cursor = end
        }
        let markup: Set<Character> = ["\\", "`", "*", "_", "[", "]", "<", "&", "~", "!", "|"]
        for match in address?.matches(in: word, range: whole) ?? [] {
            add(match.range.location, markup)
            add(NSMaxRange(match.range), ["|"])
        }
        add(text.length, markup)
        return result
    }

    /// The part of the table drawn in the transcript, or nil for all of it. Every
    /// cell is a text view, and none is made only when it is scrolled to.
    func bounded(_ metrics: MarkdownMetrics) -> MarkdownTable? {
        let columns = min(alignments.count, 40)
        guard columns > 0 else { return nil }
        let limit = min(rows.count, 101, max(2, 400 / columns))
        let scale = 14 / MarkdownRole(kind: .cell).fontSize(metrics)
        let perCell = max(100, Int(2_000 * scale * scale))
        var units = 0
        var isCut = limit < rows.count || columns < alignments.count
        var kept: [[MarkdownText]] = []
        for row in rows.prefix(limit) {
            if kept.count > 1, units > 20_000 {
                isCut = true
                break
            }
            kept.append(row.prefix(columns).map { cell in
                let part = MarkdownBounds.prefix(cell, units: perCell)
                isCut = isCut || part != nil
                units += (part ?? cell).string.utf16.count
                return part ?? cell
            })
        }
        return isCut
            ? MarkdownTable(alignments: Array(alignments.prefix(columns)), rows: kept) : nil
    }

    /// Whether the transcript draws a cell's text up to `end` (UTF-16): a table drawn in
    /// part leaves out rows, columns and the ends of long cells.
    func draws(blockIndex: UInt32, upTo end: Int, _ metrics: MarkdownMetrics) -> Bool {
        guard let part = bounded(metrics) else { return true }
        return part.rows.joined().contains { $0.blockIndex == blockIndex && $0.string.utf16.count >= end }
    }

    /// What VoiceOver says before a body cell: its column's and its row's header.
    func label(row: Int, column: Int) -> String? {
        guard row > 0, let header = rows.first, header.indices.contains(column) else { return nil }
        let parts = [header[column].string, column > 0 ? rows[row][0].string : ""]
            .filter { !$0.isEmpty }
        return parts.isEmpty ? nil : parts.joined(separator: ", ")
    }
}
