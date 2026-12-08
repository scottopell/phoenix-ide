import SwiftUI

/// Copies what a tool card shows, such as the lines it read or the diff it applied.
struct ToolCopyButton: View {
    /// Spoken: what is copied.
    let label: String
    let text: String

    static func copy(_ text: String) {
        Clipboard.pasteboard.string = text
    }

    var body: some View {
        Button {
            Self.copy(text)
        } label: {
            Image(systemName: "doc.on.doc")
                .frame(minWidth: 44, minHeight: 44)
        }
        .buttonStyle(.borderless)
        .accessibilityLabel(label)
        .accessibilityIdentifier("tool.copy")
    }
}

extension View {
    /// The text of a tool card's line can be selected, as the generic card's output can.
    func toolTextSelectable() -> some View {
        textSelection(.enabled)
    }
}
