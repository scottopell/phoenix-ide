import UIKit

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
        pattern: "\\A[+\u{2212}-]?(?:[0-9][0-9,.]*)(?:\\s*[\u{2013}\u{2014}-]\\s*[0-9][0-9,.]*)?\\s*(?:%|ms|s|KiB|MiB|GiB|rows?)?\\z",
        options: .caseInsensitive)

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
        _ table: MarkdownTable, _ metrics: MarkdownMetrics, available: CGFloat, viewport: CGFloat
    ) -> MarkdownTableLayout {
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
                natural = max(natural, MarkdownTextCache.size(
                    cells[index], role, metrics, width: unwrapped).width)
                if kind.wraps {
                    word = max(word, MarkdownTextCache.widestWord(cells[index], role, metrics))
                }
            }
            // A fraction more than measured, so that rounding never wraps.
            let full = natural + 2 * padding.width + 1
            guard kind.wraps else { return Column(least: full, most: full, stretches: false) }
            let least = max(limits.min, word + 2 * padding.width + 1)
            return Column(
                least: least, most: max(least, min(full, limits.max)), stretches: kind.stretches)
        }
        let widths = share(available, among: columns)
        let heights = table.rows.enumerated().map { row, cells in
            let text = zip(cells, widths).map { cell, width in
                MarkdownTextCache.size(
                    cell, role(row: row), metrics, width: width - 2 * padding.width).height
            }.max() ?? 0
            let line = ceil(role(row: row).font(metrics).lineHeight)
            return max(text, line) + 2 * padding.height
        }
        return MarkdownTableLayout(kinds: kinds, widths: widths, heights: heights)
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
                .replacingOccurrences(of: "|", with: "\\|")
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

    /// What VoiceOver says before a body cell: its column's and its row's header.
    func label(row: Int, column: Int) -> String? {
        guard row > 0, let header = rows.first, header.indices.contains(column) else { return nil }
        let parts = [header[column].string, column > 0 ? rows[row][0].string : ""]
            .filter { !$0.isEmpty }
        return parts.isEmpty ? nil : parts.joined(separator: ", ")
    }
}
