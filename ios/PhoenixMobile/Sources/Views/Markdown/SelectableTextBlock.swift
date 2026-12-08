import SwiftUI
import UIKit

/// Draws inline code in a rounded box, and all text in its one container.
final class MarkdownLayoutManager: NSLayoutManager, NSLayoutManagerDelegate {
    override init() {
        super.init()
        delegate = self
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        delegate = self
    }

    func layoutManager(
        _ layoutManager: NSLayoutManager,
        shouldUse action: NSLayoutManager.ControlCharacterAction,
        forControlCharacterAt index: Int
    ) -> NSLayoutManager.ControlCharacterAction {
        // A form feed would move what follows to the next container, and there
        // is none.
        action.contains(.containerBreak) ? .zeroAdvancement : action
    }

    override func drawBackground(forGlyphRange glyphs: NSRange, at origin: CGPoint) {
        super.drawBackground(forGlyphRange: glyphs, at: origin)
        guard let storage = textStorage, let container = textContainers.first else { return }
        let characters = characterRange(forGlyphRange: glyphs, actualGlyphRange: nil)
        storage.enumerateAttribute(.markdownCode, in: characters) { value, range, _ in
            guard value != nil else { return }
            MarkdownColor.codeBackground.setFill()
            let range = glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            // One box per line, around the code alone.
            enumerateLineFragments(forGlyphRange: range) { _, _, _, line, _ in
                let part = NSIntersectionRange(line, range)
                guard part.length > 0 else { return }
                let rect = self.boundingRect(forGlyphRange: part, in: container)
                let box = rect.offsetBy(dx: origin.x, dy: origin.y).insetBy(dx: -2, dy: 1)
                UIBezierPath(roundedRect: box, cornerRadius: 4).fill()
            }
        }
    }
}

@MainActor
enum MarkdownLayout {
    static func stack(width: CGFloat) -> (NSTextStorage, MarkdownLayoutManager, NSTextContainer) {
        let storage = NSTextStorage()
        let layout = MarkdownLayoutManager()
        let container = NSTextContainer(
            size: CGSize(width: width, height: .greatestFiniteMagnitude))
        container.lineFragmentPadding = 0
        storage.addLayoutManager(layout)
        layout.addTextContainer(container)
        return (storage, layout, container)
    }

    private static let shared = stack(width: 0)

    static func measure(_ text: NSAttributedString, width: CGFloat) -> CGSize {
        let (storage, layout, container) = shared
        container.size = CGSize(width: width, height: .greatestFiniteMagnitude)
        storage.setAttributedString(text)
        layout.ensureLayout(for: container)
        let height = layout.usedRect(for: container).height
        // Right-to-left lines lie at the far edge of the container, so what the
        // lines cover together can be as wide as it is.
        var width: CGFloat = 0
        let glyphs = layout.glyphRange(for: container)
        layout.enumerateLineFragments(forGlyphRange: glyphs) { _, used, _, _, _ in
            width = max(width, used.width)
        }
        storage.setAttributedString(NSAttributedString())
        return CGSize(width: ceil(width), height: ceil(height))
    }
}

/// What a selection covers (REQ-IOS-025).
struct MarkdownSelection: Equatable {
    var messageID: String
    var blockIndex: UInt32
    /// UTF-16 range within the block's rendered text.
    var range: NSRange
    var text: String
}

extension MarkdownSelection {
    /// All of a block, for the action that adds a note to the whole of it; nothing for
    /// text that is no block of the message, or is blank.
    static func whole(_ text: MarkdownText, messageID: String) -> MarkdownSelection? {
        guard let index = text.blockIndex,
              !text.string.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return nil }
        return MarkdownSelection(
            messageID: messageID, blockIndex: index,
            range: NSRange(location: 0, length: text.string.utf16.count), text: text.string)
    }
}

private struct MarkdownAddNoteKey: EnvironmentKey {
    static let defaultValue: ((MarkdownSelection) -> Void)? = nil
}

/// An annotated passage of a block (REQ-IOS-025): its UTF-16 range in the block's
/// rendered text, and the annotation's number.
struct MarkdownAnnotationMark: Equatable {
    var messageID: String
    var blockIndex: Int
    var range: NSRange
    var number: Int
    var note: String
    /// The passage's text when the annotation was made.
    var quotation: String

    /// Whether the passage is still the text at its range of `block`: one that no
    /// longer matches is drawn nowhere, rather than on other text.
    func matches(_ block: String) -> Bool {
        let text = block as NSString
        return NSMaxRange(range) <= text.length && text.substring(with: range) == quotation
    }

    /// The web's amber, behind the passage's text.
    static let highlight = UIColor(red: 245 / 255, green: 180 / 255, blue: 40 / 255, alpha: 0.32)
}

extension MarkdownAnnotationMark {
    /// The marks drawn on a block: its own, whose passage is still its text.
    static func drawn(
        _ marks: [MarkdownAnnotationMark], messageID: String, blockIndex: UInt32?, in block: String
    ) -> [MarkdownAnnotationMark] {
        guard let blockIndex else { return [] }
        return marks.filter { $0.messageID == messageID && $0.blockIndex == Int(blockIndex) && $0.matches(block) }
    }
}

/// The numbers drawn after the last character of annotated passages that end there
/// (REQ-IOS-025). Room is made for them in the line, so they cover no text.
struct MarkdownAnnotationBadge: Equatable {
    /// The character the numbers are drawn beside, in the room made after it.
    var end: Int
    /// A right-to-left passage: its numbers are drawn before it, on the right of its
    /// first character, where right-to-left text takes the room made after a character.
    var isRightToLeft = false
    var numbers: [Int]
    /// The notes, in the order of `numbers`.
    var notes: [String]

    /// Two numbers at most, then how many more: a badge stays short however many
    /// passages end together. VoiceOver speaks every one.
    var label: String {
        numbers.count <= 2
            ? numbers.map(String.init).joined(separator: ",")
            : "\(numbers[0])+\(numbers.count - 1)"
    }

    static var font: UIFont {
        UIFont.monospacedDigitSystemFont(
            ofSize: UIFont.preferredFont(forTextStyle: .caption2).pointSize, weight: .semibold)
    }

    /// Between the badge and the text on either side.
    static let spacing: CGFloat = 2

    var size: CGSize {
        let text = (label as NSString).size(withAttributes: [.font: Self.font])
        return CGSize(width: ceil(text.width) + 6, height: ceil(text.height) + 2)
    }

    /// The room made for it in the line.
    var width: CGFloat { size.width + 2 * Self.spacing }

    /// The text with room made after each badge's character.
    static func roomy(_ text: NSAttributedString, for badges: [MarkdownAnnotationBadge]) -> NSAttributedString {
        guard !badges.isEmpty else { return text }
        let roomy = NSMutableAttributedString(attributedString: text)
        for badge in badges where badge.end < roomy.length {
            let last = NSMaxRange((roomy.string as NSString).rangeOfComposedCharacterSequence(at: badge.end)) - 1
            let kern = roomy.attribute(.kern, at: last, effectiveRange: nil) as? CGFloat ?? 0
            roomy.addAttribute(.kern, value: kern + badge.width, range: NSRange(location: last, length: 1))
        }
        return roomy
    }

    /// A text's size with room made for its badges, wrapped to `width`.
    @MainActor
    static func size(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics, width: CGFloat,
        badges: [MarkdownAnnotationBadge]
    ) -> CGSize {
        guard !badges.isEmpty else { return MarkdownTextCache.size(text, role, metrics, width: width) }
        return MarkdownLayout.measure(roomy(MarkdownTextCache.attributed(text, role, metrics), for: badges), width: width)
    }

    /// A block's badges: one at the last character that is not a space of each
    /// passage, as far as the block is drawn, with every number that ends there.
    static func badges(
        _ marks: [MarkdownAnnotationMark], messageID: String, blockIndex: UInt32?, in string: String,
        whole: String? = nil
    ) -> [MarkdownAnnotationBadge] {
        let text = string as NSString
        func isSpace(_ index: Int) -> Bool {
            UnicodeScalar(text.character(at: index)).map { CharacterSet.whitespacesAndNewlines.contains($0) } ?? false
        }
        var byEnd: [Int: [MarkdownAnnotationMark]] = [:]
        var rightToLeft: Set<Int> = []
        for mark in MarkdownAnnotationMark.drawn(marks, messageID: messageID, blockIndex: blockIndex, in: whole ?? string) {
            let range = NSIntersectionRange(mark.range, NSRange(location: 0, length: text.length))
            guard range.length > 0 else { continue }
            var end = NSMaxRange(range) - 1
            while end >= range.location, isSpace(end) { end -= 1 }
            guard end >= range.location else { continue }
            // The whole character, if it is a surrogate pair or a cluster.
            end = text.rangeOfComposedCharacterSequence(at: end).location
            if isRightToLeft(text.substring(with: text.rangeOfComposedCharacterSequence(at: end))) {
                var start = range.location
                while start < end, isSpace(start) { start += 1 }
                end = text.rangeOfComposedCharacterSequence(at: start).location
                rightToLeft.insert(end)
            }
            byEnd[end, default: []].append(mark)
        }
        return byEnd.keys.sorted().map { end in
            let marks = byEnd[end]!.sorted { $0.number < $1.number }
            return MarkdownAnnotationBadge(
                end: end, isRightToLeft: rightToLeft.contains(end), numbers: marks.map(\.number), notes: marks.map(\.note))
        }
    }

    /// Whether a character is of a script written right to left.
    static func isRightToLeft(_ character: String) -> Bool {
        guard let value = character.unicodeScalars.first?.value else { return false }
        return (0x0590...0x08FF).contains(value) || (0xFB1D...0xFDFF).contains(value)
            || (0xFE70...0xFEFF).contains(value) || (0x10800...0x10FFF).contains(value)
            || (0x1E800...0x1EFFF).contains(value)
    }
}

/// A jump to a passage beyond what the transcript draws of its block: the block's
/// Show all sheet opens on it.
@MainActor @Observable
final class MarkdownShowAllRequest {
    static let shared = MarkdownShowAllRequest()
    var jump: MarkdownJump?
}

/// A request to bring an annotated passage into view; a new token asks again.
struct MarkdownJump: Equatable {
    var messageID: String
    var blockIndex: Int
    var range: NSRange
    var token = UUID()
}

extension MarkdownJump {
    /// Jumps already brought into view, kept apart from the text views, which are made
    /// again when a disclosure closes and opens: a jump is acted on once.
    @MainActor private static var handledTokens: Set<UUID> = []

    @MainActor static func isHandled(_ jump: MarkdownJump) -> Bool { handledTokens.contains(jump.token) }

    @MainActor static func handled(_ jump: MarkdownJump) { handledTokens.insert(jump.token) }
}

private struct MarkdownJumpKey: EnvironmentKey {
    static let defaultValue: MarkdownJump? = nil
}

private struct MarkdownEmphasizedKey: EnvironmentKey {
    static let defaultValue: Set<Int> = []
}

private struct MarkdownAnnotationMarksKey: EnvironmentKey {
    static let defaultValue: [MarkdownAnnotationMark] = []
}

private struct MarkdownMessageIDKey: EnvironmentKey {
    static let defaultValue = ""
}

extension EnvironmentValues {
    /// Starts a note on a passage: offered as Add note in a selection's edit menu, and
    /// for the whole block as an accessibility action. Nil where notes are not offered.
    var markdownAddNote: ((MarkdownSelection) -> Void)? {
        get { self[MarkdownAddNoteKey.self] }
        set { self[MarkdownAddNoteKey.self] = newValue }
    }

    /// The passage to bring into view.
    var markdownJump: MarkdownJump? {
        get { self[MarkdownJumpKey.self] }
        set { self[MarkdownJumpKey.self] = newValue }
    }

    /// The numbers of the annotations whose passages are set apart from the others.
    var markdownEmphasized: Set<Int> {
        get { self[MarkdownEmphasizedKey.self] }
        set { self[MarkdownEmphasizedKey.self] = newValue }
    }

    /// The annotated passages to draw, of any message.
    var markdownAnnotationMarks: [MarkdownAnnotationMark] {
        get { self[MarkdownAnnotationMarksKey.self] }
        set { self[MarkdownAnnotationMarksKey.self] = newValue }
    }

    var markdownMessageID: String {
        get { self[MarkdownMessageIDKey.self] }
        set { self[MarkdownMessageIDKey.self] = newValue }
    }
}

/// A text view that only shows, selects and copies plain text.
final class MarkdownTextView: UITextView {
    var follow: (URL) -> Void = { _ in }

    /// Annotated passages, drawn highlighted behind the text; the text and a held
    /// selection stay as they are.
    var highlighted: [NSRange] = [] {
        didSet { if highlighted != oldValue { setNeedsLayout() } }
    }
    /// Those of `highlighted` that are set apart from the others.
    var emphasized: [NSRange] = [] {
        didSet { if emphasized != oldValue { setNeedsLayout() } }
    }
    var emphasizedNumbers: Set<Int> = [] {
        didSet { if emphasizedNumbers != oldValue { setNeedsLayout() } }
    }

    private let highlightLayer: CAShapeLayer = {
        let layer = CAShapeLayer()
        layer.fillColor = MarkdownAnnotationMark.highlight.cgColor
        return layer
    }()

    private let emphasisLayer: CAShapeLayer = {
        let layer = CAShapeLayer()
        layer.fillColor = UIColor.systemBlue.withAlphaComponent(0.35).cgColor
        return layer
    }()

    override func layoutSubviews() {
        super.layoutSubviews()
        drawHighlights()
        drawBadges()
    }

    private func drawHighlights() {
        draw(highlighted.filter { !emphasized.contains($0) }, in: highlightLayer)
        draw(emphasized, in: emphasisLayer)
    }

    private func draw(_ ranges: [NSRange], in shape: CAShapeLayer) {
        guard !ranges.isEmpty else {
            shape.path = nil
            return
        }
        if shape.superlayer == nil { layer.insertSublayer(shape, at: 0) }
        let path = UIBezierPath()
        let none = NSRange(location: NSNotFound, length: 0)
        for range in ranges {
            let glyphs = layoutManager.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            layoutManager.enumerateEnclosingRects(
                forGlyphRange: glyphs, withinSelectedGlyphRange: none, in: textContainer
            ) { rect, _ in
                let drawn = rect.offsetBy(dx: self.textContainerInset.left, dy: self.textContainerInset.top)
                path.append(UIBezierPath(roundedRect: drawn, cornerRadius: 2))
            }
        }
        shape.frame = CGRect(origin: .zero, size: CGSize(width: max(bounds.width, contentSize.width), height: max(bounds.height, contentSize.height)))
        shape.path = path.cgPath
    }

    /// Where the annotated passages are drawn, for tests.
    var highlightBounds: CGRect? { highlightLayer.path?.boundingBoxOfPath }
    var emphasisBounds: CGRect? { emphasisLayer.path?.boundingBoxOfPath }

    /// Brings a passage into view: in this text, when it scrolls; across any wide block
    /// it is drawn in, such as a code block or a table; and to the middle of the
    /// outermost scroll view, the transcript.
    func reveal(_ range: NSRange) {
        if isScrollEnabled {
            scrollRangeToVisible(range)
            return
        }
        var scrolls: [UIScrollView] = []
        var view = superview
        while let current = view {
            if let scroll = current as? UIScrollView { scrolls.append(scroll) }
            view = current.superview
        }
        func isWide(_ scroll: UIScrollView) -> Bool { scroll.contentSize.width > scroll.bounds.width + 0.5 }
        for wide in scrolls where isWide(wide) {
            wide.scrollRectToVisible(convert(rect(of: range), to: wide).insetBy(dx: -12, dy: 0), animated: false)
        }
        guard let scroll = scrolls.last(where: { !isWide($0) }) else { return }
        let passage = convert(rect(of: range), to: scroll)
        let top = -scroll.adjustedContentInset.top
        let bottom = max(top, scroll.contentSize.height + scroll.adjustedContentInset.bottom - scroll.bounds.height)
        let y = min(max(passage.midY - scroll.bounds.height / 2, top), bottom)
        scroll.setContentOffset(CGPoint(x: scroll.contentOffset.x, y: y), animated: true)
    }

    /// The numbers of annotated passages, in room made for them in the line after the
    /// passage.
    var badges: [MarkdownAnnotationBadge] = [] {
        didSet {
            guard badges != oldValue else { return }
            setNeedsLayout()
            areElementsCurrent = false
        }
    }
    private var badgeLabels: [UILabel] = []

    /// Where each badge is drawn, for tests.
    var badgeFrames: [CGRect] { badgeLabels.prefix(badges.count).map(\.frame) }

    private func drawBadges() {
        while badgeLabels.count < badges.count {
            let label = UILabel()
            label.textAlignment = .center
            label.textColor = .label
            label.backgroundColor = UIColor(red: 220 / 255, green: 167 / 255, blue: 43 / 255, alpha: 0.45)
            label.layer.cornerRadius = 4
            label.layer.masksToBounds = true
            label.isAccessibilityElement = false
            addSubview(label)
            badgeLabels.append(label)
        }
        for (index, label) in badgeLabels.enumerated() {
            guard index < badges.count, let line = lineRect(
                ofCharacterAt: badges[index].end, room: badges[index].width,
                isRightToLeft: badges[index].isRightToLeft) else {
                label.isHidden = true
                continue
            }
            let badge = badges[index]
            let size = badge.size
            label.isHidden = false
            label.font = MarkdownAnnotationBadge.font
            label.text = badge.label
            let isEmphasized = !emphasizedNumbers.isDisjoint(with: badge.numbers)
            label.backgroundColor = isEmphasized
                ? .systemBlue : UIColor(red: 220 / 255, green: 167 / 255, blue: 43 / 255, alpha: 0.45)
            label.textColor = isEmphasized ? .white : .label
            label.frame = CGRect(
                origin: CGPoint(x: line.roomX + MarkdownAnnotationBadge.spacing, y: line.rect.midY - size.height / 2),
                size: size)
        }
    }

    /// The line a character is drawn on, and where the room made after it begins:
    /// on its right, up to the glyph drawn there, which is the next character in a
    /// left-to-right run and the one before it in a right-to-left one.
    private func lineRect(
        ofCharacterAt index: Int, room: CGFloat, isRightToLeft: Bool
    ) -> (rect: CGRect, roomX: CGFloat)? {
        guard index < textStorage.length else { return nil }
        let glyph = layoutManager.glyphIndexForCharacter(at: index)
        guard glyph < layoutManager.numberOfGlyphs else { return nil }
        var lineGlyphs = NSRange()
        let line = layoutManager.lineFragmentRect(forGlyphAt: glyph, effectiveRange: &lineGlyphs)
        let used = layoutManager.lineFragmentUsedRect(forGlyphAt: glyph, effectiveRange: nil)
        let glyphs = layoutManager.glyphRange(
            forCharacterRange: textStorage.mutableString.rangeOfComposedCharacterSequence(at: index),
            actualCharacterRange: nil)
        let neighbor = isRightToLeft ? glyphs.location - 1 : NSMaxRange(glyphs)
        let edge = NSLocationInRange(neighbor, lineGlyphs)
            ? line.minX + layoutManager.location(forGlyphAt: neighbor).x
            : used.maxX
        let inset = CGPoint(x: textContainerInset.left, y: textContainerInset.top)
        return (used.offsetBy(dx: inset.x, dy: inset.y), edge - room + inset.x)
    }

    var spoken: MarkdownSpoken? {
        didSet {
            guard spoken != oldValue else { return }
            accessibilityLabel = spoken?.label
            areElementsCurrent = false
        }
    }

    private var areElementsCurrent = false
    private var elements: [MarkdownSpokenElement] = []

    /// Empty when the view is itself the element.
    /// Made when asked for, and kept while the text grows: VoiceOver holds on to them.
    var spokenElements: [MarkdownSpokenElement] {
        if !areElementsCurrent {
            elements = spoken.map { MarkdownSpokenElement.elements($0, in: self, reusing: elements) } ?? []
            areElementsCurrent = true
        }
        for element in elements { element.accessibilityCustomActions = blockActions }
        return elements
    }

    /// Actions on the whole block, wherever VoiceOver stops in it.
    var blockActions: [UIAccessibilityCustomAction] = [] {
        didSet { accessibilityCustomActions = blockActions }
    }

    var ownsSpeech: Bool { spoken?.isOwn ?? false }

    /// Added to the traits the text view computes, which change over time.
    override var accessibilityTraits: UIAccessibilityTraits {
        get {
            spoken?.isHeading == true
                ? super.accessibilityTraits.union(.header) : super.accessibilityTraits
        }
        set { super.accessibilityTraits = newValue }
    }

    override var isAccessibilityElement: Bool {
        get { ownsSpeech ? spokenElements.isEmpty && spoken?.linksOnly != true : super.isAccessibilityElement }
        set { super.isAccessibilityElement = newValue }
    }

    override var accessibilityElements: [Any]? {
        get { ownsSpeech ? spokenElements : super.accessibilityElements }
        set { super.accessibilityElements = newValue }
    }

    override func accessibilityElementCount() -> Int {
        ownsSpeech ? spokenElements.count : super.accessibilityElementCount()
    }

    override func accessibilityElement(at index: Int) -> Any? {
        guard ownsSpeech else { return super.accessibilityElement(at: index) }
        return spokenElements.indices.contains(index) ? spokenElements[index] : nil
    }

    override func index(ofAccessibilityElement element: Any) -> Int {
        guard ownsSpeech else { return super.index(ofAccessibilityElement: element) }
        return spokenElements.firstIndex { $0 === element as AnyObject } ?? NSNotFound
    }

    /// Where `range` is drawn, in this view's coordinates.
    func rect(of range: NSRange) -> CGRect {
        let whole = NSRange(location: 0, length: textStorage.length)
        let glyphs = layoutManager.glyphRange(
            forCharacterRange: NSIntersectionRange(range, whole), actualCharacterRange: nil)
        return layoutManager.boundingRect(forGlyphRange: glyphs, in: textContainer)
            .offsetBy(dx: textContainerInset.left, dy: textContainerInset.top)
    }

    override func copy(_ sender: Any?) {
        guard selectedRange.length > 0 else { return }
        Clipboard.pasteboard.string = (text as NSString).substring(with: selectedRange)
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        action == #selector(paste(_:)) ? false : super.canPerformAction(action, withSender: sender)
    }

    override func traitCollectionDidChange(_ previous: UITraitCollection?) {
        super.traitCollectionDidChange(previous)
        // Inline code boxes are drawn, so they do not follow the appearance.
        if traitCollection.hasDifferentColorAppearance(comparedTo: previous) { setNeedsDisplay() }
    }
}

/// One selectable text, in a TextKit 1 view whose height comes from the cache.
struct SelectableTextBlock: UIViewRepresentable {
    enum Sizing: Equatable {
        /// As wide as offered, wrapped.
        case fill
        /// Exactly this size, for text that does not wrap to the screen.
        case fixed(CGSize)
        /// As large as offered; the text scrolls in it, and only what is seen is
        /// laid out.
        case scrolls
    }

    let text: MarkdownText
    let role: MarkdownRole
    /// The whole block, when `text` is only the start of it that is shown.
    var whole: MarkdownText?
    var sizing = Sizing.fill
    var alignment = NSTextAlignment.natural
    /// Spoken before the text: an item's marker, or a cell's column.
    var label: String?
    /// Whether something beside the text speaks it, all but its links.
    var speaksOnlyLinks = false
    /// Whether the text may still grow. Nothing of it is cached then, as its
    /// prefixes would push out texts that are drawn again.
    var isTail = false
    /// The whole paragraph's direction, when `text` is only its end.
    var direction: NSWritingDirection?

    @Environment(\.dynamicTypeSize) private var size
    @Environment(\.legibilityWeight) private var legibility
    @Environment(\.openURL) private var openURL
    @Environment(\.markdownMessageID) private var messageID
    @Environment(\.markdownAnnotationMarks) private var marks
    @Environment(\.markdownEmphasized) private var emphasized
    @Environment(\.markdownJump) private var jump
    @Environment(\.markdownAddNote) private var addNote

    private var metrics: MarkdownMetrics { MarkdownMetrics(size, legibility: legibility) }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> MarkdownTextView {
        let (storage, _, container) = MarkdownLayout.stack(width: 0)
        container.widthTracksTextView = true
        context.coordinator.storage = storage
        let view = MarkdownTextView(frame: .zero, textContainer: container)
        view.isEditable = false
        view.isSelectable = true
        view.isScrollEnabled = sizing == .scrolls
        view.layoutManager.allowsNonContiguousLayout = sizing == .scrolls
        view.backgroundColor = .clear
        view.textContainerInset = .zero
        view.dataDetectorTypes = []
        view.linkTextAttributes = [:]
        view.adjustsFontForContentSizeCategory = false
        view.delegate = context.coordinator
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return view
    }

    func updateUIView(_ view: MarkdownTextView, context: Context) {
        let coordinator = context.coordinator
        coordinator.updated()
        coordinator.open = { openURL($0) }
        coordinator.messageID = messageID
        coordinator.addNote = addNote
        if let addNote, let selection = MarkdownSelection.whole(whole ?? text, messageID: messageID) {
            view.blockActions = [UIAccessibilityCustomAction(name: "Add note") { _ in
                addNote(selection)
                return true
            }]
        } else if !view.blockActions.isEmpty {
            view.blockActions = []
        }
        let badges = self.badges
        let content = Coordinator.Content(
            text: text, role: role, metrics: metrics, alignment: alignment, isCached: !isTail,
            direction: direction, badges: badges)
        view.badges = badges
        // Assigning the text drops a held selection.
        let assigns = coordinator.content?.isSame(as: content) != true
        if assigns {
            coordinator.content = content
            coordinator.assignments += 1
            view.attributedText = sizing == .scrolls ? content.wrapped : content.attributed
        }
        let drawn = MarkdownAnnotationMark.drawn(
            marks, messageID: messageID, blockIndex: text.blockIndex, in: (whole ?? text).string)
        let length = view.textStorage.length
        func shown(_ marks: [MarkdownAnnotationMark]) -> [NSRange] {
            marks.map { NSIntersectionRange($0.range, NSRange(location: 0, length: length)) }.filter { $0.length > 0 }
        }
        view.highlighted = shown(drawn)
        view.emphasized = shown(drawn.filter { emphasized.contains($0.number) })
        view.emphasizedNumbers = emphasized
        if let jump, !MarkdownJump.isHandled(jump), jump.messageID == messageID,
           let index = text.blockIndex, jump.blockIndex == Int(index) {
            MarkdownJump.handled(jump)
            if whole != nil, NSMaxRange(jump.range) > length {
                // Past what the transcript draws of the block: its Show all sheet has it.
                MarkdownShowAllRequest.shared.jump = jump
            } else {
                let range = NSIntersectionRange(jump.range, NSRange(location: 0, length: length))
                // After the transcript has brought the message's row in.
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { [weak view] in view?.reveal(range) }
            }
        }
        if assigns { view.setNeedsLayout() }
        let isHeading: Bool
        if case .heading = role.kind { isHeading = true } else { isHeading = false }
        view.spoken = MarkdownSpoken(
            label: label, text: text, isHeading: isHeading, linksOnly: speaksOnlyLinks)
        view.follow = { [weak coordinator] url in coordinator?.follow(url) }
    }

    private var badges: [MarkdownAnnotationBadge] {
        MarkdownAnnotationBadge.badges(
            marks, messageID: messageID, blockIndex: text.blockIndex, in: text.string, whole: whole?.string)
    }


    func sizeThatFits(
        _ proposal: ProposedViewSize, uiView: MarkdownTextView, context: Context
    ) -> CGSize? {
        switch sizing {
        case .fixed(let size):
            return size
        case .scrolls:
            return proposal.replacingUnspecifiedDimensions()
        case .fill:
            guard let width = proposal.width, width > 0, width.isFinite else { return nil }
            let badges = self.badges
            guard isTail || !badges.isEmpty else {
                return CGSize(
                    width: width,
                    height: MarkdownTextCache.size(text, role, metrics, width: width).height)
            }
            let content = Coordinator.Content(
                text: text, role: role, metrics: metrics, alignment: alignment, isCached: !isTail,
                direction: direction, badges: badges)
            return CGSize(width: width, height: context.coordinator.height(content, width: width))
        }
    }

    @MainActor
    final class Coordinator: NSObject, UITextViewDelegate {
        struct Content {
            var text: MarkdownText
            var role: MarkdownRole
            var metrics: MarkdownMetrics
            var alignment: NSTextAlignment
            var isCached: Bool
            /// The whole paragraph's direction, when `text` is only its end.
            var direction: NSWritingDirection?
            /// Room is made in the line after each badge's character.
            var badges: [MarkdownAnnotationBadge] = []

            func isSame(as other: Content) -> Bool {
                role == other.role && metrics == other.metrics && alignment == other.alignment
                    && direction == other.direction
                    && badges == other.badges && text.isSame(as: other.text)
            }

            /// For a view that scrolls, in which a line of code wraps too.
            @MainActor var wrapped: NSAttributedString {
                let shared = attributed
                guard role.kind == .code, shared.length > 0,
                      let base = shared.attribute(.paragraphStyle, at: 0, effectiveRange: nil)
                        as? NSParagraphStyle,
                      let style = base.mutableCopy() as? NSMutableParagraphStyle
                else { return shared }
                style.lineBreakMode = .byCharWrapping
                let wrapped = NSMutableAttributedString(attributedString: shared)
                wrapped.addAttribute(
                    .paragraphStyle, value: style,
                    range: NSRange(location: 0, length: wrapped.length))
                return wrapped
            }

            @MainActor var attributed: NSAttributedString {
                MarkdownAnnotationBadge.roomy(alignedText, for: badges)
            }

            @MainActor private var alignedText: NSAttributedString {
                let shared = isCached
                    ? MarkdownTextCache.attributed(text, role, metrics)
                    : MarkdownTextCache.build(text, role, metrics, direction: direction)
                guard alignment != .natural, shared.length > 0,
                      let base = shared.attribute(.paragraphStyle, at: 0, effectiveRange: nil)
                        as? NSParagraphStyle,
                      let style = base.mutableCopy() as? NSMutableParagraphStyle
                else { return shared }
                style.alignment = alignment
                let aligned = NSMutableAttributedString(attributedString: shared)
                aligned.addAttribute(
                    .paragraphStyle, value: style,
                    range: NSRange(location: 0, length: aligned.length))
                return aligned
            }
        }

        /// A text view does not keep its storage alive.
        var storage: NSTextStorage?
        var content: Content?
        private(set) var updates = 0
        fileprivate(set) var assignments = 0
        var messageID = ""
        var open: (URL) -> Void = { _ in }
        var addNote: ((MarkdownSelection) -> Void)?

        func textView(
            _ textView: UITextView, primaryActionFor textItem: UITextItem, defaultAction: UIAction
        ) -> UIAction? {
            guard case .link(let url) = textItem.content else { return nil }
            return action(for: url)
        }

        /// Opens `url` if this text links to it.
        func action(for url: URL) -> UIAction? {
            guard isLink(url) else { return nil }
            return UIAction { [weak self] _ in self?.open(url) }
        }

        func follow(_ url: URL) {
            if isLink(url) { open(url) }
        }

        /// No preview: a preview would load the page without being asked to.
        func textView(
            _ textView: UITextView, menuConfigurationFor textItem: UITextItem, defaultMenu: UIMenu
        ) -> UITextItem.MenuConfiguration? {
            UITextItem.MenuConfiguration(preview: nil, menu: defaultMenu)
        }

        func textView(
            _ textView: UITextView, editMenuForTextIn range: NSRange,
            suggestedActions: [UIMenuElement]
        ) -> UIMenu? {
            guard let addNote, let selection = selection(range, in: textView.text),
                  !selection.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            else { return nil }
            let item = UIAction(title: "Add note", image: UIImage(systemName: "text.bubble")) { [weak textView] _ in
                addNote(selection)
                // The passage is now drawn as noted; the selection would hide that.
                textView?.selectedTextRange = nil
            }
            return UIMenu(children: [item] + suggestedActions)
        }

        private var measured: (content: Content, width: CGFloat, height: CGFloat)?

        /// A layout pass asks more than once.
        func height(_ content: Content, width: CGFloat) -> CGFloat {
            if let measured, measured.width == width, measured.content.isSame(as: content) {
                return measured.height
            }
            let height = MarkdownLayout.measure(content.attributed, width: width).height
            measured = (content, width, height)
            return height
        }

        func updated() { updates += 1 }

        func selection(_ range: NSRange, in string: String) -> MarkdownSelection? {
            guard let index = content?.text.blockIndex, range.length > 0,
                  NSMaxRange(range) <= string.utf16.count
            else { return nil }
            return MarkdownSelection(
                messageID: messageID, blockIndex: index, range: range,
                text: (string as NSString).substring(with: range))
        }

        func isLink(_ url: URL) -> Bool {
            content?.text.spans.contains { $0.target == .link(url) } ?? false
        }
    }
}
