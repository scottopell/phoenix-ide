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

/// Offers its content the proposed width and the height `height` gives for it.
private struct HeightForWidth: Layout {
    let height: @MainActor (CGFloat) -> CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width.map { $0.isFinite ? $0 : 0 } ?? 0
        return CGSize(width: width, height: MainActor.assumeIsolated { height(width) })
    }

    func placeSubviews(
        in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
    ) {
        for view in subviews { view.place(at: bounds.origin, proposal: ProposedViewSize(bounds.size)) }
    }
}

/// A table that scrolls sideways by itself when it does not fit.
struct MarkdownTableView: View {
    let table: MarkdownTable
    let metrics: MarkdownMetrics
    let label: String?

    @Environment(\.markdownViewport) private var viewport
    @Environment(\.displayScale) private var displayScale

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HeightForWidth(height: { layout($0).height }) {
                GeometryReader { geometry in
                    scroller(layout(geometry.size.width))
                }
            }
            CopyTableButton(table: table)
        }
        .environment(\.layoutDirection, .leftToRight)
        .accessibilityElement(children: .contain)
        .accessibilityLabel([
            label, "Table, \(table.alignments.count) columns, \(table.rows.count - 1) rows",
        ].compactMap { $0 }.joined(separator: ", "))
        .accessibilityIdentifier("markdown.table")
    }

    private func layout(_ available: CGFloat) -> MarkdownTableLayout {
        MarkdownTableCache.layout(
            table, metrics, available: available,
            viewport: viewport ?? Self.windowWidth ?? available)
    }

    @MainActor private static var windowWidth: CGFloat? {
        UIApplication.shared.connectedScenes.lazy.compactMap { $0 as? UIWindowScene }
            .first?.windows.first?.bounds.width
    }

    private func scroller(_ layout: MarkdownTableLayout) -> some View {
        ScrollView(.horizontal) {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(table.rows.indices, id: \.self) { row in
                    HStack(alignment: .top, spacing: 0) {
                        ForEach(table.alignments.indices, id: \.self) { column in
                            cell(row, column, layout)
                        }
                    }
                }
            }
            .background(decoration(layout))
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
    }

    private func cell(_ row: Int, _ column: Int, _ layout: MarkdownTableLayout) -> some View {
        let padding = MarkdownTableLayout.padding(metrics)
        let width = layout.widths[column] - 2 * padding.width
        let text = table.rows[row][column]
        let role = MarkdownTableLayout.role(row: row)
        let height = MarkdownTextCache.size(text, role, metrics, width: width).height
        return SelectableTextBlock(
            text: text,
            role: role,
            sizing: .fixed(CGSize(width: width, height: height)),
            alignment: alignment(column),
            label: table.label(row: row, column: column))
            .frame(width: layout.widths[column], height: layout.heights[row])
    }

    private func alignment(_ column: Int) -> NSTextAlignment {
        switch table.alignments[column] {
        case .unspecified: .natural
        case .left: .left
        case .center: .center
        case .right: .right
        }
    }

    /// Header, stripes and lines, in one drawing.
    private func decoration(_ layout: MarkdownTableLayout) -> some View {
        let line = 1 / max(displayScale, 1)
        return Canvas { context, _ in
            var top: CGFloat = 0
            for (row, height) in layout.heights.enumerated() {
                // The second, fourth, ... body row, as `tr:nth-child(even)`.
                let fill: UIColor? = row == 0
                    ? .tertiarySystemFill : row.isMultiple(of: 2) ? .quaternarySystemFill : nil
                if let fill {
                    context.fill(
                        Path(CGRect(x: 0, y: top, width: layout.width, height: height)),
                        with: .color(Color(uiColor: fill)))
                }
                top += height
            }
            let color = GraphicsContext.Shading.color(Color(uiColor: .separator))
            func draw(_ rect: CGRect) { context.fill(Path(rect), with: color) }
            top = 0
            for height in [0] + layout.heights {
                top += height
                draw(CGRect(
                    x: 0, y: min(top, layout.height - line), width: layout.width, height: line))
            }
            var left: CGFloat = 0
            for width in [0] + layout.widths {
                left += width
                draw(CGRect(
                    x: min(left, layout.width - line), y: 0, width: line, height: layout.height))
            }
        }
    }
}

/// Selection stays within a cell, so the whole table has its own copy control.
private struct CopyTableButton: View {
    let table: MarkdownTable
    @State private var copied = false

    var body: some View {
        Button {
            UIPasteboard.general.string = table.plainText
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
                && table.alignments == other.table.alignments
                && table.rows.count == other.table.rows.count
                && zip(table.rows.joined(), other.table.rows.joined()).allSatisfy { $0.isSame(as: $1) }
        }
    }

    private final class Value {
        let layout: MarkdownTableLayout
        init(_ layout: MarkdownTableLayout) { self.layout = layout }
    }

    private static let cache: NSCache<Key, Value> = {
        let cache = NSCache<Key, Value>()
        cache.countLimit = 512
        return cache
    }()

    /// How many tables have been laid out, for the performance gates.
    private(set) static var layoutCount = 0

    static func layout(
        _ table: MarkdownTable, _ metrics: MarkdownMetrics, available: CGFloat, viewport: CGFloat
    ) -> MarkdownTableLayout {
        let key = Key(table, metrics, available, viewport)
        if let hit = cache.object(forKey: key) { return hit.layout }
        layoutCount += 1
        let layout = MarkdownTableLayout.make(
            table, metrics, available: available, viewport: viewport)
        cache.setObject(Value(layout), forKey: key)
        return layout
    }
}
