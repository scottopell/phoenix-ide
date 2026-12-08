import SwiftUI

/// Copies what a tool card shows, such as the lines it read or the diff it applied.
struct ToolCopyButton: View {
    /// Spoken: what is copied.
    let label: String
    let text: String
    /// Copies made: each one bounces the icon, which says it was done.
    @State private var copies = 0

    static func copy(_ text: String) {
        Clipboard.pasteboard.string = text
    }

    var body: some View {
        Button {
            Self.copy(text)
            copies += 1
            AccessibilityNotification.Announcement("Copied").post()
        } label: {
            Image(systemName: "doc.on.doc")
                .symbolEffect(.bounce, value: copies)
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
