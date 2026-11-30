import SwiftUI
import UIKit

/// Draws inline code in a rounded box.
final class MarkdownLayoutManager: NSLayoutManager {
    override func drawBackground(forGlyphRange glyphs: NSRange, at origin: CGPoint) {
        super.drawBackground(forGlyphRange: glyphs, at: origin)
        guard let storage = textStorage, let container = textContainers.first else { return }
        let characters = characterRange(forGlyphRange: glyphs, actualGlyphRange: nil)
        storage.enumerateAttribute(.markdownCode, in: characters) { value, range, _ in
            guard value != nil else { return }
            MarkdownColor.codeBackground.setFill()
            let range = glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            enumerateEnclosingRects(
                forGlyphRange: range,
                withinSelectedGlyphRange: NSRange(location: NSNotFound, length: 0),
                in: container
            ) { rect, _ in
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
        let used = layout.usedRect(for: container)
        storage.setAttributedString(NSAttributedString())
        return CGSize(width: ceil(used.maxX), height: ceil(used.height))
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

private struct MarkdownMenuKey: EnvironmentKey {
    static let defaultValue: ((MarkdownSelection) -> UIMenuElement?)? = nil
}

private struct MarkdownMessageIDKey: EnvironmentKey {
    static let defaultValue = ""
}

extension EnvironmentValues {
    /// Adds an item to the edit menu of a selection.
    var markdownSelectionMenu: ((MarkdownSelection) -> UIMenuElement?)? {
        get { self[MarkdownMenuKey.self] }
        set { self[MarkdownMenuKey.self] = newValue }
    }

    var markdownMessageID: String {
        get { self[MarkdownMessageIDKey.self] }
        set { self[MarkdownMessageIDKey.self] = newValue }
    }
}

/// A text view that only shows, selects and copies plain text.
final class MarkdownTextView: UITextView {
    override func copy(_ sender: Any?) {
        guard selectedRange.length > 0 else { return }
        UIPasteboard.general.string = (text as NSString).substring(with: selectedRange)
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
    }

    let text: MarkdownText
    let role: MarkdownRole
    var sizing = Sizing.fill
    var alignment = NSTextAlignment.natural
    /// Spoken before the text: an item's marker, or a cell's column.
    var label: String?

    @Environment(\.dynamicTypeSize) private var size
    @Environment(\.legibilityWeight) private var legibility
    @Environment(\.openURL) private var openURL
    @Environment(\.markdownMessageID) private var messageID
    @Environment(\.markdownSelectionMenu) private var selectionMenu

    private var metrics: MarkdownMetrics { MarkdownMetrics(size, legibility: legibility) }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> MarkdownTextView {
        let (storage, _, container) = MarkdownLayout.stack(width: 0)
        container.widthTracksTextView = true
        context.coordinator.storage = storage
        let view = MarkdownTextView(frame: .zero, textContainer: container)
        view.isEditable = false
        view.isSelectable = true
        view.isScrollEnabled = false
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
        coordinator.selectionMenu = selectionMenu
        let content = Coordinator.Content(
            text: text, role: role, metrics: metrics, alignment: alignment)
        // Assigning the text drops a held selection.
        if coordinator.content?.isSame(as: content) != true {
            coordinator.content = content
            coordinator.assignments += 1
            view.attributedText = content.attributed
        }
        view.accessibilityLabel = label
        switch role.kind {
        case .heading, .headerCell: view.accessibilityTraits.insert(.header)
        case .body, .code, .cell: view.accessibilityTraits.remove(.header)
        }
    }

    func sizeThatFits(
        _ proposal: ProposedViewSize, uiView: MarkdownTextView, context: Context
    ) -> CGSize? {
        switch sizing {
        case .fixed(let size):
            return size
        case .fill:
            guard let width = proposal.width, width > 0, width.isFinite else { return nil }
            return CGSize(
                width: width,
                height: MarkdownTextCache.size(text, role, metrics, width: width).height)
        }
    }

    @MainActor
    final class Coordinator: NSObject, UITextViewDelegate {
        struct Content {
            var text: MarkdownText
            var role: MarkdownRole
            var metrics: MarkdownMetrics
            var alignment: NSTextAlignment

            func isSame(as other: Content) -> Bool {
                role == other.role && metrics == other.metrics && alignment == other.alignment
                    && text.isSame(as: other.text)
            }

            @MainActor var attributed: NSAttributedString {
                let shared = MarkdownTextCache.attributed(text, role, metrics)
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
        var selectionMenu: ((MarkdownSelection) -> UIMenuElement?)?

        func textView(
            _ textView: UITextView, primaryActionFor textItem: UITextItem, defaultAction: UIAction
        ) -> UIAction? {
            guard case .link(let url) = textItem.content, isLink(url) else { return nil }
            return UIAction { [weak self] _ in self?.open(url) }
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
            guard let selection = selection(range, in: textView.text),
                  let item = selectionMenu?(selection)
            else { return nil }
            return UIMenu(children: [item] + suggestedActions)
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
