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
            if container.hasPadding { crossesPadding = false }
        }
        if crossesPadding {
            above = max(above, top(row.kind, inQuote: inQuote(row), first: !opened.isEmpty))
        }
        var below: CGFloat = 0
        crossesPadding = true
        for (index, container) in closed.enumerated() where crossesPadding {
            let sameList = index == 0 && opened.first.map(continuesList) ?? false
            below = max(below, sameList ? 4 : closing(container))
            if container.hasPadding { crossesPadding = false }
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
        case .details: 9.6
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
        case .paragraph, .source, .empty, .summary: 0
        }
    }

    private static func bottom(_ kind: MarkdownRow.Kind, inQuote: Bool, last: Bool) -> CGFloat {
        switch kind {
        case .heading, .code: 8
        case .table: 12
        case .rule: 16
        case .paragraph, .source: inQuote || last ? 0 : 8
        case .empty: 0
        case .summary: 9.6
        }
    }
}

extension MarkdownContainer {
    /// Its contents' margins do not cross its padding.
    var hasPadding: Bool {
        switch self {
        case .quote, .details: true
        case .item, .note: false
        }
    }
}

/// Which disclosures the user has opened or closed. Kept outside the rows, so
/// that a row that is recycled, or a message that is parsed again, keeps it.
@MainActor @Observable
final class MarkdownExpansion {
    static let shared = MarkdownExpansion()

    struct Key: Hashable {
        var messageID: String
        /// The summary's `disclosure`.
        var number: Int
    }

    private var chosen: [Key: Bool] = [:]

    func isOpen(_ key: Key, by source: Bool) -> Bool { chosen[key] ?? source }

    func set(_ key: Key, open: Bool) { chosen[key] = open }

    /// What a text is called while it arrives: it is not yet a message.
    static func streamingID(_ requestID: String?) -> String { "streaming/\(requestID ?? "")" }

    /// The text of `requestID` is now `messageID`, or will never be a message.
    func finish(_ requestID: String, as messageID: String?) {
        let streaming = Self.streamingID(requestID)
        for (key, open) in chosen where key.messageID == streaming {
            chosen[key] = nil
            guard let messageID else { continue }
            var moved = key
            moved.messageID = messageID
            chosen[moved] = open
        }
    }

    func removeAll() { chosen.removeAll() }

    /// Opens the disclosures that hold the block, so that a passage brought into view
    /// is not hidden.
    func open(around blockIndex: UInt32, messageID: String, in contents: [MarkdownContent]) {
        for content in contents {
            guard let row = content.rows.firstIndex(where: { $0.texts.contains { $0.blockIndex == blockIndex } })
            else { continue }
            var summary = content.rows[row].summary
            while let position = summary {
                set(Self.key(content.rows[position], messageID: messageID), open: true)
                summary = content.rows[position].summary
            }
            return
        }
    }

    static func key(_ row: MarkdownRow, messageID: String) -> Key {
        Key(messageID: messageID, number: row.disclosure ?? 0)
    }
}

/// Renders the rows of one text content block.
struct MarkdownView: View {
    let content: MarkdownContent
    /// Whether the last row may still change.
    var isStreaming = false

    @Environment(\.markdownMessageID) private var messageID

    /// Rows of closed disclosures are not drawn at all.
    private var rows: [MarkdownRow] {
        guard content.rows.contains(where: { $0.summary != nil }) else { return content.rows }
        return content.rows.filter { row in
            guard let position = row.summary,
                  case .summary(_, let open) = content.rows[position].kind
            else { return true }
            let key = MarkdownExpansion.key(content.rows[position], messageID: messageID)
            return MarkdownExpansion.shared.isOpen(key, by: open)
        }
    }

    var body: some View {
        let rows = rows
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
                MarkdownRowView(
                    row: row,
                    previous: index > 0 ? rows[index - 1] : nil,
                    next: index + 1 < rows.count ? rows[index + 1] : nil,
                    startsNotes: row.id.isNote && row.id.ordinal == 0,
                    isTail: isStreaming && index + 1 == rows.count)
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
    /// The row that is still arriving.
    var isTail = false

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
            && a.startsNotes == b.startsNotes && a.isTail == b.isTail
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
        case .details(let starts):
            let ends = !(next.map { MarkdownSpacing.shared($0, after: row) > depth } ?? false)
            return AnyView(MarkdownDisclosureBox(
                starts: starts, ends: ends, metrics: metrics) { inner })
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

    @ViewBuilder
    private func tail(_ text: MarkdownText, _ kind: MarkdownRole.Kind) -> some View {
        let role = MarkdownRole(kind: kind, muted: muted)
        // Its end is what is arriving.
        let shown = MarkdownBounds.suffix(text, role, metrics, column: column) ?? text
        // The paragraph's, whose first strong character the end shown may have cut off.
        let direction = MarkdownTextCache.writingDirection(text.string)
        // By the whole text, as what is shown of it grows and shrinks.
        if text.string.utf16.count > MarkdownTailText.textViewLimit {
            MarkdownTailText(text: shown, role: role, metrics: metrics, label: label, direction: direction)
        } else {
            SelectableTextBlock(text: shown, role: role, label: label, isTail: true, direction: direction)
        }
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
            case .details: nil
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
                SelectableTextBlock(text: shown, role: role, whole: text, label: label)
                MarkdownShowAllButton(text: text, role: role)
            }
        } else {
            SelectableTextBlock(text: text, role: role, label: label)
        }
    }

    @ViewBuilder private var leaf: some View {
        switch row.kind {
        case .paragraph(let text) where isTail, .source(let text) where isTail:
            tail(text, .body)
        case .heading(let level, let text) where isTail:
            tail(text, .heading(level))
        case .paragraph(let text):
            prose(text, .body)
        case .heading(let level, let text):
            prose(text, .heading(level))
        case .source(let text):
            prose(text, .body)
        case .code(_, let text):
            MarkdownCodeBlock(text: text, metrics: metrics, label: label, isTail: isTail)
        case .table(let table):
            MarkdownTableView(
                table: table, metrics: metrics, label: label, muted: muted, isTail: isTail)
        case .rule:
            Rectangle()
                .fill(Color(uiColor: .separator))
                .frame(height: 1)
                .accessibilityElement()
                .accessibilityLabel(label ?? "")
                .accessibilityHidden(label == nil)
        case .summary(let text, let open):
            MarkdownSummaryRow(row: row, text: text, opensInSource: open, metrics: metrics)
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
    var isTail = false

    @Environment(\.markdownMessageID) private var messageID
    @Environment(\.markdownAnnotationMarks) private var marks

    var body: some View {
        let role = MarkdownRole(kind: .code)
        if isTail {
            box(MarkdownBounds.suffix(text, role, metrics) ?? text)
        } else if let shown = MarkdownBounds.prefix(text, role, metrics) {
            VStack(alignment: .leading, spacing: 0) {
                box(shown, whole: text)
                MarkdownShowAllButton(text: text, role: role)
            }
        } else {
            box(text)
        }
    }

    private func box(_ text: MarkdownText, whole: MarkdownText? = nil) -> some View {
        var size = MarkdownCodeSize.size(text.string, metrics)
        // Room for the numbers of annotated passages, made in their lines.
        size.width += MarkdownAnnotationBadge.badges(
            marks, messageID: messageID, blockIndex: text.blockIndex, in: text.string, whole: whole?.string
        ).reduce(0) { $0 + $1.width }
        return ScrollView(.horizontal) {
            block(text, size, whole: whole).padding(metrics.space(12))
        }
        .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
        .frame(height: size.height + 2 * metrics.space(12))
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.layoutDirection, .leftToRight)
        .background(Color(uiColor: .tertiarySystemFill), in: RoundedRectangle(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color(uiColor: .separator), lineWidth: 1))
        .accessibilityIdentifier("markdown.code")
    }

    @ViewBuilder
    private func block(_ text: MarkdownText, _ size: CGSize, whole: MarkdownText?) -> some View {
        let role = MarkdownRole(kind: .code)
        if isTail {
            Text(verbatim: text.string)
                .font(Font(role.font(metrics)))
                .lineSpacing(MarkdownCodeSize.lineHeight(metrics) - role.font(metrics).lineHeight)
                .frame(width: size.width, height: size.height, alignment: .topLeading)
                .modifier(MarkdownTailSpeech(text: text.string, role: role, label: label))
        } else {
            SelectableTextBlock(text: text, role: role, whole: whole, sizing: .fixed(size), label: label)
        }
    }
}

/// The web's bordered box, drawn row by row like a quote.
struct MarkdownDisclosureBox<Content: View>: View {
    let starts: Bool
    let ends: Bool
    let metrics: MarkdownMetrics
    @ViewBuilder let content: () -> Content

    var body: some View {
        let shape = UnevenRoundedRectangle(
            topLeadingRadius: starts ? 4 : 0, bottomLeadingRadius: ends ? 4 : 0,
            bottomTrailingRadius: ends ? 4 : 0, topTrailingRadius: starts ? 4 : 0)
        content()
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, metrics.space(12))
            .padding(.top, starts ? metrics.space(8) : 0)
            .padding(.bottom, ends ? metrics.space(8) : 0)
            .background(Color(uiColor: .quaternarySystemFill), in: shape)
            .overlay(MarkdownBoxEdges(starts: starts, ends: ends)
                .stroke(Color(uiColor: .separator), lineWidth: 1))
    }
}

/// The sides of a box, and the ends this row has.
private struct MarkdownBoxEdges: Shape {
    let starts: Bool
    let ends: Bool

    func path(in rect: CGRect) -> Path {
        var path = Path()
        for (from, to, drawn) in [
            (CGPoint(x: rect.minX, y: rect.minY), CGPoint(x: rect.minX, y: rect.maxY), true),
            (CGPoint(x: rect.maxX, y: rect.minY), CGPoint(x: rect.maxX, y: rect.maxY), true),
            (CGPoint(x: rect.minX, y: rect.minY), CGPoint(x: rect.maxX, y: rect.minY), starts),
            (CGPoint(x: rect.minX, y: rect.maxY), CGPoint(x: rect.maxX, y: rect.maxY), ends),
        ] where drawn {
            path.move(to: from)
            path.addLine(to: to)
        }
        return path
    }
}

/// A summary: its button, and its text, which can be selected.
struct MarkdownSummaryRow: View {
    let row: MarkdownRow
    let text: MarkdownText
    let opensInSource: Bool
    let metrics: MarkdownMetrics

    @Environment(\.markdownMessageID) private var messageID
    @Environment(\.markdownNotes) private var notes
    @Environment(\.markdownAnnotationMarks) private var marks
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// The button speaks at most this much of the summary. A longer one is also
    /// spoken by its text.
    static let spokenLimit = 200

    static func spoken(_ text: MarkdownText) -> String {
        if text.string.isEmpty { return "Details" }
        guard let start = MarkdownBounds.prefix(text, units: spokenLimit) else { return text.string }
        return start.string + "\u{2026}"
    }

    /// What the box and the button leave of a paragraph's width.
    private var column: CGFloat { max(80, MarkdownBounds.column - metrics.space(24) - 44) }

    private var key: MarkdownExpansion.Key {
        MarkdownExpansion.key(row, messageID: messageID)
    }

    var body: some View {
        let open = MarkdownExpansion.shared.isOpen(key, by: opensInSource)
        let role = MarkdownRole(kind: .summary)
        let shown = MarkdownBounds.prefix(text, role, metrics, column: column)
        let isLong = MarkdownBounds.prefix(text, units: Self.spokenLimit) != nil
        // The button speaks the text in its place, and so offers its actions.
        let textHidden = !isLong && MarkdownSpoken(label: nil, text: shown ?? text, isHeading: false).links.isEmpty
        HStack(alignment: .top, spacing: 0) {
            Button {
                withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.15)) {
                    MarkdownExpansion.shared.set(key, open: !open)
                }
            } label: {
                Image(systemName: open ? "chevron.down" : "chevron.right")
                    .font(.caption.weight(.semibold))
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
            .accessibilityLabel(Self.spoken(text))
            .accessibilityValue(open ? "Expanded" : "Collapsed")
            .accessibilityIdentifier("markdown.disclosure")
            .accessibilityActions {
                if textHidden, let notes, let whole = MarkdownSelection.whole(text, messageID: messageID) {
                    Button("Add note") { notes(.add(whole)) }
                }
            }
            // The button speaks the summary, links or not, and so all its notes.
            .modifier(SpokenNotes(notes: !isLong ? MarkdownAnnotationMark.drawn(
                marks, messageID: messageID, blockIndex: text.blockIndex, in: text.string).filter(\.isEnd) : []))
            VStack(alignment: .leading, spacing: 0) {
                SelectableTextBlock(text: shown ?? text, role: role, whole: shown == nil ? nil : text, speaksOnlyLinks: !isLong)
                    .accessibilityHidden(textHidden)
                if shown != nil { MarkdownShowAllButton(text: text, role: role) }
            }
            // Lines the first line up with the middle of the button.
            .padding(.top, max(0, (44 - role.font(metrics).lineHeight) / 2))
        }
        .frame(minHeight: 44, alignment: .top)
        // The button's own space stands in for the box's padding beside it.
        .padding(.leading, -metrics.space(12))
        .padding(.vertical, -metrics.space(6))
    }
}

/// The notes on a passage that a control speaks in the text's place, spoken with it.
private struct SpokenNotes: ViewModifier {
    let notes: [MarkdownAnnotationMark]

    func body(content: Content) -> some View {
        var view = AnyView(content)
        for note in notes.sorted(by: { $0.number < $1.number }) {
            view = AnyView(view.accessibilityCustomContent(
                Text("Note \(note.number)"), Text(note.note), importance: .high))
        }
        return view
    }
}
