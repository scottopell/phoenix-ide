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

/// What a tool sent or returned, as the generic card shows it.
enum ToolRaw {
    case call(JSONValue?)
    case result(JSONValue)

    /// The text: a call's input, or a result's output, its error, or all of it.
    var text: String {
        switch self {
        case .call(let input):
            return input?.compactDescription ?? ""
        case .result(let content):
            return content["content"]?.stringValue
                ?? content["result"]?.stringValue
                ?? content["error"]?.stringValue
                ?? content.compactDescription
        }
    }

    /// At most this much is laid out; the whole is copied.
    static let shownCharacters = 8_000

    /// The part of the text to lay out, and the whole's length when that is not all of it.
    var shown: (text: String, total: Int?) {
        let text = text
        guard text.count > Self.shownCharacters else { return (text, nil) }
        return (String(text.prefix(Self.shownCharacters)), text.count)
    }
}

/// A tool's own card, with what the tool sent or returned under a disclosure: a card
/// can draw less than the generic card would, never keep it from being read.
struct ToolRawDisclosure<Card: View>: View {
    let raw: ToolRaw
    @ViewBuilder let card: () -> Card
    @State private var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            card()
            Button {
                withAnimation(.easeInOut(duration: 0.15)) { open.toggle() }
            } label: {
                Label(open ? "Hide raw" : "Raw", systemImage: open ? "chevron.up" : "curlybraces")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .frame(minHeight: 44)
            }
            .buttonStyle(.borderless)
            .accessibilityLabel(open ? "Hide what the tool sent" : "Show what the tool sent")
            .accessibilityIdentifier("tool.raw.toggle")
            if open {
                let shown = raw.shown
                HStack(alignment: .top, spacing: 4) {
                    ScrollView([.horizontal, .vertical]) {
                        Text(shown.text.isEmpty ? "(empty)" : shown.text)
                            .font(.caption.monospaced())
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 300)
                    ToolCopyButton(label: "Copy what the tool sent", text: raw.text)
                }
                .accessibilityIdentifier("tool.raw.text")
                if let total = shown.total {
                    Text("Showing the first \(ToolRaw.shownCharacters.formatted()) of \(total.formatted()) characters.")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }
}
