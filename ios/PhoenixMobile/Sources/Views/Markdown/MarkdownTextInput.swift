import UIKit

/// One text of those a `MarkdownTextInput` selects in, laid out and drawn elsewhere.
@MainActor
protocol MarkdownInputText: AnyObject {
    /// Where it begins in the input's document, and how much of the document it is.
    var start: Int { get }
    var length: Int { get }
    /// Where it is drawn, in the input's coordinates; nil while it is not.
    var drawnFrame: CGRect? { get }
    var isBaseRightToLeft: Bool { get }
    /// The rects of a range of it, in the input's coordinates.
    func lineRects(of range: NSRange) -> [CGRect]
    func caret(at index: Int) -> CGRect
    func index(nearest point: CGPoint) -> Int
}

/// Several laid-out texts as one text to the system, which selects in it with its own
/// handles and edit menu, as it does in a text view. The texts are in document order.
class MarkdownTextInput: UIView, UITextInput, UITextInteractionDelegate, UIEditMenuInteractionDelegate {
    var notes: ((MarkdownNoteRequest) -> Void)?

    /// Set by `take`.
    private(set) var texts: [any MarkdownInputText] = []
    private(set) var document = "" as NSString
    private(set) var selection = NSRange(location: 0, length: 0)

    let textInteraction = UITextInteraction(for: .nonEditable)
    private lazy var editMenu = UIEditMenuInteraction(delegate: self)

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        textInteraction.textInput = self
        textInteraction.delegate = self
        addInteraction(textInteraction)
        addInteraction(editMenu)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) has not been implemented") }

    // MARK: - For a subclass

    /// Whether a selection stays within the text it begins in.
    var staysInOneText: Bool { false }

    /// What a selection covers, as a note quotes it; nil when no note can be on it.
    func passage(_ range: NSRange) -> MarkdownSelection? { nil }

    /// What copying `range` copies.
    func copied(_ range: NSRange) -> String { document.substring(with: range) }

    func interactionShouldBegin(_ interaction: UITextInteraction, at point: CGPoint) -> Bool { true }

    func selectionChanged() {}

    /// Takes the texts and their document, and what stays selected in it.
    func take(_ texts: [any MarkdownInputText], document: String, selection: NSRange) {
        self.texts = texts
        self.document = document as NSString
        inputDelegate?.selectionWillChange(self)
        self.selection = selection
        inputDelegate?.selectionDidChange(self)
    }

    /// The texts are drawn elsewhere than they were: the system draws the selection again.
    func moved() {
        inputDelegate?.selectionWillChange(self)
        inputDelegate?.selectionDidChange(self)
    }

    // MARK: - Selection

    /// The word pressed, while a press selects by word.
    private var pressWord: NSRange?
    private var extending = false
    var isPressing: Bool { pressWord != nil }

    /// A press selects the word under it, and as it moves, from that word to the one
    /// under the finger, as a text view's does. The interaction places a caret meanwhile,
    /// which is not the selection.
    func press(_ state: UIGestureRecognizer.State, at point: CGPoint) {
        switch state {
        case .began:
            pressWord = word(at: point)
            extend(to: point)
        case .changed:
            extend(to: point)
        case .ended:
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
        selection = clamp(NSRange(location: lower, length: upper - lower), to: textIndex(of: first.location))
        inputDelegate?.selectionDidChange(self)
        extending = false
        reportSelection(was: previous)
    }

    /// What the dock last followed, which clearing the selection clears.
    private var followed: MarkdownSelection?

    /// The note dock follows the reader's selection (REQ-IOS-025), and hears when it goes
    /// away. Not with VoiceOver.
    private func reportSelection(was previous: NSRange) {
        guard selection != previous else { return }
        selectionChanged()
        guard let notes, !UIAccessibility.isVoiceOverRunning, !texts.isEmpty else { return }
        if selection.length > 0 {
            if let passage = passage(selection), !passage.isBlank {
                followed = passage
                notes(.follow(passage))
            }
        } else if let followed {
            self.followed = nil
            notes(.cleared(messageID: followed.messageID, blockIndex: UInt32(followed.start.block)))
        }
    }

    func word(at point: CGPoint) -> NSRange? {
        guard let position = closestPosition(to: point) else { return nil }
        guard let word = tokenizer.rangeEnclosingPosition(position, with: .word, inDirection: .storage(.forward))
                ?? tokenizer.rangeEnclosingPosition(position, with: .word, inDirection: .storage(.backward)),
              let range = (word as? MarkdownTextRange)?.range
        else { return character(at: point) }
        return range
    }

    /// The character at a point, where there is no word, as in `}` or an emoji.
    private func character(at point: CGPoint) -> NSRange? {
        guard let text = text(at: point), text.length > 0 else { return nil }
        let index = min(text.index(nearest: point), text.length - 1)
        return document.rangeOfComposedCharacterSequence(at: text.start + index)
    }

    func showMenu() {
        let target = selectionBounds
        // Nothing selected, or none of it in sight.
        guard selection.length > 0, !target.isNull else { return }
        editMenu.presentEditMenu(with: UIEditMenuConfiguration(
            identifier: nil, sourcePoint: CGPoint(x: target.midX, y: target.minY)))
    }

    func hideMenu() { editMenu.dismissMenu() }

    /// Where the selection is drawn, as far as it can be seen.
    var selectionBounds: CGRect {
        rects(selection).reduce(CGRect.null) { $0.union($1) }
    }

    func editMenuInteraction(
        _ interaction: UIEditMenuInteraction, menuFor configuration: UIEditMenuConfiguration,
        suggestedActions: [UIMenuElement]
    ) -> UIMenu? {
        editMenu(for: MarkdownTextRange(selection), suggestedActions: suggestedActions)
    }

    func editMenuInteraction(
        _ interaction: UIEditMenuInteraction, targetRectFor configuration: UIEditMenuConfiguration
    ) -> CGRect { selectionBounds }

    func editMenu(for textRange: UITextRange, suggestedActions: [UIMenuElement]) -> UIMenu? {
        guard let range = (textRange as? MarkdownTextRange)?.range, range.length > 0, !texts.isEmpty
        else { return nil }
        guard let notes, let passage = passage(range), !passage.isBlank
        else { return UIMenu(children: suggestedActions) }
        let item = UIAction(title: "Add note", image: UIImage(systemName: "text.bubble")) { [weak self] _ in
            notes(.add(passage))
            // The passage is now drawn as noted; the selection would hide that.
            self?.selectedTextRange = nil
        }
        return UIMenu(children: [item] + suggestedActions)
    }

    override var canBecomeFirstResponder: Bool { true }

    /// The text is only read: no keyboard comes up for it, and nothing is filled in.
    var isEditable: Bool { false }
    private let noKeyboard = UIView()
    override var inputView: UIView? { noKeyboard }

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
        Clipboard.pasteboard.string = copied(selection)
    }

    /// The selected text, for tests.
    var selectedText: String { document.substring(with: selection) }

    // MARK: - Geometry

    /// The drawn text nearest `point`.
    func text(at point: CGPoint) -> (any MarkdownInputText)? {
        var nearest: (text: any MarkdownInputText, distance: CGFloat)?
        for text in texts {
            guard let frame = text.drawnFrame else { continue }
            let distance = Self.distance(point, frame)
            if distance < nearest?.distance ?? .infinity { nearest = (text, distance) }
        }
        return nearest?.text
    }

    private static func distance(_ point: CGPoint, _ rect: CGRect) -> CGFloat {
        let dx = max(rect.minX - point.x, 0, point.x - rect.maxX)
        let dy = max(rect.minY - point.y, 0, point.y - rect.maxY)
        return dx * dx + dy * dy
    }

    func textIndex(of offset: Int) -> Int {
        var low = 0, high = texts.count
        while low < high {
            let middle = (low + high) / 2
            if texts[middle].start <= offset { low = middle + 1 } else { high = middle }
        }
        return max(low - 1, 0)
    }

    /// `range` in whole composed characters, within one text where a selection stays in one.
    private func clamp(_ range: NSRange, to index: Int) -> NSRange {
        let bounds = staysInOneText
            ? NSRange(location: texts[index].start, length: texts[index].length)
            : NSRange(location: 0, length: document.length)
        let lower = min(max(range.location, bounds.location), NSMaxRange(bounds))
        let upper = min(max(NSMaxRange(range), lower), NSMaxRange(bounds))
        guard lower < upper else {
            guard lower < NSMaxRange(bounds) else { return NSRange(location: lower, length: 0) }
            return NSRange(location: document.rangeOfComposedCharacterSequence(at: lower).location, length: 0)
        }
        return document.rangeOfComposedCharacterSequences(for: NSRange(location: lower, length: upper - lower))
    }

    /// What `range` covers of each text, in that text.
    func parts(_ range: NSRange) -> [(text: any MarkdownInputText, range: NSRange)] {
        guard range.length > 0, !texts.isEmpty else { return [] }
        return texts[textIndex(of: range.location)...textIndex(of: NSMaxRange(range))].compactMap { text in
            let part = NSIntersectionRange(range, NSRange(location: text.start, length: text.length))
            guard part.length > 0 else { return nil }
            return (text, NSRange(location: part.location - text.start, length: part.length))
        }
    }

    func rects(_ range: NSRange) -> [CGRect] {
        parts(range).flatMap { $0.text.lineRects(of: $0.range) }
    }

    // MARK: - UITextInput

    var inputDelegate: UITextInputDelegate?
    lazy var tokenizer: UITextInputTokenizer = UITextInputStringTokenizer(textInput: self)
    var markedTextStyle: [NSAttributedString.Key: Any]?
    var markedTextRange: UITextRange? { nil }
    var hasText: Bool { document.length > 0 }
    var textInputView: UIView { self }

    var selectedTextRange: UITextRange? {
        get { MarkdownTextRange(selection) }
        set {
            if pressWord != nil, !extending { return }
            let previous = selection
            inputDelegate?.selectionWillChange(self)
            if let range = (newValue as? MarkdownTextRange)?.range, !texts.isEmpty {
                // A handle drag keeps one end of the selection where it was, and any other
                // range is a new selection: where it stays in one text, in the one that
                // was selected in, or the one it begins in.
                let dragsAHandle = selection.length > 0
                    && (range.location == selection.location || NSMaxRange(range) == NSMaxRange(selection))
                let clamped = clamp(range, to: textIndex(of: dragsAHandle ? selection.location : range.location))
                // What stands between two texts is not selected by itself.
                if clamped.length == 0 || !parts(clamped).isEmpty { selection = clamped }
            } else {
                selection = NSRange(location: min(selection.location, document.length), length: 0)
            }
            inputDelegate?.selectionDidChange(self)
            if !extending { reportSelection(was: previous) }
        }
    }

    func text(in range: UITextRange) -> String? {
        guard let range = (range as? MarkdownTextRange)?.range else { return nil }
        return document.substring(with: NSIntersectionRange(range, NSRange(location: 0, length: document.length)))
    }

    func replace(_ range: UITextRange, withText text: String) {}
    func setMarkedText(_ markedText: String?, selectedRange: NSRange) {}
    func unmarkText() {}
    func insertText(_ text: String) {}
    func deleteBackward() {}

    var beginningOfDocument: UITextPosition { MarkdownTextPosition(0) }
    var endOfDocument: UITextPosition { MarkdownTextPosition(document.length) }

    func textRange(from fromPosition: UITextPosition, to toPosition: UITextPosition) -> UITextRange? {
        guard let a = (fromPosition as? MarkdownTextPosition)?.offset,
              let b = (toPosition as? MarkdownTextPosition)?.offset else { return nil }
        return MarkdownTextRange(NSRange(location: min(a, b), length: abs(b - a)))
    }

    func position(from position: UITextPosition, offset: Int) -> UITextPosition? {
        guard let base = (position as? MarkdownTextPosition)?.offset else { return nil }
        let target = base + offset
        return (0...document.length).contains(target) ? MarkdownTextPosition(target) : nil
    }

    /// Left is backward in a text whose paragraph runs left to right and forward in one
    /// that runs right to left. The text's base direction decides, not the character at the
    /// position, so repeated presses move one way through mixed-direction text. A move
    /// stops at the text's edges where a selection stays in the text it begins in.
    func position(from position: UITextPosition, in direction: UITextLayoutDirection, offset: Int) -> UITextPosition? {
        guard direction == .left || direction == .right else { return nil }
        guard let at = (position as? MarkdownTextPosition)?.offset, !texts.isEmpty else {
            return self.position(from: position, offset: direction == .left ? -offset : offset)
        }
        let text = texts[textIndex(of: at)]
        let backward = (direction == .left) != text.isBaseRightToLeft
        let target = at + (backward ? -offset : offset)
        return staysInOneText
            ? MarkdownTextPosition(min(max(target, text.start), text.start + text.length))
            : MarkdownTextPosition(min(max(target, 0), document.length))
    }

    func compare(_ position: UITextPosition, to other: UITextPosition) -> ComparisonResult {
        let a = (position as? MarkdownTextPosition)?.offset ?? 0
        let b = (other as? MarkdownTextPosition)?.offset ?? 0
        return a < b ? .orderedAscending : a > b ? .orderedDescending : .orderedSame
    }

    func offset(from: UITextPosition, to toPosition: UITextPosition) -> Int {
        ((toPosition as? MarkdownTextPosition)?.offset ?? 0) - ((from as? MarkdownTextPosition)?.offset ?? 0)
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
        guard let range = (range as? MarkdownTextRange)?.range else { return .null }
        return rects(range).first ?? .null
    }

    func caretRect(for position: UITextPosition) -> CGRect {
        guard let offset = (position as? MarkdownTextPosition)?.offset, !texts.isEmpty else { return .zero }
        let text = texts[textIndex(of: offset)]
        return text.caret(at: min(max(offset - text.start, 0), text.length))
    }

    func selectionRects(for range: UITextRange) -> [UITextSelectionRect] {
        guard let range = (range as? MarkdownTextRange)?.range else { return [] }
        let all = rects(range)
        return all.enumerated().map { index, rect in
            MarkdownSelectionRect(rect, containsStart: index == 0, containsEnd: index == all.count - 1)
        }
    }

    func closestPosition(to point: CGPoint) -> UITextPosition? {
        guard let text = text(at: point) else { return nil }
        return MarkdownTextPosition(text.start + min(text.index(nearest: point), text.length))
    }

    func closestPosition(to point: CGPoint, within range: UITextRange) -> UITextPosition? {
        guard let position = closestPosition(to: point) as? MarkdownTextPosition,
              let range = (range as? MarkdownTextRange)?.range else { return nil }
        return MarkdownTextPosition(min(max(position.offset, range.location), NSMaxRange(range)))
    }

    func characterRange(at point: CGPoint) -> UITextRange? {
        guard let position = closestPosition(to: point) as? MarkdownTextPosition else { return nil }
        return MarkdownTextRange(NSRange(location: position.offset, length: 0))
    }
}

extension MarkdownSelection {
    var isBlank: Bool { text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
}

final class MarkdownTextPosition: UITextPosition {
    let offset: Int
    init(_ offset: Int) { self.offset = offset }
}

final class MarkdownTextRange: UITextRange {
    let range: NSRange
    init(_ range: NSRange) { self.range = range }
    override var start: UITextPosition { MarkdownTextPosition(range.location) }
    override var end: UITextPosition { MarkdownTextPosition(NSMaxRange(range)) }
    override var isEmpty: Bool { range.length == 0 }
}

final class MarkdownSelectionRect: UITextSelectionRect {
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
