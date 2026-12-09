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
    /// Text inside a tool's own card: a long press on it offers Copy for this text,
    /// as selection does elsewhere, beside the card's Show raw and Copy raw.
    func toolTextSelectable(_ text: String) -> some View {
        modifier(ToolSelectableText(text: text))
    }
}

/// Text inside a card of its own. The card's long-press menu would take the press from
/// the text's selection, so the text carries a menu of its own with both.
private struct ToolSelectableText: ViewModifier {
    let text: String
    @Environment(\.toolRawMenu) private var raw

    func body(content: Content) -> some View {
        content
            .textSelection(.enabled)
            .contextMenu {
                Button("Copy", systemImage: "doc.on.doc") { ToolCopyButton.copy(text) }
                if let raw { ToolRawMenuItems(menu: raw) }
            }
            .modifier(ToolRawAccessibilityActions(menu: raw))
    }
}

/// What a card of its own offers on a long press: its raw call or result.
struct ToolRawMenuActions {
    let raw: ToolRaw
    let show: () -> Void
}

private struct ToolRawMenuKey: EnvironmentKey {
    static let defaultValue: ToolRawMenuActions? = nil
}

extension EnvironmentValues {
    var toolRawMenu: ToolRawMenuActions? {
        get { self[ToolRawMenuKey.self] }
        set { self[ToolRawMenuKey.self] = newValue }
    }
}

/// The raw call or result as VoiceOver actions: on the card, which reaches a card drawn
/// as one element, and on each text in it, which reaches a card of several.
private struct ToolRawAccessibilityActions: ViewModifier {
    let menu: ToolRawMenuActions?

    func body(content: Content) -> some View {
        if let menu {
            content
                .accessibilityAction(named: "Show raw") { menu.show() }
                .accessibilityAction(named: "Copy raw") {
                    ToolCopyButton.copy(menu.raw.text)
                    AccessibilityNotification.Announcement("Copied").post()
                }
        } else {
            content
        }
    }
}

private struct ToolRawMenuItems: View {
    let menu: ToolRawMenuActions

    var body: some View {
        Button("Show raw", systemImage: "curlybraces") { menu.show() }
        Button("Copy raw", systemImage: "doc.on.doc") { ToolCopyButton.copy(menu.raw.text) }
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

    var title: String {
        switch self {
        case .call: return "Raw call"
        case .result: return "Raw result"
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

/// How a tool call or result is drawn. A card of its own always carries what the
/// tool sent or returned, which `ToolRawMenu` offers on a long press.
enum ToolDrawing<Card> {
    case hidden
    case generic
    case own(Card, raw: ToolRaw)
}

/// A tool's own card, with what the tool sent or returned a long press away: a card
/// can draw less than the generic card would, never keep it from being read.
struct ToolRawMenu<Card: View>: View {
    let raw: ToolRaw
    @ViewBuilder let card: () -> Card
    @State private var showing = false

    var body: some View {
        let menu = ToolRawMenuActions(raw: raw, show: { showing = true })
        card()
            .environment(\.toolRawMenu, menu)
            .contextMenu { ToolRawMenuItems(menu: menu) }
            .modifier(ToolRawAccessibilityActions(menu: menu))
            .sheet(isPresented: $showing) { ToolRawSheet(raw: raw) }
    }
}

/// What a tool sent or returned, as the generic card shows it, selectable and copyable.
struct ToolRawSheet: View {
    let raw: ToolRaw
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let shown = raw.shown
        NavigationStack {
            ScrollView([.horizontal, .vertical]) {
                VStack(alignment: .leading, spacing: 8) {
                    Text(shown.text.isEmpty ? "(empty)" : shown.text)
                        .font(.caption.monospaced())
                        .textSelection(.enabled)
                        .accessibilityIdentifier("tool.raw.text")
                    if let total = shown.total {
                        Text("Showing the first \(ToolRaw.shownCharacters.formatted()) of \(total.formatted()) characters.")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding()
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .navigationTitle(raw.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    ToolCopyButton(label: "Copy raw", text: raw.text)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }.accessibilityIdentifier("tool.raw.done")
                }
            }
        }
    }
}
