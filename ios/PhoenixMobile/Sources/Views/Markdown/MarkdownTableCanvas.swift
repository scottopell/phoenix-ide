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

    func makeUIView(context: Context) -> MarkdownTableCanvasView { MarkdownTableCanvasView() }

    func updateUIView(_ view: MarkdownTableCanvasView, context: Context) {
        view.messageID = messageID
        view.notes = notes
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
final class MarkdownTableCellText: MarkdownSpokenHost {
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
final class MarkdownTableCanvasView: UIView, MarkdownJumpTarget, UITextInput, UITextInteractionDelegate,
    UIGestureRecognizerDelegate, UIEditMenuInteractionDelegate, UIContextMenuInteractionDelegate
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
    var notes: ((MarkdownNoteRequest) -> Void)?
    var open: (URL) -> Void = { _ in }

    private(set) var cells: [MarkdownTableCellText] = []
    private var shownCells: [Cell] = []
    private var rows: [Row] = []
    private var rowViews: [MarkdownTableRowView] = []
    private var badgeLabels: [UILabel] = []
    private var emphasizedNumbers: Set<Int> = []
    private var document = "" as NSString
    private var selection = NSRange(location: 0, length: 0)

    private lazy var editMenu = UIEditMenuInteraction(delegate: self)
    private let textInteraction = UITextInteraction(for: .nonEditable)

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        textInteraction.textInput = self
        textInteraction.delegate = self
        addInteraction(textInteraction)
        addInteraction(editMenu)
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
            ? { let cell = self.cells[cellIndex(of: selection.location)]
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
        document = self.cells.map(\.string).joined(separator: "\n") as NSString
        // A selection in a cell whose text stays is kept, as each cell's text view kept its
        // own; any other is of text that is gone.
        inputDelegate?.selectionWillChange(self)
        if let selected, self.cells.contains(where: { $0 === selected.cell }),
           NSMaxRange(selected.local) <= selected.cell.length {
            selection = NSRange(location: selected.cell.start + selected.local.location, length: selected.local.length)
        } else {
            selection = NSRange(location: 0, length: 0)
        }
        inputDelegate?.selectionDidChange(self)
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
        // No preview: a preview would load the page without being asked to.
        return UIContextMenuConfiguration(identifier: nil, previewProvider: nil) { [weak self] _ in
            MarkdownLinkMenu.menu(for: url, open: { self?.follow(url, in: cell) }, share: { self?.share(url) })
        }
    }

    private func share(_ url: URL) {
        guard let controller = window?.rootViewController else { return }
        let sheet = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        sheet.popoverPresentationController?.sourceView = self
        (controller.presentedViewController ?? controller).present(sheet, animated: true)
    }

    // MARK: - Selection

    func interactionShouldBegin(_ interaction: UITextInteraction, at point: CGPoint) -> Bool {
        link(at: point) == nil
    }

    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        let point = gestureRecognizer.location(in: self)
        if gestureRecognizer is UITapGestureRecognizer, gestureRecognizer.view === self,
           gestureRecognizer.delegate === self {
            return link(at: point) != nil
        }
        if gestureRecognizer is UILongPressGestureRecognizer, gestureRecognizer.delegate === self {
            return link(at: point) == nil
        }
        return super.gestureRecognizerShouldBegin(gestureRecognizer)
    }

    /// With the text interaction's own gestures, which are on this view; never with a
    /// scroll view's, so a drag that scrolls selects nothing.
    func gestureRecognizer(
        _ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer
    ) -> Bool { other.view === self }

    /// The word pressed, while a press selects by word.
    private var pressWord: NSRange?
    private var extending = false

    /// A press selects the word under it, and as it moves, from that word to the one
    /// under the finger, as a text view's does. The interaction places a caret meanwhile,
    /// which is not the selection.
    @objc private func pressed(_ press: UILongPressGestureRecognizer) {
        let point = press.location(in: self)
        switch press.state {
        case .began:
            pressWord = word(at: point)
            extend(to: point)
        case .changed:
            extend(to: point)
        case .ended:
            extend(to: point)
            pressWord = nil
            if !isFirstResponder { _ = becomeFirstResponder() }
            showMenu()
        default:
            pressWord = nil
        }
    }

    private func extend(to point: CGPoint) {
        guard let first = pressWord, let current = word(at: point) else { return }
        let lower = min(first.location, current.location)
        let upper = max(NSMaxRange(first), NSMaxRange(current))
        extending = true
        let previous = selection
        inputDelegate?.selectionWillChange(self)
        selection = clamp(NSRange(location: lower, length: upper - lower), to: cellIndex(of: first.location))
        inputDelegate?.selectionDidChange(self)
        extending = false
        reportSelection(was: previous)
    }

    /// The note dock follows the reader's selection in a cell, as it does a text block's
    /// (REQ-IOS-025), and hears when it goes away. Not with VoiceOver.
    private func reportSelection(was previous: NSRange) {
        guard let notes, !UIAccessibility.isVoiceOverRunning, !cells.isEmpty, selection != previous else { return }
        let current = selection.length > 0 ? selection : previous
        let cell = cells[cellIndex(of: current.location)]
        guard let blockIndex = cell.text.blockIndex else { return }
        if selection.length > 0 {
            let local = NSRange(location: selection.location - cell.start, length: selection.length)
            let text = (cell.string as NSString).substring(with: local)
            guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
            notes(.follow(MarkdownSelection(messageID: messageID, blockIndex: blockIndex, range: local, text: text)))
        } else if previous.length > 0 {
            notes(.cleared(messageID: messageID, blockIndex: blockIndex))
        }
    }

    private func word(at point: CGPoint) -> NSRange? {
        guard let position = closestPosition(to: point),
              let word = tokenizer.rangeEnclosingPosition(position, with: .word, inDirection: .storage(.forward))
                ?? tokenizer.rangeEnclosingPosition(position, with: .word, inDirection: .storage(.backward)),
              let range = (word as? MarkdownTableTextRange)?.range
        else { return nil }
        return range
    }

    private func showMenu() {
        guard selection.length > 0 else { return }
        let target = selectionBounds
        editMenu.presentEditMenu(with: UIEditMenuConfiguration(
            identifier: nil, sourcePoint: CGPoint(x: target.midX, y: target.minY)))
    }

    private var selectionBounds: CGRect {
        rects(selection).reduce(CGRect.null) { $0.union($1) }
    }

    func editMenuInteraction(
        _ interaction: UIEditMenuInteraction, menuFor configuration: UIEditMenuConfiguration,
        suggestedActions: [UIMenuElement]
    ) -> UIMenu? {
        editMenu(for: MarkdownTableTextRange(selection), suggestedActions: suggestedActions)
    }

    func editMenuInteraction(
        _ interaction: UIEditMenuInteraction, targetRectFor configuration: UIEditMenuConfiguration
    ) -> CGRect { selectionBounds }

    func editMenu(for textRange: UITextRange, suggestedActions: [UIMenuElement]) -> UIMenu? {
        guard let range = (textRange as? MarkdownTableTextRange)?.range, range.length > 0, !cells.isEmpty
        else { return nil }
        let cell = cells[cellIndex(of: range.location)]
        let local = NSRange(location: range.location - cell.start, length: range.length)
        let text = (cell.string as NSString).substring(with: local)
        guard let notes, let blockIndex = cell.text.blockIndex,
              !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return UIMenu(children: suggestedActions) }
        let selection = MarkdownSelection(messageID: messageID, blockIndex: blockIndex, range: local, text: text)
        let item = UIAction(title: "Add note", image: UIImage(systemName: "text.bubble")) { [weak self] _ in
            notes(.add(selection))
            // The passage is now drawn as noted; the selection would hide that.
            self?.selectedTextRange = nil
        }
        return UIMenu(children: [item] + suggestedActions)
    }

    override var canBecomeFirstResponder: Bool { true }

    override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned, selection.length > 0 { selectedTextRange = nil }
        return resigned
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(copy(_:)) { return selection.length > 0 }
        if action == #selector(paste(_:)) || action == #selector(cut(_:)) || action == #selector(delete(_:))
            || action == #selector(selectAll(_:)) { return false }
        return super.canPerformAction(action, withSender: sender)
    }

    override func copy(_ sender: Any?) {
        guard selection.length > 0 else { return }
        Clipboard.pasteboard.string = document.substring(with: selection)
    }

    /// The selected text, for tests.
    var selectedText: String { document.substring(with: selection) }

    // MARK: - Geometry

    /// The cell nearest `point`.
    private func cell(at point: CGPoint) -> MarkdownTableCellText? {
        cells.min { distance(point, $0.frame) < distance(point, $1.frame) }
    }

    private func distance(_ point: CGPoint, _ rect: CGRect) -> CGFloat {
        let dx = max(rect.minX - point.x, 0, point.x - rect.maxX)
        let dy = max(rect.minY - point.y, 0, point.y - rect.maxY)
        return dx * dx + dy * dy
    }

    private func cellIndex(of offset: Int) -> Int {
        cells.lastIndex { $0.start <= offset } ?? 0
    }

    /// `range` within one cell, and in whole composed characters.
    private func clamp(_ range: NSRange, to index: Int) -> NSRange {
        let cell = cells[index]
        let lower = min(max(range.location, cell.start), cell.start + cell.length)
        let upper = min(max(NSMaxRange(range), lower), cell.start + cell.length)
        let local = cell.geometry.composed(NSRange(location: lower - cell.start, length: upper - lower))
        return NSRange(location: local.location + cell.start, length: local.length)
    }

    private func rects(_ range: NSRange) -> [CGRect] {
        guard !cells.isEmpty else { return [] }
        let cell = cells[cellIndex(of: range.location)]
        return cell.geometry.lineRects(of: NSRange(location: range.location - cell.start, length: range.length))
    }

    // MARK: - UITextInput

    var inputDelegate: UITextInputDelegate?
    lazy var tokenizer: UITextInputTokenizer = UITextInputStringTokenizer(textInput: self)
    var markedTextStyle: [NSAttributedString.Key: Any]?
    var markedTextRange: UITextRange? { nil }
    var hasText: Bool { document.length > 0 }
    var textInputView: UIView { self }

    var selectedTextRange: UITextRange? {
        get { MarkdownTableTextRange(selection) }
        set {
            if pressWord != nil, !extending { return }
            let previous = selection
            inputDelegate?.selectionWillChange(self)
            if let range = (newValue as? MarkdownTableTextRange)?.range, !cells.isEmpty {
                // A handle drag keeps one end of the selection where it was, and stays in its
                // cell; any other range is a new selection, in the cell it begins in.
                let dragsAHandle = selection.length > 0
                    && (range.location == selection.location || NSMaxRange(range) == NSMaxRange(selection))
                let anchor = dragsAHandle ? cellIndex(of: selection.location) : cellIndex(of: range.location)
                selection = clamp(range, to: anchor)
            } else {
                selection = NSRange(location: min(selection.location, document.length), length: 0)
            }
            inputDelegate?.selectionDidChange(self)
            if !extending { reportSelection(was: previous) }
        }
    }

    func text(in range: UITextRange) -> String? {
        guard let range = (range as? MarkdownTableTextRange)?.range else { return nil }
        return document.substring(with: NSIntersectionRange(range, NSRange(location: 0, length: document.length)))
    }

    func replace(_ range: UITextRange, withText text: String) {}
    func setMarkedText(_ markedText: String?, selectedRange: NSRange) {}
    func unmarkText() {}
    func insertText(_ text: String) {}
    func deleteBackward() {}

    var beginningOfDocument: UITextPosition { MarkdownTableTextPosition(0) }
    var endOfDocument: UITextPosition { MarkdownTableTextPosition(document.length) }

    func textRange(from fromPosition: UITextPosition, to toPosition: UITextPosition) -> UITextRange? {
        guard let a = (fromPosition as? MarkdownTableTextPosition)?.offset,
              let b = (toPosition as? MarkdownTableTextPosition)?.offset else { return nil }
        return MarkdownTableTextRange(NSRange(location: min(a, b), length: abs(b - a)))
    }

    func position(from position: UITextPosition, offset: Int) -> UITextPosition? {
        guard let base = (position as? MarkdownTableTextPosition)?.offset else { return nil }
        let target = base + offset
        return (0...document.length).contains(target) ? MarkdownTableTextPosition(target) : nil
    }

    /// Left is backward in a cell whose paragraph runs left to right and forward in one
    /// that runs right to left. The cell's base direction decides, not the character at the
    /// position, so repeated presses move one way through mixed-direction text. A move
    /// stops at the cell's edges, as a selection stays in the cell it begins in.
    func position(from position: UITextPosition, in direction: UITextLayoutDirection, offset: Int) -> UITextPosition? {
        guard direction == .left || direction == .right else { return nil }
        guard let at = (position as? MarkdownTableTextPosition)?.offset, !cells.isEmpty else {
            return self.position(from: position, offset: direction == .left ? -offset : offset)
        }
        let cell = cells[cellIndex(of: at)]
        let backward = (direction == .left) != cell.geometry.isBaseRightToLeft
        let target = at + (backward ? -offset : offset)
        return MarkdownTableTextPosition(min(max(target, cell.start), cell.start + cell.length))
    }

    func compare(_ position: UITextPosition, to other: UITextPosition) -> ComparisonResult {
        let a = (position as? MarkdownTableTextPosition)?.offset ?? 0
        let b = (other as? MarkdownTableTextPosition)?.offset ?? 0
        return a < b ? .orderedAscending : a > b ? .orderedDescending : .orderedSame
    }

    func offset(from: UITextPosition, to toPosition: UITextPosition) -> Int {
        ((toPosition as? MarkdownTableTextPosition)?.offset ?? 0) - ((from as? MarkdownTableTextPosition)?.offset ?? 0)
    }

    func position(within range: UITextRange, farthestIn direction: UITextLayoutDirection) -> UITextPosition? {
        direction == .left || direction == .up ? range.start : range.end
    }

    func characterRange(byExtending position: UITextPosition, in direction: UITextLayoutDirection) -> UITextRange? {
        textRange(from: position, to: direction == .left || direction == .up ? beginningOfDocument : endOfDocument)
    }

    func baseWritingDirection(for position: UITextPosition, in direction: UITextStorageDirection) -> NSWritingDirection {
        .natural
    }

    func setBaseWritingDirection(_ writingDirection: NSWritingDirection, for range: UITextRange) {}

    func firstRect(for range: UITextRange) -> CGRect {
        guard let range = (range as? MarkdownTableTextRange)?.range else { return .null }
        return rects(range).first ?? .null
    }

    func caretRect(for position: UITextPosition) -> CGRect {
        guard let offset = (position as? MarkdownTableTextPosition)?.offset, !cells.isEmpty else { return .zero }
        let cell = cells[cellIndex(of: offset)]
        return cell.geometry.caret(at: min(max(offset - cell.start, 0), cell.length))
    }

    func selectionRects(for range: UITextRange) -> [UITextSelectionRect] {
        guard let range = (range as? MarkdownTableTextRange)?.range else { return [] }
        let all = rects(range)
        return all.enumerated().map { index, rect in
            MarkdownTableSelectionRect(rect, containsStart: index == 0, containsEnd: index == all.count - 1)
        }
    }

    func closestPosition(to point: CGPoint) -> UITextPosition? {
        guard let cell = cell(at: point) else { return nil }
        return MarkdownTableTextPosition(cell.start + cell.geometry.index(nearest: point))
    }

    func closestPosition(to point: CGPoint, within range: UITextRange) -> UITextPosition? {
        guard let position = closestPosition(to: point) as? MarkdownTableTextPosition,
              let range = (range as? MarkdownTableTextRange)?.range else { return nil }
        return MarkdownTableTextPosition(min(max(position.offset, range.location), NSMaxRange(range)))
    }

    func characterRange(at point: CGPoint) -> UITextRange? {
        guard let position = closestPosition(to: point) as? MarkdownTableTextPosition else { return nil }
        return MarkdownTableTextRange(NSRange(location: position.offset, length: 0))
    }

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

final class MarkdownTableTextPosition: UITextPosition {
    let offset: Int
    init(_ offset: Int) { self.offset = offset }
}

final class MarkdownTableTextRange: UITextRange {
    let range: NSRange
    init(_ range: NSRange) { self.range = range }
    override var start: UITextPosition { MarkdownTableTextPosition(range.location) }
    override var end: UITextPosition { MarkdownTableTextPosition(NSMaxRange(range)) }
    override var isEmpty: Bool { range.length == 0 }
}

final class MarkdownTableSelectionRect: UITextSelectionRect {
    private let drawn: CGRect
    private let isStart: Bool
    private let isEnd: Bool

    init(_ rect: CGRect, containsStart: Bool, containsEnd: Bool) {
        drawn = rect
        isStart = containsStart
        isEnd = containsEnd
    }

    override var rect: CGRect { drawn }
    override var writingDirection: NSWritingDirection { .natural }
    override var containsStart: Bool { isStart }
    override var containsEnd: Bool { isEnd }
    override var isVertical: Bool { false }
}
