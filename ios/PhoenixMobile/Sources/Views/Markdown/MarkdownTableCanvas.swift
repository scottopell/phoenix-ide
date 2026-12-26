import Accessibility
import SwiftUI
import UIKit

/// A table's cells, drawn by one view per row with no text view, in one view that is
/// the table's text: it selects, copies, adds notes, follows links, brings passages into
/// view and speaks, all through each cell's laid-out text.
struct MarkdownTableCanvas: UIViewRepresentable {
    /// What is drawn: the whole table, or its start.
    let table: MarkdownTable
    /// The whole table, whose cells `table`'s are the start of.
    let whole: MarkdownTable
    let layout: MarkdownTableLayout
    let metrics: MarkdownMetrics
    let label: String?
    var muted = false
    let badges: [[[MarkdownAnnotationBadge]]]

    @Environment(\.displayScale) private var displayScale
    @Environment(\.openURL) private var openURL
    @Environment(\.markdownMessageID) private var messageID
    @Environment(\.markdownAnnotationMarks) private var marks
    @Environment(\.markdownEmphasized) private var emphasized
    @Environment(\.markdownJump) private var jump
    @Environment(\.markdownJumpTargets) private var jumpTargets
    @Environment(\.markdownNotes) private var notes
    @Environment(\.transcriptSelects) private var transcriptSelects
    @Environment(\.accessibilityVoiceOverEnabled) private var voiceOver

    func makeUIView(context: Context) -> MarkdownTableCanvasView { MarkdownTableCanvasView() }

    func updateUIView(_ view: MarkdownTableCanvasView, context: Context) {
        view.messageID = messageID
        view.notes = notes
        view.isSelectedByTranscript = transcriptSelects && !voiceOver
        let openURL = openURL
        view.open = { openURL($0) }
        view.update(rows: rows, cells: cells, line: 1 / max(displayScale, 1))
        view.mark(marks, emphasized: emphasized)
        if let jumpTargets {
            for index in view.blockIndices { jumpTargets.register(view, messageID: messageID, blockIndex: index) }
        } else if let jump, !MarkdownJump.isHandled(jump), view.accept(jump, claim: { true }) {
            MarkdownJump.handled(jump)
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: MarkdownTableCanvasView, context: Context) -> CGSize? {
        CGSize(width: layout.widths.reduce(0, +), height: layout.heights.reduce(0, +))
    }

    /// On the display's pixel grid, as SwiftUI places views.
    private func pixel(_ value: CGFloat) -> CGFloat {
        let scale = max(displayScale, 1)
        return (value * scale).rounded() / scale
    }

    /// `rect`, with each edge on the pixel grid.
    private func pixel(_ rect: CGRect) -> CGRect {
        let x = pixel(rect.minX), y = pixel(rect.minY)
        return CGRect(x: x, y: y, width: pixel(rect.maxX) - x, height: pixel(rect.maxY) - y)
    }

    private var rows: [MarkdownTableCanvasView.Row] {
        var y: CGFloat = 0
        var x: CGFloat = 0
        let edges = layout.widths.map { width in
            x += width
            return x
        }
        return table.rows.indices.map { row in
            defer { y += layout.heights[row] }
            let exact = CGRect(x: 0, y: y, width: layout.widths.reduce(0, +), height: layout.heights[row])
            return MarkdownTableCanvasView.Row(
                frame: pixel(exact), exact: exact, edges: edges, fill: MarkdownTableLayout.fill(row: row),
                isFirst: row == 0)
        }
    }

    private var cells: [MarkdownTableCanvasView.Cell] {
        let padding = MarkdownTableLayout.padding(metrics)
        var y: CGFloat = 0
        return table.rows.indices.flatMap { row in
            var x: CGFloat = 0
            defer { y += layout.heights[row] }
            return table.alignments.indices.map { column in
                defer { x += layout.widths[column] }
                let width = layout.widths[column] - 2 * padding.width
                let text = table.rows[row][column]
                let role = MarkdownTableLayout.role(row: row)
                var shown = role
                shown.muted = muted && row > 0
                let cellBadges = badges.indices.contains(row) ? badges[row][column] : []
                let height = MarkdownAnnotationBadge.size(text, role, metrics, width: width, badges: cellBadges).height
                let wholeText = whole.rows[row][column]
                return MarkdownTableCanvasView.Cell(
                    content: SelectableTextBlock.Coordinator.Content(
                        text: text, role: shown, metrics: metrics, alignment: Self.alignment(table.alignments[column]),
                        isCached: true, direction: nil, badges: cellBadges),
                    whole: wholeText.string == text.string ? nil : wholeText,
                    label: row == 0 && column == 0 ? label : table.label(row: row, column: column),
                    frame: pixel(CGRect(
                        x: x + padding.width, y: y + (layout.heights[row] - height) / 2, width: width, height: height)),
                    row: row, column: column)
            }
        }
    }

    static func alignment(_ alignment: MarkdownAlignment) -> NSTextAlignment {
        switch alignment {
        case .unspecified: .natural
        case .left: .left
        case .center: .center
        case .right: .right
        }
    }
}

/// One drawn cell: its laid-out text, and what is drawn and spoken with it. The same
/// cell keeps this object while its text stays the same, so VoiceOver's elements keep
/// their host.
@MainActor
final class MarkdownTableCellText: MarkdownSpokenHost, MarkdownInputText {
    private(set) var content: SelectableTextBlock.Coordinator.Content
    private(set) var whole: MarkdownText?
    private(set) var label: String?
    private(set) var frame: CGRect
    private(set) var row: Int
    private(set) var column: Int
    /// Where the cell's text begins in the table's text.
    private(set) var start: Int
    private(set) var geometry: MarkdownTextGeometry
    weak var canvas: MarkdownTableCanvasView?
    var highlighted: [NSRange] = []
    var emphasized: [NSRange] = []
    private var elements: [MarkdownSpokenElement] = []

    init(_ cell: MarkdownTableCanvasView.Cell, start: Int, canvas: MarkdownTableCanvasView) {
        content = cell.content
        whole = cell.whole
        label = cell.label
        frame = cell.frame
        row = cell.row
        column = cell.column
        self.start = start
        self.canvas = canvas
        let (storage, layout, container) = MarkdownLayout.stack(width: cell.frame.width)
        storage.setAttributedString(Self.drawn(cell.content))
        geometry = MarkdownTextGeometry(storage: storage, layout: layout, container: container, origin: cell.frame.origin)
    }

    /// Takes the same cell's new frame, badges, metrics or label, keeping this object, its
    /// text storage and its elements.
    func refresh(_ cell: MarkdownTableCanvasView.Cell, start: Int) {
        self.start = start
        label = cell.label
        whole = cell.whole
        if !content.isSame(as: cell.content) {
            content = cell.content
            geometry.storage.setAttributedString(Self.drawn(cell.content))
        }
        if frame != cell.frame {
            frame = cell.frame
            geometry.container.size = CGSize(width: cell.frame.width, height: .greatestFiniteMagnitude)
            geometry = MarkdownTextGeometry(
                storage: geometry.storage, layout: geometry.layout, container: geometry.container,
                origin: cell.frame.origin)
        }
    }

    /// The text as drawn: a link keeps the text's color (see `markdownDrawnLink`).
    private static func drawn(_ content: SelectableTextBlock.Coordinator.Content) -> NSAttributedString {
        let drawn = NSMutableAttributedString(attributedString: content.attributed)
        drawn.enumerateAttribute(.link, in: NSRange(location: 0, length: drawn.length)) { url, range, _ in
            guard let url else { return }
            drawn.removeAttribute(.link, range: range)
            drawn.addAttribute(.markdownDrawnLink, value: url, range: range)
        }
        return drawn
    }

    var text: MarkdownText { content.text }
    var length: Int { geometry.length }
    var drawnFrame: CGRect? { frame }
    var isBaseRightToLeft: Bool { geometry.isBaseRightToLeft }
    func lineRects(of range: NSRange) -> [CGRect] { geometry.lineRects(of: range) }
    func caret(at index: Int) -> CGRect { geometry.caret(at: index) }
    func index(nearest point: CGPoint) -> Int { geometry.index(nearest: point) }
    var string: String { geometry.storage.string }
    var badges: [MarkdownAnnotationBadge] { content.badges }

    /// The cell's stops for VoiceOver: the cell, then each link in it.
    var spokenElements: [MarkdownSpokenElement] {
        guard let canvas, label != nil || !string.isEmpty else { return [] }
        elements = MarkdownSpokenElement.elements(
            MarkdownSpoken(label: label, text: text, isHeading: false), of: self, in: canvas, whole: true,
            reusing: elements)
        let actions = canvas.noteActions(for: self)
        for element in elements { element.accessibilityCustomActions = actions }
        return elements
    }

    var spokenView: UIView? { canvas }

    func spokenRect(of range: NSRange) -> CGRect {
        range.location == 0 && range.length >= length ? frame : geometry.rect(of: range)
    }

    func follow(_ url: URL) { canvas?.follow(url, in: self) }

    func spokenNotes(in range: NSRange) -> [AXCustomContent] { MarkdownAnnotationBadge.spokenNotes(badges, in: range) }
}

/// Draws one row: its fill, its rules, and its cells' highlights and text.
final class MarkdownTableRowView: UIView {
    var row: MarkdownTableCanvasView.Row?
    var cells: [MarkdownTableCellText] = []
    var line: CGFloat = 1
    var scale: CGFloat = 1

    override init(frame: CGRect) {
        super.init(frame: frame)
        isOpaque = false
        backgroundColor = .clear
        isUserInteractionEnabled = false
        contentMode = .redraw
        // Colors are resolved as the row is drawn.
        registerForTraitChanges([UITraitUserInterfaceStyle.self, UITraitAccessibilityContrast.self]) {
            (view: Self, _) in view.setNeedsDisplay()
        }
    }

    /// How many times the row has been drawn, for tests.
    private(set) var draws = 0

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    override func draw(_ rect: CGRect) {
        draws += 1
        guard let row, let context = UIGraphicsGetCurrentContext() else { return }
        context.translateBy(x: -frame.minX, y: -frame.minY)
        // Each rule is one pixel, at its edge's nearest pixel boundary.
        UIColor.separator.setFill()
        let exact = row.exact
        func pixel(_ value: CGFloat) -> CGFloat { (value * scale).rounded() / scale }
        let top = pixel(exact.minY), bottom = pixel(exact.maxY)
        context.fill(CGRect(x: 0, y: top, width: line, height: bottom - top))
        for edge in row.edges { context.fill(CGRect(x: pixel(edge) - line, y: top, width: line, height: bottom - top)) }
        context.fill(CGRect(x: 0, y: bottom - line, width: pixel(exact.maxX), height: line))
        if row.isFirst { context.fill(CGRect(x: 0, y: top, width: pixel(exact.maxX), height: line)) }
        for cell in cells {
            context.saveGState()
            // A text view clipped its text to its bounds: an inline code box at an edge too.
            context.clip(to: cell.frame)
            defer { context.restoreGState() }
            let paths = MarkdownDecoration.highlights(cell.highlighted, emphasized: cell.emphasized, in: cell.geometry)
            if let plain = paths.plain {
                MarkdownAnnotationMark.highlight.setFill()
                plain.fill()
            }
            if let emphasized = paths.emphasized {
                MarkdownDecoration.emphasis.setFill()
                emphasized.fill()
            }
            cell.geometry.draw()
        }
    }
}

/// A table's cells as one text, which the system selects as it does a text view's.
/// A selection stays within the cell it begins in.
final class MarkdownTableCanvasView: MarkdownTextInput, MarkdownJumpTarget, MarkdownTextSource,
    UIGestureRecognizerDelegate, UIContextMenuInteractionDelegate
{
    struct Row: Equatable {
        /// On the pixel grid.
        var frame: CGRect
        /// Where the layout puts the row, before it is put on the pixel grid.
        var exact: CGRect
        /// Each column's trailing edge, before it is put on the pixel grid.
        var edges: [CGFloat]
        var fill: UIColor?
        var isFirst: Bool
    }

    struct Cell {
        var content: SelectableTextBlock.Coordinator.Content
        var whole: MarkdownText?
        var label: String?
        var frame: CGRect
        var row: Int
        var column: Int

        func isSame(as other: Cell) -> Bool {
            frame == other.frame && row == other.row && column == other.column && label == other.label
                && whole?.string == other.whole?.string && content.isSame(as: other.content)
        }

        /// The same cell's text, whatever its frame, badges or metrics: its host is kept.
        func isSameText(as other: Cell) -> Bool {
            row == other.row && column == other.column && content.text.isSame(as: other.content.text)
                && whole?.string == other.whole?.string
        }
    }

    var messageID = ""
    var open: (URL) -> Void = { _ in }

    private(set) var cells: [MarkdownTableCellText] = [] {
        didSet {
            cellOfBlock = Dictionary(
                cells.compactMap { cell in cell.text.blockIndex.map { (Int($0), cell) } }, uniquingKeysWith: { first, _ in first })
        }
    }
    private var cellOfBlock: [Int: MarkdownTableCellText] = [:]
    private var shownCells: [Cell] = []
    private var rows: [Row] = []
    private var rowViews: [MarkdownTableRowView] = []
    private var badgeLabels: [UILabel] = []
    private var emphasizedNumbers: Set<Int> = []

    override init(frame: CGRect) {
        super.init(frame: frame)
        addInteraction(UIContextMenuInteraction(delegate: self))
        let press = UILongPressGestureRecognizer(target: self, action: #selector(pressed(_:)))
        press.delegate = self
        addGestureRecognizer(press)
        let tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
        tap.delegate = self
        addGestureRecognizer(tap)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    /// Lays the cells out again only when what they draw changed.
    func update(rows: [Row], cells: [Cell], line: CGFloat) {
        let same = rows == self.rows && cells.count == shownCells.count
            && zip(cells, shownCells).allSatisfy { $0.isSame(as: $1) }
        guard !same else { return }
        // The selection's cell and where in it, to keep it if that cell's text stays.
        let selected: (cell: MarkdownTableCellText, local: NSRange)? = selection.length > 0 && !self.cells.isEmpty
            ? { let cell = self.cells[textIndex(of: selection.location)]
                return (cell, NSRange(location: selection.location - cell.start, length: selection.length)) }()
            : nil
        var kept: [Int: (MarkdownTableCellText, Cell)] = [:]
        for (index, old) in shownCells.enumerated() where index < self.cells.count {
            kept[old.row << 16 | old.column] = (self.cells[index], old)
        }
        self.rows = rows
        shownCells = cells
        var start = 0
        self.cells = cells.map { cell in
            defer { start += cell.content.attributed.length + 1 }
            if let (text, old) = kept[cell.row << 16 | cell.column], old.isSameText(as: cell) {
                text.refresh(cell, start: start)
                return text
            }
            return MarkdownTableCellText(cell, start: start, canvas: self)
        }
        // A selection in a cell whose text stays is kept, as each cell's text view kept its
        // own; any other is of text that is gone.
        var stays = NSRange(location: 0, length: 0)
        if let selected, self.cells.contains(where: { $0 === selected.cell }),
           NSMaxRange(selected.local) <= selected.cell.length {
            stays = NSRange(location: selected.cell.start + selected.local.location, length: selected.local.length)
        }
        take(self.cells, document: self.cells.map(\.string).joined(separator: "\n"), selection: stays)
        while rowViews.count < rows.count {
            let view = MarkdownTableRowView()
            insertSubview(view, at: rowViews.count)
            rowViews.append(view)
        }
        while rowViews.count > rows.count { rowViews.removeLast().removeFromSuperview() }
        for (index, view) in rowViews.enumerated() {
            view.frame = rows[index].frame
            view.row = rows[index]
            // A layer's color, composited as SwiftUI's fills are.
            view.backgroundColor = rows[index].fill ?? .clear
            view.line = line
            view.scale = 1 / line
            view.cells = self.cells.filter { $0.row == index }
            view.setNeedsDisplay()
        }
        setNeedsLayout()
    }

    /// The annotated passages drawn in each cell.
    func mark(_ marks: [MarkdownAnnotationMark], emphasized: Set<Int>) {
        var changedRows: Set<Int> = []
        for cell in cells {
            let drawn = MarkdownAnnotationMark.drawn(
                marks, messageID: messageID, blockIndex: cell.text.blockIndex, in: (cell.whole ?? cell.text).string)
            let whole = NSRange(location: 0, length: cell.length)
            func shown(_ marks: [MarkdownAnnotationMark]) -> [NSRange] {
                marks.map { NSIntersectionRange($0.range, whole) }.filter { $0.length > 0 }
            }
            let highlighted = shown(drawn)
            let emphasizedRanges = shown(drawn.filter { emphasized.contains($0.number) })
            if highlighted != cell.highlighted || emphasizedRanges != cell.emphasized {
                cell.highlighted = highlighted
                cell.emphasized = emphasizedRanges
                changedRows.insert(cell.row)
            }
        }
        for row in changedRows where rowViews.indices.contains(row) { rowViews[row].setNeedsDisplay() }
        if emphasized != emphasizedNumbers {
            emphasizedNumbers = emphasized
            setNeedsLayout()
        }
    }

    /// The blocks its cells draw.
    var blockIndices: [Int] { cells.compactMap { $0.text.blockIndex.map(Int.init) } }

    var sourceMessageID: String? { isSelectedByTranscript ? messageID : nil }

    func geometry(ofBlock index: Int) -> (MarkdownTextGeometry, CGRect)? {
        cellOfBlock[index].map { ($0.geometry, $0.frame) }
    }

    func hasLink(at point: CGPoint) -> Bool { link(at: point) != nil }

    /// A passage of a cell to bring into view at the next layout in a window.
    private var revealing: (jump: MarkdownJump, range: NSRange, claim: () -> Bool)?

    private func cell(drawing jump: MarkdownJump) -> MarkdownTableCellText? {
        guard jump.messageID == messageID else { return nil }
        return cells.first { $0.text.blockIndex.map(Int.init) == jump.blockIndex }
    }

    func accept(_ jump: MarkdownJump, claim: @escaping () -> Bool) -> Bool {
        guard let cell = cell(drawing: jump) else { return false }
        if cell.whole != nil, NSMaxRange(jump.range) > cell.length {
            // Past what the transcript draws of the cell: its Show all sheet has it.
            if claim() { MarkdownShowAllRequest.shared.jump = jump }
        } else {
            revealing = (jump, NSIntersectionRange(jump.range, NSRange(location: 0, length: cell.length)), claim)
            setNeedsLayout()
        }
        return true
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        MarkdownDecoration.layoutBadges(
            cells.flatMap { cell in cell.badges.map { ($0, cell.geometry) } },
            emphasized: emphasizedNumbers, labels: &badgeLabels, in: self)
        if let pending = revealing, window != nil, bounds.width > 0 {
            revealing = nil
            // Drawn since for another table, as a reused cell is: not this one's to reveal.
            if let cell = cell(drawing: pending.jump), NSMaxRange(pending.range) <= cell.length {
                if pending.claim() { MarkdownDecoration.reveal(cell.geometry.rect(of: pending.range), of: self) }
            }
        }
    }

    /// How many views draw the rows, for tests.
    var rowViewCount: Int { rowViews.count }
    /// The views that draw the rows, for tests.
    var rowViewsForTesting: [MarkdownTableRowView] { rowViews }
    /// Where each badge is drawn, for tests.
    var badgeFrames: [CGRect] { badgeLabels.filter { !$0.isHidden }.map(\.frame) }

    // MARK: - Notes and links

    func noteActions(for cell: MarkdownTableCellText) -> [UIAccessibilityCustomAction] {
        guard let notes, let selection = MarkdownSelection.whole(cell.whole ?? cell.text, messageID: messageID)
        else { return [] }
        return [UIAccessibilityCustomAction(name: "Add note") { _ in
            notes(.add(selection))
            return true
        }]
    }

    func follow(_ url: URL, in cell: MarkdownTableCellText) {
        if cell.text.spans.contains(where: { $0.target == .link(url) }) { open(url) }
    }

    private func link(at point: CGPoint) -> (URL, MarkdownTableCellText)? {
        guard let cell = cell(at: point), cell.frame.insetBy(dx: -2, dy: -2).contains(point),
              let url = cell.geometry.link(at: point) else { return nil }
        return (url, cell)
    }

    @objc private func tapped(_ tap: UITapGestureRecognizer) {
        if let (url, cell) = link(at: tap.location(in: self)) { follow(url, in: cell) }
    }

    func contextMenuInteraction(
        _ interaction: UIContextMenuInteraction, configurationForMenuAtLocation location: CGPoint
    ) -> UIContextMenuConfiguration? {
        guard let (url, cell) = link(at: location) else { return nil }
        return MarkdownLinkMenu.configuration(for: url, in: self) { [weak self] in self?.follow(url, in: cell) }
    }

    // MARK: - Selection

    /// A selection stays within the cell it begins in.
    override var staysInOneText: Bool { true }

    override func passage(_ range: NSRange) -> MarkdownSelection? {
        guard !cells.isEmpty else { return nil }
        let cell = cells[textIndex(of: range.location)]
        guard let blockIndex = cell.text.blockIndex else { return nil }
        let local = NSRange(location: range.location - cell.start, length: range.length)
        return MarkdownSelection(
            messageID: messageID, blockIndex: blockIndex, range: local,
            text: (cell.string as NSString).substring(with: local))
    }

    override func interactionShouldBegin(_ interaction: UITextInteraction, at point: CGPoint) -> Bool {
        link(at: point) == nil
    }

    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        let point = gestureRecognizer.location(in: self)
        if gestureRecognizer is UITapGestureRecognizer, gestureRecognizer.view === self,
           gestureRecognizer.delegate === self {
            return link(at: point) != nil
        }
        if gestureRecognizer is UILongPressGestureRecognizer, gestureRecognizer.delegate === self {
            return !isSelectedByTranscript && link(at: point) == nil
        }
        return super.gestureRecognizerShouldBegin(gestureRecognizer)
    }

    /// With the text interaction's own gestures, which are on this view; never with a
    /// scroll view's, so a drag that scrolls selects nothing.
    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer
    ) -> Bool { other.view === self }

    @objc private func pressed(_ press: UILongPressGestureRecognizer) {
        self.press(press.state, at: press.location(in: self))
    }

    /// The transcript selects in the cells with the rest of their message: the canvas
    /// itself does not.
    var isSelectedByTranscript = false {
        didSet {
            guard isSelectedByTranscript != oldValue else { return }
            if isSelectedByTranscript {
                removeInteraction(textInteraction)
            } else {
                addInteraction(textInteraction)
            }
        }
    }

    // MARK: - Geometry

    /// The cell nearest `point`.
    private func cell(at point: CGPoint) -> MarkdownTableCellText? { text(at: point) as? MarkdownTableCellText }

    // MARK: - Accessibility

    override var isAccessibilityElement: Bool {
        get { false }
        set {}
    }

    override var accessibilityElements: [Any]? {
        get { cells.flatMap(\.spokenElements) }
        set {}
    }
}
