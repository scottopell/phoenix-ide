import SwiftUI
import UIKit

/// A view that draws text blocks of a message, which the transcript selects in.
@MainActor
protocol MarkdownTextSource: UIView {
    /// The message whose blocks it draws, when the transcript selects in them.
    var sourceMessageID: String? { get }
    var blockIndices: [Int] { get }
    /// How a block it draws is laid out, and its frame, both in this view's coordinates.
    func geometry(ofBlock index: Int) -> (MarkdownTextGeometry, CGRect)?
    /// Whether a link is drawn there, whose own gestures come first.
    func hasLink(at point: CGPoint) -> Bool
}

private struct TranscriptSelectsKey: EnvironmentKey {
    static let defaultValue = false
}

private struct IsInTranscriptKey: EnvironmentKey {
    static let defaultValue = false
}

extension EnvironmentValues {
    /// Whether a view is in a row of the transcript, which selects in its agent messages.
    var isInTranscript: Bool {
        get { self[IsInTranscriptKey.self] }
        set { self[IsInTranscriptKey.self] = newValue }
    }

    /// Whether the transcript selects in an agent message's text, across its blocks: each
    /// block's view then does not select by itself.
    var transcriptSelects: Bool {
        get { self[TranscriptSelectsKey.self] }
        set { self[TranscriptSelectsKey.self] = newValue }
    }
}

/// A block of the message selected in, drawn by a text view or a table's canvas.
@MainActor
final class TranscriptSelectedText: MarkdownInputText {
    let index: Int
    let string: String
    let start: Int
    let length: Int
    fileprivate(set) weak var source: (any MarkdownTextSource)?
    /// The scroll view a wide block is drawn in, which shows part of it.
    fileprivate(set) weak var window: UIScrollView?
    private weak var input: UIView?
    /// Whether a view drew it when it was selected in: a block past what is drawn has none.
    private let hadSource: Bool

    fileprivate init(_ block: MarkdownMessageText.Block, start: Int, source: (any MarkdownTextSource)?, input: UIView) {
        index = block.index
        string = block.string
        self.start = start
        length = block.string.utf16.count
        self.source = source
        hadSource = source != nil
        self.input = input
        var ancestor = source?.superview
        while let view = ancestor, !(view is UICollectionView) {
            if let scroll = view as? UIScrollView { window = scroll }
            ancestor = view.superview
        }
    }

    private var drawn: (geometry: MarkdownTextGeometry, frame: CGRect, view: UIView)? {
        guard let source, source.window != nil, let (geometry, frame) = source.geometry(ofBlock: index)
        else { return nil }
        return (geometry, frame, source)
    }

    /// Whether what is drawn is still this text, or its start.
    var isCurrent: Bool {
        guard let source else { return !hadSource }
        guard source.window != nil, let (geometry, _) = source.geometry(ofBlock: index) else { return false }
        return (string as NSString).hasPrefix(geometry.storage.string)
    }

    /// What a wide block's scroll view shows, in the input's coordinates.
    private var shown: CGRect? {
        guard let window, let input else { return nil }
        return window.convert(window.bounds, to: input)
    }

    var drawnFrame: CGRect? {
        guard let input, let (_, frame, view) = drawn else { return nil }
        let rect = view.convert(frame, to: input)
        guard let shown else { return rect }
        return rect.intersects(shown) ? rect.intersection(shown) : nil
    }

    var isBaseRightToLeft: Bool { MarkdownTextCache.writingDirection(string) == .rightToLeft }

    func lineRects(of range: NSRange) -> [CGRect] {
        guard let input, let (geometry, _, view) = drawn else { return [] }
        let shown = shown
        return geometry.lineRects(of: range).compactMap { rect in
            let rect = view.convert(rect, to: input)
            guard let shown else { return rect }
            return rect.intersects(shown) ? rect.intersection(shown) : nil
        }
    }

    func caret(at index: Int) -> CGRect {
        guard let input, let (geometry, _, view) = drawn else { return .zero }
        var caret = view.convert(geometry.caret(at: index), to: input)
        // At the edge of what is shown of a wide block, where its end is scrolled away.
        if let shown { caret.origin.x = min(max(caret.minX, shown.minX), shown.maxX - caret.width) }
        return caret
    }

    func index(nearest point: CGPoint) -> Int {
        guard let input, let (geometry, _, view) = drawn else { return 0 }
        return geometry.index(nearest: input.convert(point, to: view))
    }
}

/// A selection in an agent message, over the views that draw its text blocks and across
/// them (REQ-IOS-010, REQ-IOS-025). It is there only while something is selected, and
/// takes no touch but those on its handles.
final class TranscriptSelectionView: MarkdownTextInput {
    let messageID: String
    private let message: MarkdownMessageText
    private let blocks: [MarkdownMessageText.Block]
    private let shown: Set<Int>
    /// The selection went away.
    var ended: () -> Void = {}
    private var observations: [NSKeyValueObservation] = []
    private lazy var display = UITextSelectionDisplayInteraction(textInput: self, delegate: self)
    private lazy var handlePress = UILongPressGestureRecognizer(target: self, action: #selector(handleMoved(_:)))
    /// A touch that selects moved to a point, in this view, or with nil, ended.
    var touchMoved: (CGPoint?) -> Void = { _ in }

    fileprivate init(
        messageID: String, message: MarkdownMessageText, blocks: [MarkdownMessageText.Block],
        sources: [Int: any MarkdownTextSource], frame: CGRect
    ) {
        self.messageID = messageID
        self.message = message
        self.blocks = blocks
        shown = Set(blocks.map(\.index))
        super.init(frame: frame)
        // The text interaction gives the menu its items, such as Look Up. It shows only a
        // selection that its own gestures made, and these are the transcript's.
        addInteraction(display)
        display.isActivated = true
        handlePress.minimumPressDuration = 0
        addGestureRecognizer(handlePress)
        autoresizingMask = [.flexibleWidth, .flexibleHeight]
        // The blocks under it speak for themselves.
        accessibilityElementsHidden = true
        var document = ""
        var length = 0
        var texts: [TranscriptSelectedText] = []
        for (position, block) in blocks.enumerated() {
            if position > 0 {
                let separator = MarkdownMessageText.separator(blocks[position - 1], block)
                document += separator
                length += separator.utf16.count
            }
            texts.append(TranscriptSelectedText(block, start: length, source: sources[block.index], input: self))
            document += block.string
            length += block.string.utf16.count
        }
        take(texts, document: document, selection: NSRange(location: 0, length: 0))
        // A wide block's own scrolling moves what is selected in it.
        observations = Set(texts.compactMap(\.window)).map { scroll in
            scroll.observe(\.contentOffset) { [weak self] _, _ in
                MainActor.assumeIsolated { _ = self?.follow() }
            }
        }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    private var drawnAt: [CGRect] = []

    /// Keeps the selection where its text is drawn. False when that text is no longer drawn.
    @discardableResult
    func follow() -> Bool {
        let covered = parts(selection)
        guard covered.allSatisfy({ ($0.text as? TranscriptSelectedText)?.isCurrent ?? false }) else { return false }
        let rects = rects(selection)
        if rects != drawnAt {
            drawnAt = rects
            display.setNeedsSelectionUpdate()
        }
        return true
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        follow()
    }

    override func selectionChanged() {
        drawnAt = rects(selection)
        display.setNeedsSelectionUpdate()
        guard selection.length == 0, !isPressing else { return }
        // Not while the system is telling this view of the change.
        DispatchQueue.main.async { [weak self] in
            guard let self, selection.length == 0 else { return }
            ended()
        }
    }

    // MARK: - What it covers

    /// The place in the message of an offset in the document; between two blocks, the end
    /// of the one before, or for a selection's start, the beginning of the one after.
    private func point(_ offset: Int, isStart: Bool) -> MarkdownPoint {
        let at = textIndex(of: offset)
        let local = offset - texts[at].start
        if isStart, local > texts[at].length, at + 1 < texts.count {
            return MarkdownPoint(block: blocks[at + 1].index, offset: 0)
        }
        return MarkdownPoint(block: blocks[at].index, offset: min(local, texts[at].length))
    }

    override func passage(_ range: NSRange) -> MarkdownSelection? {
        guard range.length > 0, !texts.isEmpty else { return nil }
        return message.passage(
            from: point(range.location, isStart: true), to: point(NSMaxRange(range), isStart: false),
            shown: { [shown] in shown.contains($0.index) }
        ).map { MarkdownSelection(messageID: messageID, start: $0.start, end: $0.end, text: $0.text) }
    }

    override func copied(_ range: NSRange) -> String { passage(range)?.text ?? "" }

    func select(_ range: NSRange) {
        selectedTextRange = MarkdownTextRange(range)
        if !isFirstResponder { _ = becomeFirstResponder() }
        showMenu()
    }

    func selectWord(at point: CGPoint) {
        if let word = word(at: point) { select(word) }
    }

    func selectBlock(at point: CGPoint) {
        if let text = text(at: point) { select(NSRange(location: text.start, length: text.length)) }
    }

    /// All of the message's text that can be selected with what is.
    override func selectAll(_ sender: Any?) {
        select(NSRange(location: 0, length: document.length))
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        action == #selector(selectAll(_:))
            ? selection.length < document.length : super.canPerformAction(action, withSender: sender)
    }

    // MARK: - Touches

    private static let handleReach: CGFloat = 24

    /// Whether a touch at `point` is on a handle.
    func isOnHandle(_ point: CGPoint) -> Bool {
        guard selection.length > 0 else { return false }
        return handles.contains {
            $0.caret.insetBy(dx: -Self.handleReach, dy: -Self.handleReach).contains(point)
        }
    }

    /// The selection's ends where the system draws their handles: an end that is not in
    /// sight has its handle at the edge of what is, and with nothing in sight there are none.
    private var handles: [(offset: Int, caret: CGRect)] {
        let rects = rects(selection)
        guard let first = rects.first, let last = rects.last else { return [] }
        func caret(_ offset: Int, by rect: CGRect, x: CGFloat) -> CGRect {
            let caret = caretRect(for: MarkdownTextPosition(offset))
            return caret.height > 0 && rect.insetBy(dx: -4, dy: -4).intersects(caret)
                ? caret : CGRect(x: x, y: rect.minY, width: 2, height: rect.height)
        }
        let start = selection.location, end = NSMaxRange(selection)
        return [(start, caret(start, by: first, x: first.minX)), (end, caret(end, by: last, x: last.maxX))]
    }

    func isOnSelection(_ point: CGPoint) -> Bool { rects(selection).contains { $0.contains(point) } }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool { isOnHandle(point) }

    /// The end of the selection that a handle's drag leaves in place, and from the finger
    /// to the end it moves.
    private var dragged: (fixed: Int, reach: CGPoint, last: CGPoint)?
    private var loupe: UITextLoupeSession?

    @objc private func handleMoved(_ press: UILongPressGestureRecognizer) {
        let point = press.location(in: self)
        switch press.state {
        case .began:
            beginDrag(at: point)
            touchMoved(point)
        case .changed:
            drag(to: point)
            touchMoved(point)
        case .ended:
            endDrag(at: point)
        default:
            endDrag()
        }
    }

    func beginDrag(at point: CGPoint) {
        let handles = handles
        guard handles.count == 2 else { return }
        hideMenu()
        func distance(_ caret: CGRect) -> CGFloat { hypot(caret.midX - point.x, caret.midY - point.y) }
        let movesStart = distance(handles[0].caret) < distance(handles[1].caret)
        let caret = handles[movesStart ? 0 : 1].caret
        dragged = (handles[movesStart ? 1 : 0].offset, CGPoint(x: caret.midX - point.x, y: caret.midY - point.y), point)
        loupe = UITextLoupeSession.begin(at: point, fromSelectionWidgetView: nil, in: self)
    }

    /// Moves the dragged end to the character nearest the finger; past the other end, the
    /// two change places. At least one character stays selected.
    func drag(to point: CGPoint) {
        dragged?.last = point
        guard let dragged else { return }
        let target = CGPoint(x: point.x + dragged.reach.x, y: point.y + dragged.reach.y)
        guard let to = (closestPosition(to: target) as? MarkdownTextPosition)?.offset else { return }
        if to != dragged.fixed {
            selectedTextRange = MarkdownTextRange(
                NSRange(location: min(to, dragged.fixed), length: abs(to - dragged.fixed)))
        }
        loupe?.move(to: target, withCaretRect: caretRect(for: MarkdownTextPosition(to)), trackingCaret: true)
    }

    func endDrag(at finalPoint: CGPoint? = nil) {
        // UIKit can deliver the last movement together with finger-up.
        if let finalPoint, let dragged, dragged.last != finalPoint { drag(to: finalPoint) }
        dragged = nil
        loupe?.invalidate()
        loupe = nil
        touchMoved(nil)
        showMenu()
    }

    /// The scroll view of the wide block under a point.
    func wideBlock(at point: CGPoint) -> UIScrollView? {
        (text(at: point) as? TranscriptSelectedText)?.window
    }

    /// The selection reaches for where the finger is, after the text under it scrolled.
    func reach(for point: CGPoint) {
        if dragged != nil { drag(to: point) } else if isPressing { press(.changed, at: point) }
    }
}

extension TranscriptSelectionView: UITextSelectionDisplayInteractionDelegate {}

/// Scrolls the transcript, or a wide block in it, while a selecting finger is at its edge.
@MainActor
private final class TranscriptEdgeScroll {
    private static let edge: CGFloat = 56
    private static let travel: CGFloat = 12
    /// Points a second at the edge itself.
    private static let speed: CGFloat = 700

    private let collectionView: UICollectionView
    private let view: TranscriptSelectionView
    private let reader: TranscriptSelection.Reader
    /// Where the finger is, in the window, which does not scroll.
    private var finger: CGPoint
    private let start: CGPoint
    private var link: CADisplayLink?
    private var last: CFTimeInterval = 0
    private var moves = false

    init(_ collectionView: UICollectionView, _ view: TranscriptSelectionView, _ reader: TranscriptSelection.Reader, finger: CGPoint) {
        (self.collectionView, self.view, self.reader, self.finger) = (collectionView, view, reader, finger)
        start = finger
    }

    func move(to finger: CGPoint) {
        self.finger = finger
        guard link == nil else { return }
        let link = CADisplayLink(target: self, selector: #selector(step(_:)))
        link.add(to: .main, forMode: .common)
        self.link = link
    }

    func stop() {
        link?.invalidate()
        link = nil
        if moves { reader.stopped() }
        moves = false
    }

    /// How far past the edge's beginning, from -1 to 1, and once past it, not too little
    /// to see. Only for a finger that moved towards that edge: one that presses near it
    /// selects what is there, also when the note dock comes up and brings the edge to it.
    private static func pull(_ at: CGFloat, from start: CGFloat, _ low: CGFloat, _ high: CGFloat) -> CGFloat {
        if at < low + edge, start - at > travel { return min(max((at - low - edge) / edge, -1), -0.2) }
        if at > high - edge, at - start > travel { return max(min((at - high + edge) / edge, 1), 0.2) }
        return 0
    }

    @objc private func step(_ link: CADisplayLink) {
        defer { last = link.timestamp }
        guard view.window != nil else { return stop() }
        let time = last == 0 ? 0 : min(link.timestamp - last, 0.05)
        let shown = collectionView.convert(
            collectionView.bounds.inset(by: collectionView.adjustedContentInset), to: nil)
        let down = Self.pull(finger.y, from: start.y, shown.minY, shown.maxY) * Self.speed * time
        var scrolled = false
        if down != 0 {
            let low = -collectionView.adjustedContentInset.top
            let high = max(low, collectionView.contentSize.height + collectionView.adjustedContentInset.bottom
                - collectionView.bounds.height)
            let target = min(max(collectionView.contentOffset.y + down, low), high)
            if target != collectionView.contentOffset.y {
                if !moves {
                    moves = true
                    reader.began()
                }
                collectionView.contentOffset.y = target
                scrolled = true
            }
        }
        if let wide = view.wideBlock(at: view.convert(finger, from: nil)) {
            let shown = wide.convert(wide.bounds, to: nil)
            let across = shown.contains(finger)
                ? Self.pull(finger.x, from: start.x, shown.minX, shown.maxX) * Self.speed * time : 0
            let target = min(max(wide.contentOffset.x + across, 0), max(0, wide.contentSize.width - wide.bounds.width))
            if across != 0, target != wide.contentOffset.x {
                wide.contentOffset.x = target
                scrolled = true
            }
        }
        if scrolled { view.reach(for: view.convert(finger, from: nil)) }
    }
}

/// Selecting in the transcript's agent messages (ADR-402): its gestures, and the one
/// selection there is.
@MainActor
final class TranscriptSelection: NSObject, UIGestureRecognizerDelegate, UIContextMenuInteractionDelegate {
    /// The content of a row's message, whether its tool calls are drawn apart from its
    /// text, and where its notes go; nil when it is not an agent message.
    struct Drawn {
        var content: JSONValue
        var hidesToolCalls: Bool
        var notes: ((MarkdownNoteRequest) -> Void)?
    }

    /// The transcript hears of an edge's scrolling as of the reader's own.
    struct Reader {
        var began: () -> Void
        var stopped: () -> Void
    }

    private weak var collectionView: UICollectionView?
    private let reader: Reader
    private var edgeScroll: TranscriptEdgeScroll?
    private let message: (TranscriptRow, String) -> Drawn?
    private(set) var current: TranscriptSelectionView?
    private lazy var press = UILongPressGestureRecognizer(target: self, action: #selector(pressed(_:)))
    private lazy var tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
    private lazy var linkTap = UITapGestureRecognizer(target: self, action: #selector(tappedLink(_:)))
    private lazy var doubleTap = UITapGestureRecognizer(target: self, action: #selector(tappedTwice(_:)))
    private lazy var tripleTap = UITapGestureRecognizer(target: self, action: #selector(tappedThrice(_:)))

    init(_ collectionView: UICollectionView, reader: Reader, message: @escaping (TranscriptRow, String) -> Drawn?) {
        self.collectionView = collectionView
        self.reader = reader
        self.message = message
        super.init()
        doubleTap.numberOfTapsRequired = 2
        tripleTap.numberOfTapsRequired = 3
        for gesture in [press, tap, linkTap, doubleTap, tripleTap] {
            gesture.delegate = self
            gesture.cancelsTouchesInView = gesture === press
            gesture.delaysTouchesEnded = false
            collectionView.addGestureRecognizer(gesture)
        }
        collectionView.addInteraction(UIContextMenuInteraction(delegate: self))
    }

    /// After a layout pass or a change of the rows: the selection stays with its text, or
    /// goes when that is gone.
    func follow() {
        if let current, current.window == nil || !current.follow() { end() }
    }

    func end() {
        guard let view = current else { return }
        touchMoved(nil, in: view)
        // First, so that what its clearing calls finds none.
        current = nil
        if view.selection.length > 0 { view.selectedTextRange = nil }
        _ = view.resignFirstResponder()
        view.removeFromSuperview()
    }

    // MARK: - Finding the text

    private func sources(in view: UIView) -> [any MarkdownTextSource] {
        if let source = view as? any MarkdownTextSource { return source.sourceMessageID == nil ? [] : [source] }
        return view.subviews.flatMap { sources(in: $0) }
    }

    /// The text drawn at a point of the transcript, with its cell.
    private func source(
        at point: CGPoint
    ) -> (source: any MarkdownTextSource, all: [any MarkdownTextSource], cell: TranscriptHostingCell)? {
        guard let collectionView,
              let path = collectionView.indexPathForItem(at: point),
              let cell = collectionView.cellForItem(at: path) as? TranscriptHostingCell
        else { return nil }
        let all = sources(in: cell.contentView)
        guard let source = all.first(where: { source in
            var shown = source.bounds
            // A wide block is drawn past what its scroll view shows.
            if let scroll = source.superview.flatMap({ Self.scroll(around: $0) }) {
                shown = shown.intersection(scroll.convert(scroll.bounds, to: source))
            }
            return shown.contains(collectionView.convert(point, to: source))
        }) else { return nil }
        return (source, all, cell)
    }

    private static func scroll(around view: UIView) -> UIScrollView? {
        var ancestor: UIView? = view
        while let view = ancestor, !(view is UICollectionView) {
            if let scroll = view as? UIScrollView { return scroll }
            ancestor = view.superview
        }
        return nil
    }

    /// Puts a selection over the message whose text is drawn at a point of the transcript.
    func begin(at point: CGPoint) -> TranscriptSelectionView? {
        end()
        guard let (source, all, cell) = source(at: point), let row = cell.row,
              let messageID = source.sourceMessageID, let drawn = message(row, messageID),
              let pressed = source.blockIndices.first
        else { return nil }
        let contents = Self.run(drawn.content, hidesToolCalls: drawn.hidesToolCalls, around: pressed)
        let text = MarkdownMessageText(contents)
        let expansion = MarkdownExpansion.shared
        let blocks = text.blocks.filter { block in
            block.disclosures.allSatisfy {
                expansion.isOpen(MarkdownExpansion.Key(messageID: messageID, number: $0.number), by: $0.isOpen)
            }
        }
        guard !blocks.isEmpty else { return nil }
        var sources: [Int: any MarkdownTextSource] = [:]
        for source in all where source.sourceMessageID == messageID {
            for index in source.blockIndices { sources[index] = source }
        }
        let view = TranscriptSelectionView(
            messageID: messageID, message: text, blocks: blocks, sources: sources, frame: cell.contentView.bounds)
        view.notes = drawn.notes
        view.ended = { [weak self, weak view] in
            if let self, let view, current === view { end() }
        }
        view.touchMoved = { [weak self, weak view] point in
            if let self, let view { touchMoved(point, in: view) }
        }
        cell.contentView.addSubview(view)
        current = view
        return view
    }

    /// The message's text blocks around `block` with no tool call drawn between them.
    static func run(_ content: JSONValue, hidesToolCalls: Bool, around block: Int) -> [MarkdownContent] {
        let contents = MarkdownMessage.contents(AgentMessageView.texts(content))
        guard let at = contents.firstIndex(where: { $0.rows.contains { $0.texts.contains { $0.blockIndex.map(Int.init) == block } } })
        else { return [] }
        let blocks = content.arrayValue ?? []
        func isDivided(_ a: MarkdownContent, _ b: MarkdownContent) -> Bool {
            guard a.ordinal + 1 < b.ordinal, b.ordinal <= blocks.count else { return false }
            return blocks[(a.ordinal + 1)..<b.ordinal].contains {
                AgentMessageView.draws($0, hidesToolCalls: hidesToolCalls)
            }
        }
        var first = at, last = at
        while first > 0, !isDivided(contents[first - 1], contents[first]) { first -= 1 }
        while last + 1 < contents.count, !isDivided(contents[last], contents[last + 1]) { last += 1 }
        return Array(contents[first...last])
    }

    // MARK: - Gestures

    func gestureRecognizerShouldBegin(_ gesture: UIGestureRecognizer) -> Bool {
        // A third tap is on the word the second selected, and so often on its handles.
        if gesture !== tripleTap, let current, current.isOnHandle(gesture.location(in: current)) { return false }
        if gesture === tap { return current != nil }
        if gesture === linkTap { return link(at: gesture.location(in: collectionView)) != nil }
        guard let (source, _, _) = source(at: gesture.location(in: collectionView)) else { return false }
        return !source.hasLink(at: gesture.location(in: source))
    }

    /// Taps go to what is tapped too, such as a link or a button. A press is no tap when
    /// it ends, and does not begin with a drag that scrolls.
    func gestureRecognizer(
        _ gesture: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer
    ) -> Bool { gesture !== press && other !== press && !(other is UIPanGestureRecognizer) }

    private static let slop: CGFloat = 8
    /// Where a press began, in the window, until it moves.
    private var pressed: CGPoint?

    @objc private func pressed(_ press: UILongPressGestureRecognizer) {
        let finger = press.location(in: nil)
        if press.state == .began {
            _ = begin(at: press.location(in: collectionView))
            pressed = finger
        }
        guard let current else { return }
        // A finger that rests selects its word, also when the text moves under it, as it
        // does when the note dock comes up.
        if press.state == .changed, let start = pressed {
            guard hypot(finger.x - start.x, finger.y - start.y) > Self.slop else { return }
            pressed = nil
        }
        let point = press.location(in: current)
        current.press(press.state, at: point)
        touchMoved(press.state == .began || press.state == .changed ? point : nil, in: current)
    }

    private func touchMoved(_ point: CGPoint?, in view: TranscriptSelectionView) {
        guard let point, let collectionView else {
            edgeScroll?.stop()
            edgeScroll = nil
            return
        }
        let finger = view.convert(point, to: nil)
        let scroll = edgeScroll ?? TranscriptEdgeScroll(collectionView, view, reader, finger: finger)
        edgeScroll = scroll
        scroll.move(to: finger)
    }

    @objc private func tapped(_ tap: UITapGestureRecognizer) {
        guard let current else { return }
        if current.isOnSelection(tap.location(in: current)) { current.showMenu() } else { end() }
    }

    // MARK: - Links

    /// The link a text view draws at a point; a table handles its own.
    private func link(at point: CGPoint) -> (view: MarkdownTextView, url: URL)? {
        guard let view = source(at: point)?.source as? MarkdownTextView,
              let url = view.geometry.link(at: view.convert(point, from: collectionView)) else { return nil }
        return (view, url)
    }

    @objc private func tappedLink(_ tap: UITapGestureRecognizer) {
        if let (view, url) = link(at: tap.location(in: collectionView)) { view.follow(url) }
    }

    /// The link whose menu is shown, lifted from its text.
    private var lifted: UITargetedPreview?

    /// A picture of the link's lines: lifting the text view itself would hide all its text.
    private func lift(_ lines: [CGRect], of view: MarkdownTextView) -> UITargetedPreview? {
        let bounds = lines.reduce(CGRect.null) { $0.union($1) }
        guard let collectionView, !bounds.isNull,
              let picture = view.resizableSnapshotView(from: bounds, afterScreenUpdates: false, withCapInsets: .zero)
        else { return nil }
        let parameters = UIPreviewParameters(textLineRects: lines.map {
            NSValue(cgRect: $0.offsetBy(dx: -bounds.minX, dy: -bounds.minY))
        })
        let center = view.convert(CGPoint(x: bounds.midX, y: bounds.midY), to: collectionView)
        return UITargetedPreview(
            view: picture, parameters: parameters, target: UIPreviewTarget(container: collectionView, center: center))
    }

    func contextMenuInteraction(
        _ interaction: UIContextMenuInteraction, configurationForMenuAtLocation location: CGPoint
    ) -> UIContextMenuConfiguration? {
        guard let (view, url) = link(at: location) else { return nil }
        lifted = lift(view.geometry.linkRects(at: view.convert(location, from: collectionView)), of: view)
        return MarkdownLinkMenu.configuration(for: url, in: view) { [weak view] in view?.follow(url) }
    }

    func contextMenuInteraction(
        _ interaction: UIContextMenuInteraction, configuration: UIContextMenuConfiguration,
        highlightPreviewForItemWithIdentifier identifier: any NSCopying
    ) -> UITargetedPreview? { lifted }

    func contextMenuInteraction(
        _ interaction: UIContextMenuInteraction, configuration: UIContextMenuConfiguration,
        dismissalPreviewForItemWithIdentifier identifier: any NSCopying
    ) -> UITargetedPreview? { lifted }

    @objc private func tappedTwice(_ tap: UITapGestureRecognizer) {
        if let view = begin(at: tap.location(in: collectionView)) { view.selectWord(at: tap.location(in: view)) }
    }

    @objc private func tappedThrice(_ tap: UITapGestureRecognizer) {
        if let view = begin(at: tap.location(in: collectionView)) { view.selectBlock(at: tap.location(in: view)) }
    }
}
