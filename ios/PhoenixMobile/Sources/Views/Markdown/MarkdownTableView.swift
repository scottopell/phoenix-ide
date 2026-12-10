import SwiftUI
import UIKit

private struct MarkdownViewportKey: EnvironmentKey {
    static let defaultValue: CGFloat? = nil
}

extension EnvironmentValues {
    /// The screen's width, for the column limits the web states in `vw`. Nil
    /// uses the window's.
    var markdownViewport: CGFloat? {
        get { self[MarkdownViewportKey.self] }
        set { self[MarkdownViewportKey.self] = newValue }
    }
}

/// As wide as offered and as tall as `height` gives for that width. A view and
/// not a `Layout`, which SwiftUI may call off the main actor.
private struct HeightForWidth: UIViewRepresentable {
    let height: @MainActor (CGFloat) -> CGFloat

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.isUserInteractionEnabled = false
        view.backgroundColor = .clear
        return view
    }

    func updateUIView(_ view: UIView, context: Context) {}

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: UIView, context: Context) -> CGSize? {
        // Nothing is drawn at no width, and a table is not laid out to say so.
        guard let width = proposal.width, width.isFinite, width > 0 else { return .zero }
        return CGSize(width: width, height: height(width))
    }
}

/// A table that scrolls sideways by itself when it does not fit.
struct MarkdownTableView: View {
    let table: MarkdownTable
    let metrics: MarkdownMetrics
    let label: String?
    /// Inside a quote, whose text is muted.
    var muted = false
    /// Whether rows may still be added.
    var isTail = false

    @Environment(\.markdownViewport) private var viewport
    @Environment(\.markdownMessageID) private var messageID
    @Environment(\.markdownAnnotationMarks) private var marks
    @Environment(\.displayScale) private var displayScale

    var body: some View {
        let part = table.bounded(metrics)
        let shown = part ?? table
        VStack(alignment: .leading, spacing: 0) {
            HeightForWidth(height: { layout(shown, $0).height })
                .accessibilityHidden(true)
                .overlay {
                    GeometryReader { geometry in
                        scroller(shown, layout(shown, geometry.size.width))
                    }
                }
            if part != nil {
                MarkdownShowAllButton(
                    text: MarkdownText(string: table.plainText), role: MarkdownRole(kind: .code))
            }
            CopyTableButton(table: table)
        }
        .environment(\.layoutDirection, .leftToRight)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Table, \(table.alignments.count) columns, \(table.rows.count - 1) rows")
        .accessibilityIdentifier("markdown.table")
    }

    private func layout(_ table: MarkdownTable, _ available: CGFloat) -> MarkdownTableLayout {
        MarkdownTableCache.layout(
            table, metrics, available: available,
            viewport: viewport ?? Self.windowWidth ?? available, isCached: !isTail,
            badges: badges(table))
    }

    /// Each cell's note numbers, by row and column: room is made for them in its line.
    private func badges(_ shown: MarkdownTable) -> [[[MarkdownAnnotationBadge]]] {
        guard marks.contains(where: { $0.messageID == messageID }) else { return [] }
        return shown.rows.enumerated().map { row, cells in
            cells.enumerated().map { column, cell in
                MarkdownAnnotationBadge.badges(
                    marks, messageID: messageID, blockIndex: cell.blockIndex, in: cell.string,
                    whole: table.rows[row][column].string)
            }
        }
    }

    @MainActor private static var windowWidth: CGFloat? {
        UIApplication.shared.connectedScenes.lazy.compactMap { $0 as? UIWindowScene }
            .first?.windows.first?.bounds.width
    }

    private func scroller(_ table: MarkdownTable, _ layout: MarkdownTableLayout) -> some View {
        let line = 1 / max(displayScale, 1)
        let color = Color(uiColor: .separator)
        return ScrollView(.horizontal) {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(table.rows.indices, id: \.self) { row in
                    HStack(alignment: .top, spacing: 0) {
                        ForEach(table.alignments.indices, id: \.self) { column in
                            cell(table, row, column, layout)
                                .overlay(alignment: .trailing) { color.frame(width: line) }
                        }
                    }
                    .overlay(alignment: .leading) { color.frame(width: line) }
                    .overlay(alignment: .bottom) { color.frame(height: line) }
                    .overlay(alignment: .top) { if row == 0 { color.frame(height: line) } }
                    // By row, so that no layer is as large as the table.
                    .background(MarkdownTableLayout.fill(row: row).map { Color(uiColor: $0) } ?? .clear)
                }
            }
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
    }

    private func cell(
        _ table: MarkdownTable, _ row: Int, _ column: Int, _ layout: MarkdownTableLayout
    ) -> some View {
        let padding = MarkdownTableLayout.padding(metrics)
        let width = layout.widths[column] - 2 * padding.width
        let text = table.rows[row][column]
        let role = MarkdownTableLayout.role(row: row)
        var shown = role
        shown.muted = muted && row > 0
        let cellBadges = badges(table)
        let height = MarkdownAnnotationBadge.size(
            text, role, metrics, width: width,
            badges: cellBadges.indices.contains(row) ? cellBadges[row][column] : []).height
        // `table` may be the bounded one, whose cells are the start of this table's.
        let whole = self.table.rows[row][column]
        return SelectableTextBlock(
            text: text,
            role: shown,
            whole: whole.string == text.string ? nil : whole,
            sizing: .fixed(CGSize(width: width, height: height)),
            alignment: alignment(table.alignments[column]),
            // A container's label is no stop, so the first cell speaks the item's marker.
            label: row == 0 && column == 0 ? label : table.label(row: row, column: column))
            .frame(width: layout.widths[column], height: layout.heights[row])
    }

    private func alignment(_ alignment: MarkdownAlignment) -> NSTextAlignment {
        switch alignment {
        case .unspecified: .natural
        case .left: .left
        case .center: .center
        case .right: .right
        }
    }
}

extension MarkdownTable {
    @MainActor func copy() { Clipboard.pasteboard.string = plainText }
}

/// Selection stays within a cell, so the whole table has its own copy control.
private struct CopyTableButton: View {
    let table: MarkdownTable
    @RowLocal private var copied = false

    var body: some View {
        Button {
            table.copy()
            copied = true
        } label: {
            Label(copied ? "Copied" : "Copy table", systemImage: copied ? "checkmark" : "doc.on.doc")
                .font(.caption)
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .frame(maxWidth: .infinity, alignment: .trailing)
        .task(id: copied) {
            guard copied else { return }
            try? await Task.sleep(for: .seconds(2))
            copied = false
        }
        .accessibilityIdentifier("markdown.copyTable")
    }
}

/// Table layouts, kept so that drawing a table again measures nothing.
@MainActor
enum MarkdownTableCache {
    private final class Key: NSObject {
        let table: MarkdownTable
        let metrics: MarkdownMetrics
        let available: CGFloat
        let viewport: CGFloat
        private let hashed: Int

        init(_ table: MarkdownTable, _ metrics: MarkdownMetrics, _ available: CGFloat, _ viewport: CGFloat) {
            self.table = table
            self.metrics = metrics
            self.available = available
            self.viewport = viewport
            var hasher = Hasher()
            for row in table.rows { for cell in row { hasher.combine(cell.string) } }
            hasher.combine(metrics)
            hasher.combine(available)
            hasher.combine(viewport)
            hashed = hasher.finalize()
        }

        override var hash: Int { hashed }

        override func isEqual(_ object: Any?) -> Bool {
            guard let other = object as? Key else { return false }
            return hashed == other.hashed && metrics == other.metrics
                && available == other.available && viewport == other.viewport
                && table.alignments.count == other.table.alignments.count
                && table.rows.count == other.table.rows.count
                && zip(table.rows.joined(), other.table.rows.joined()).allSatisfy { $0.isSame(as: $1) }
        }
    }

    private final class Value {
        let layout: MarkdownTableLayout
        init(_ layout: MarkdownTableLayout) { self.layout = layout }
    }

    /// A key keeps its table.
    static let costLimit = 4 * 1024 * 1024

    static func cost(_ table: MarkdownTable) -> Int {
        table.rows.joined().reduce(0) { $0 + 64 + $1.string.utf8.count + 96 * $1.spans.count }
    }

    /// Of the table that is still arriving. A layout pass asks more than once.
    private static var arriving: (key: Key, layout: MarkdownTableLayout)?

    private static let cache: NSCache<Key, Value> = {
        let cache = NSCache<Key, Value>()
        cache.countLimit = 512
        cache.totalCostLimit = costLimit
        return cache
    }()

    /// How many tables have been laid out, for the performance gates.
    private(set) static var layoutCount = 0

    static func layout(
        _ table: MarkdownTable, _ metrics: MarkdownMetrics, available: CGFloat, viewport: CGFloat,
        isCached: Bool = true, badges: [[[MarkdownAnnotationBadge]]] = []
    ) -> MarkdownTableLayout {
        // A table with notes is laid out for them, and not kept: notes come and go.
        if badges.contains(where: { $0.contains { !$0.isEmpty } }) {
            return MarkdownTableLayout.make(table, metrics, available: available, viewport: viewport, badges: badges)
        }
        let key = Key(table, metrics, available, viewport)
        if let hit = cache.object(forKey: key) { return hit.layout }
        if !isCached, let arriving, arriving.key.isEqual(key) { return arriving.layout }
        layoutCount += 1
        let layout = MarkdownTableLayout.make(
            table, metrics, available: available, viewport: viewport)
        if isCached {
            arriving = nil
            cache.setObject(Value(layout), forKey: key, cost: cost(table))
        } else {
            arriving = (key, layout)
        }
        return layout
    }
}
