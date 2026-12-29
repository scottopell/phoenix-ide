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

    private func scroller(_ shown: MarkdownTable, _ layout: MarkdownTableLayout) -> some View {
        ScrollView(.horizontal) {
            MarkdownTableCanvas(
                table: shown, whole: table, layout: layout, metrics: metrics, label: label, muted: muted,
                badges: badges(shown))
                .frame(width: layout.widths.reduce(0, +), height: layout.heights.reduce(0, +))
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
    }
}

extension MarkdownTable {
    @MainActor func copy() { Clipboard.pasteboard.string = plainText }
}

/// The whole table's own copy control, for a table alone and one not drawn whole.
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
