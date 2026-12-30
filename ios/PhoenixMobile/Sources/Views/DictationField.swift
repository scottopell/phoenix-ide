import SwiftUI
import UIKit

/// UIKit reports selection in UTF-16 offsets for the same text held by the field.
struct DictationField: UIViewRepresentable {
    @Binding var text: String
    let voice: ComposerDictation
    let draft: ComposerDraft
    let maxLines: Int
    @Binding var focused: Bool

    final class Field: UITextView {
        private(set) var wantsFocus = false
        weak var voice: ComposerDictation?

        override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
            if presses.contains(where: { $0.key?.keyCode == .keyboardEscape }), let voice, voice.active {
                voice.escape()
                return
            }
            super.pressesBegan(presses, with: event)
        }

        override func accessibilityPerformEscape() -> Bool {
            guard let voice, voice.active else { return super.accessibilityPerformEscape() }
            voice.escape()
            return true
        }

        func setFocus(_ requested: Bool) {
            wantsFocus = requested
            synchronizeFocus()
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            synchronizeFocus()
        }

        private func synchronizeFocus() {
            guard window != nil, wantsFocus != isFirstResponder else { return }
            if wantsFocus { becomeFirstResponder() } else { resignFirstResponder() }
        }
    }

    final class Coordinator: NSObject, UITextViewDelegate {
        var owner: DictationField
        var placement: ComposerDictation.Caret?
        let placeholder = UILabel()
        init(_ owner: DictationField) { self.owner = owner }

        func textViewDidChange(_ view: UITextView) { synchronize(view, changed: true) }
        func textViewDidChangeSelection(_ view: UITextView) { synchronize(view, changed: false) }
        func textViewDidBeginEditing(_ view: UITextView) {
            owner.focused = true
        }
        func textViewDidEndEditing(_ view: UITextView) {
            guard view.window != nil else { return }
            owner.focused = false
            synchronize(view, changed: false)
        }

        private func synchronize(_ view: UITextView, changed: Bool) {
            let voice = owner.voice
            let wasComposing = voice.composing
            voice.editingView = view
            voice.composing = view.markedTextRange != nil
            placeholder.isHidden = !view.text.isEmpty
            guard !voice.composing else { return }
            if changed || wasComposing { owner.text = view.text }
            guard view.text == owner.draft.text else { return }
            voice.selection = .init(range: view.selectedRange, revision: owner.draft.textRevision)
        }
    }

    static func dismantleUIView(_ view: Field, coordinator: Coordinator) {
        view.delegate = nil
        view.voice = nil
        view.setFocus(false)
        let voice = coordinator.owner.voice
        if voice.editingView === view {
            voice.editingView = nil
            voice.composing = false
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIView(context: Context) -> Field {
        let view = Field()
        view.backgroundColor = .clear
        view.font = .preferredFont(forTextStyle: .body)
        view.adjustsFontForContentSizeCategory = true
        view.textContainer.lineFragmentPadding = 0
        view.textContainerInset = .zero
        view.accessibilityLabel = "Message"
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let hint = context.coordinator.placeholder
        hint.text = "Message"
        hint.textColor = .placeholderText
        hint.font = view.font
        hint.adjustsFontForContentSizeCategory = true
        hint.isAccessibilityElement = false
        hint.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(hint)
        NSLayoutConstraint.activate([hint.topAnchor.constraint(equalTo: view.topAnchor),
                                     hint.leadingAnchor.constraint(equalTo: view.leadingAnchor)])
        return view
    }

    func updateUIView(_ view: Field, context: Context) {
        let coordinator = context.coordinator
        coordinator.owner = self
        view.voice = voice
        view.delegate = nil
        defer {
            view.delegate = coordinator
            view.setFocus(focused)
        }
        guard view.markedTextRange == nil, !voice.composing else { return }
        if view.text != text { view.text = text }
        coordinator.placeholder.isHidden = !text.isEmpty
        if let placement = voice.placement, coordinator.placement != placement,
           placement.revision == draft.textRevision, Range(placement.range, in: text) != nil {
            coordinator.placement = placement
            view.selectedRange = placement.range
            view.scrollRangeToVisible(placement.range)
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Field, context: Context) -> CGSize? {
        guard let width = proposal.width, width > 0, let line = uiView.font?.lineHeight else { return nil }
        let measured = uiView.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude)).height
        return CGSize(width: width, height: ceil(min(max(line, measured), line * CGFloat(maxLines))))
    }
}
