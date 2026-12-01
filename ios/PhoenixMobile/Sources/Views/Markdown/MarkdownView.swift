import SwiftUI

/// Vertical space around rows: the web's margins, collapsed as CSS does.
enum MarkdownSpacing {
    /// How many of a row's containers also hold the row before it.
    static func shared(_ row: MarkdownRow, after previous: MarkdownRow?) -> Int {
        guard let previous else { return 0 }
        return zip(row.containers, previous.containers)
            .prefix { current, _ in !current.starts }
            .count
    }

    /// Web pixels between a row and the one before it.
    static func gap(_ row: MarkdownRow, after previous: MarkdownRow?) -> CGFloat {
        guard let previous else { return 0 }
        let shared = shared(row, after: previous)
        let opened = row.containers.dropFirst(shared)
        let closed = previous.containers.dropFirst(shared)
        // A quote has padding, which its contents' margins do not cross.
        var above: CGFloat = 0
        var crossesPadding = true
        for container in opened where crossesPadding {
            above = max(above, margin(container))
            if case .quote = container { crossesPadding = false }
        }
        if crossesPadding {
            above = max(above, top(row.kind, inQuote: inQuote(row), first: !opened.isEmpty))
        }
        var below: CGFloat = 0
        crossesPadding = true
        for (index, container) in closed.enumerated() where crossesPadding {
            let sameList = index == 0 && opened.first.map(continuesList) ?? false
            below = max(below, sameList ? 4 : closing(container))
            if case .quote = container { crossesPadding = false }
        }
        if crossesPadding {
            below = max(below, bottom(previous.kind, inQuote: inQuote(previous), last: !closed.isEmpty))
        }
        return max(above, below)
    }

    static func inQuote(_ row: MarkdownRow) -> Bool {
        row.containers.contains { if case .quote = $0 { true } else { false } }
    }

    private static func continuesList(_ container: MarkdownContainer) -> Bool {
        if case .item(_, _, _, let opensList) = container { !opensList } else { false }
    }

    /// The margin after a container whose list, if any, ends with it.
    private static func closing(_ container: MarkdownContainer) -> CGFloat {
        if case .item = container { 8 } else { margin(container) }
    }

    private static func margin(_ container: MarkdownContainer) -> CGFloat {
        switch container {
        case .quote: 12
        case .item(_, _, _, let opensList): opensList ? 8 : 4
        case .note: 4
        }
    }

    private static func top(_ kind: MarkdownRow.Kind, inQuote: Bool, first: Bool) -> CGFloat {
        switch kind {
        case .heading: first ? 0 : 16
        case .code: 8
        case .table: 12
        case .rule: 16
        case .paragraph, .source, .empty: 0
        }
    }

    private static func bottom(_ kind: MarkdownRow.Kind, inQuote: Bool, last: Bool) -> CGFloat {
        switch kind {
        case .heading, .code: 8
        case .table: 12
        case .rule: 16
        case .paragraph, .source: inQuote || last ? 0 : 8
        case .empty: 0
        }
    }
}

/// Renders the rows of one text content block.
struct MarkdownView: View {
    let content: MarkdownContent

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(content.rows) { row in
                let index = row.id.ordinal
                MarkdownRowView(
                    row: row,
                    previous: index > 0 ? content.rows[index - 1] : nil,
                    next: index + 1 < content.rows.count ? content.rows[index + 1] : nil,
                    startsNotes: content.notesStart == index)
                    .equatable()
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct MarkdownRowView: View, Equatable {
    let row: MarkdownRow
    let previous: MarkdownRow?
    let next: MarkdownRow?
    let startsNotes: Bool

    @Environment(\.dynamicTypeSize) private var size
    @Environment(\.legibilityWeight) private var legibility

    private var metrics: MarkdownMetrics { MarkdownMetrics(size, legibility: legibility) }

    static let indentedDepth = 6

    static func == (a: Self, b: Self) -> Bool {
        a.row == b.row
            // `==` takes canonically equivalent strings for equal.
            && zip(a.row.texts, b.row.texts).allSatisfy { $0.isSame(as: $1) }
            && a.previous?.kind == b.previous?.kind
            && a.previous?.containers == b.previous?.containers
            && a.next?.containers == b.next?.containers
            && a.startsNotes == b.startsNotes
    }

    var body: some View {
        if startsNotes {
            SelectableTextBlock(
                text: MarkdownText(string: "Footnotes", spans: [], blockIndex: nil),
                role: MarkdownRole(kind: .heading(2)))
                .padding(.top, previous == nil ? 0 : metrics.space(16))
                .padding(.bottom, metrics.space(8))
        }
        wrapped(0)
    }

    /// The row inside its containers from `depth` in. The gap above goes inside
    /// those it shares with the previous row, so that a quote has no holes.
    private func wrapped(_ depth: Int) -> AnyView {
        let shared = startsNotes ? 0 : MarkdownSpacing.shared(row, after: previous)
        if depth == shared, gap > 0 {
            return AnyView(enclosed(depth).padding(.top, gap))
        }
        return enclosed(depth)
    }

    private var gap: CGFloat {
        startsNotes ? 0 : metrics.space(MarkdownSpacing.gap(row, after: previous))
    }

    private func enclosed(_ depth: Int) -> AnyView {
        guard depth < row.containers.count else { return AnyView(leaf) }
        let inner = wrapped(depth + 1)
        // Deeper containers stop indenting, so that text keeps some width.
        let indents = depth < Self.indentedDepth
        switch row.containers[depth] {
        case .quote(let starts):
            let ends = !(next.map { MarkdownSpacing.shared($0, after: row) > depth } ?? false)
            return AnyView(MarkdownQuote(
                starts: starts, ends: ends, indents: indents, metrics: metrics) { inner })
        case .item(let ordinal, let task, let starts, _):
            return AnyView(MarkdownItemLayout(
                marker: starts ? MarkdownMarker(ordinal: ordinal, task: task, depth: itemDepth(depth)) : nil,
                font: markerFont, muted: muted, indents: indents, metrics: metrics) { inner })
        case .note(let number, let starts):
            return AnyView(MarkdownItemLayout(
                marker: starts ? MarkdownMarker(ordinal: UInt64(number), task: nil, depth: 0) : nil,
                font: markerFont, muted: false, indents: indents, metrics: metrics) { inner })
        }
    }

    private func itemDepth(_ depth: Int) -> Int {
        row.containers.prefix(depth).filter { if case .item = $0 { true } else { false } }.count
    }

    private var muted: Bool { MarkdownSpacing.inQuote(row) }

    /// What the containers' indents leave of a paragraph's width.
    private var column: CGFloat {
        let indents = row.containers.prefix(Self.indentedDepth).map { container in
            if case .quote = container { metrics.space(32) + 3 } else { metrics.space(24) }
        }
        return max(80, MarkdownBounds.column - indents.reduce(0, +))
    }

    /// A marker lines up with the first line it stands beside.
    private var markerFont: UIFont {
        let kind: MarkdownRole.Kind
        if case .heading(let level, _) = row.kind { kind = .heading(level) } else { kind = .body }
        return MarkdownRole(kind: kind).font(metrics)
    }

    /// What VoiceOver says before the row's text.
    private var label: String? {
        let spoken = row.containers.filter(\.starts).compactMap { container -> String? in
            switch container {
            case .quote: "Quote"
            case .item(let ordinal, let task, _, _):
                [ordinal.map { "\($0)." } ?? (task == nil ? "Bullet" : nil),
                 task.map { $0 ? "Completed" : "Not completed" }]
                    .compactMap { $0 }.joined(separator: " ")
            case .note(let number, _): "Footnote \(number)"
            }
        }
        return spoken.isEmpty ? nil : spoken.joined(separator: ", ")
    }

    @ViewBuilder
    private func prose(_ text: MarkdownText, _ kind: MarkdownRole.Kind) -> some View {
        let role = MarkdownRole(kind: kind, muted: muted)
        if let shown = MarkdownBounds.prefix(text, role, metrics, column: column) {
            VStack(alignment: .leading, spacing: 0) {
                SelectableTextBlock(text: shown, role: role, label: label)
                MarkdownShowAllButton(text: text, role: role)
            }
        } else {
            SelectableTextBlock(text: text, role: role, label: label)
        }
    }

    @ViewBuilder private var leaf: some View {
        switch row.kind {
        case .paragraph(let text):
            prose(text, .body)
        case .heading(let level, let text):
            prose(text, .heading(level))
        case .source(let text):
            prose(text, .body)
        case .code(_, let text):
            MarkdownCodeBlock(text: text, metrics: metrics, label: label)
        case .table(let table):
            MarkdownPlainTable(table: table, label: label)
        case .rule:
            Rectangle()
                .fill(Color(uiColor: .separator))
                .frame(height: 1)
                .accessibilityElement()
                .accessibilityLabel(label ?? "")
                .accessibilityHidden(label == nil)
        case .empty:
            Text(" ")
                .font(Font(markerFont))
                .accessibilityLabel(label ?? "")
        }
    }
}

struct MarkdownMarker: Equatable {
    var ordinal: UInt64?
    var task: Bool?
    var depth: Int

    var text: String {
        if let ordinal { return "\(ordinal)." }
        return ["•", "◦", "▪"][min(depth, 2)]
    }
}

/// The web's 24px indent, with the marker drawn in it.
struct MarkdownItemLayout<Content: View>: View {
    let marker: MarkdownMarker?
    let font: UIFont
    let muted: Bool
    let indents: Bool
    let metrics: MarkdownMetrics
    @ViewBuilder let content: () -> Content

    var body: some View {
        HStack(alignment: .top, spacing: 0) {
            if let marker {
                drawn(MarkdownGlyph.text(marker.text, font))
                    .padding(.trailing, metrics.space(6))
                    .frame(minWidth: indents ? metrics.space(24) : 0, alignment: .trailing)
                if let task = marker.task {
                    drawn(MarkdownGlyph.box(checked: task, font))
                        .padding(.trailing, metrics.space(6))
                }
            } else {
                Color.clear.frame(width: indents ? metrics.space(24) : 0, height: 1)
            }
            content()
        }
        .accessibilityElement(children: .contain)
    }

    /// Drawn, and so no element of its own: it is spoken with the text
    /// (`MarkdownRowView.label`).
    private func drawn(_ glyph: MarkdownGlyph) -> some View {
        MarkdownGlyphView(glyph: glyph, color: muted ? MarkdownColor.muted : .label)
            .frame(width: glyph.size.width, height: glyph.size.height)
            .accessibilityHidden(true)
    }
}

/// A list marker or a task box, as something to draw.
struct MarkdownGlyph {
    let size: CGSize
    let draw: (UIColor) -> Void

    static func text(_ string: String, _ font: UIFont) -> MarkdownGlyph {
        let size = (string as NSString).size(withAttributes: [.font: font])
        return MarkdownGlyph(size: CGSize(width: ceil(size.width), height: ceil(size.height))) { color in
            (string as NSString).draw(
                at: .zero, withAttributes: [.font: font, .foregroundColor: color])
        }
    }

    static func box(checked: Bool, _ font: UIFont) -> MarkdownGlyph {
        let image = UIImage(
            systemName: checked ? "checkmark.square.fill" : "square",
            withConfiguration: UIImage.SymbolConfiguration(font: font)) ?? UIImage()
        return MarkdownGlyph(size: image.size) { color in
            image.withTintColor(color, renderingMode: .alwaysOriginal).draw(at: .zero)
        }
    }
}

private struct MarkdownGlyphView: UIViewRepresentable {
    let glyph: MarkdownGlyph
    let color: UIColor

    final class Drawing: UIView {
        var content: (glyph: MarkdownGlyph, color: UIColor)? {
            didSet { setNeedsDisplay() }
        }

        override func draw(_ rect: CGRect) {
            guard let content else { return }
            content.glyph.draw(content.color.resolvedColor(with: traitCollection))
        }
    }

    func makeUIView(context: Context) -> Drawing {
        let view = Drawing()
        view.isOpaque = false
        view.backgroundColor = .clear
        view.isUserInteractionEnabled = false
        view.contentMode = .redraw
        view.registerForTraitChanges(
            [UITraitUserInterfaceStyle.self, UITraitAccessibilityContrast.self]
        ) { (view: Drawing, _: UITraitCollection) in
            view.setNeedsDisplay()
        }
        return view
    }

    func updateUIView(_ view: Drawing, context: Context) {
        view.content = (glyph, color)
    }
}

struct MarkdownQuote<Content: View>: View {
    let starts: Bool
    let ends: Bool
    let indents: Bool
    let metrics: MarkdownMetrics
    @ViewBuilder let content: () -> Content

    var body: some View {
        content()
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.leading, indents ? metrics.space(16) + 3 : 0)
            .padding(.trailing, indents ? metrics.space(16) : 0)
            .padding(.top, starts ? metrics.space(8) : 0)
            .padding(.bottom, ends ? metrics.space(8) : 0)
            .background(
                Color(uiColor: .tertiarySystemFill),
                in: UnevenRoundedRectangle(
                    bottomTrailingRadius: ends ? 6 : 0, topTrailingRadius: starts ? 6 : 0))
            .overlay(alignment: .leading) {
                Rectangle().fill(Color.accentColor).frame(width: 3)
            }
    }
}

/// A box that scrolls sideways by itself. Its size follows from the text, so a
/// long block is never laid out to be measured.
struct MarkdownCodeBlock: View {
    let text: MarkdownText
    let metrics: MarkdownMetrics
    let label: String?

    var body: some View {
        let role = MarkdownRole(kind: .code)
        if let shown = MarkdownBounds.prefix(text, role, metrics) {
            VStack(alignment: .leading, spacing: 0) {
                box(shown)
                MarkdownShowAllButton(text: text, role: role)
            }
        } else {
            box(text)
        }
    }

    private func box(_ text: MarkdownText) -> some View {
        let size = MarkdownCodeSize.size(text.string, metrics)
        return ScrollView(.horizontal) {
            SelectableTextBlock(
                text: text, role: MarkdownRole(kind: .code), sizing: .fixed(size), label: label)
                .padding(metrics.space(12))
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
        .frame(height: size.height + 2 * metrics.space(12))
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.layoutDirection, .leftToRight)
        .background(Color(uiColor: .tertiarySystemFill), in: RoundedRectangle(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color(uiColor: .separator), lineWidth: 1))
        .accessibilityIdentifier("markdown.code")
    }
}

/// Stands in for tables until they have a layout of their own: every cell shown.
struct MarkdownPlainTable: View {
    let table: MarkdownTable
    let label: String?

    var body: some View {
        Grid(alignment: .topLeading, horizontalSpacing: 12, verticalSpacing: 8) {
            ForEach(Array(table.rows.enumerated()), id: \.offset) { index, row in
                GridRow {
                    ForEach(Array(row.enumerated()), id: \.offset) { _, cell in
                        SelectableTextBlock(
                            text: cell, role: MarkdownRole(kind: index == 0 ? .headerCell : .cell),
                            label: index == 0 ? label : nil)
                    }
                }
            }
        }
    }
}
