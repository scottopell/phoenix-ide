import SwiftUI

/// Renders one authoritative message. Content is polymorphic on the wire
/// (see ui/src/api.ts MessageContent); shapes we don't recognize fall back
/// to a compact JSON rendering rather than disappearing.
///
/// `toolIndex` joins tool result messages to the tool_use block that
/// invoked them (results carry only `tool_use_id`), so ToolResultMessageView
/// can pick a native renderer.
struct MessageView: View {
    let message: Message
    var toolIndex: [String: ToolUseRef] = [:]

    #if DEBUG
    /// The messages drawn since the set was emptied: which rows a scroll reached.
    @MainActor static var drawnForTesting: Set<String> = []
    #endif

    var body: some View {
        #if DEBUG
        let _ = Self.drawnForTesting.insert(message.message_id)
        #endif
        // Recovery markers (dismissed errors, answered questions) persist
        // with display_data.hidden — the web renderer skips them; so do we.
        if message.display_data?["hidden"]?.boolValue == true {
            EmptyView()
        } else {
            typedBody.rowScope(message.message_id)
        }
    }

    @ViewBuilder
    private var typedBody: some View {
        switch message.message_type {
        case "user":
            // Machine-made inputs collapse to one line (REQ-IOS-029); other meta
            // user-role records (approval seeds, branch markers) are Phoenix-authored,
            // and rendering them as the user's own bubble misattributes them.
            if message.inputOrigin == .systemGenerated {
                SystemInputRow(message: message)
            } else if message.content["is_meta"]?.boolValue == true {
                SystemNote(text: noteText, style: .secondary)
            } else {
                UserMessageView(content: message.content, origin: message.inputOrigin)
            }
        case "agent":
            AgentMessageView(messageID: message.message_id, content: message.content)
        case "tool":
            ToolResultMessageView(
                content: message.content, toolUse: invokingToolUse, displayData: message.display_data,
                origin: ToolResultOrigin(messageID: message.message_id, conversationID: message.conversation_id))
        case "error":
            SystemNote(text: noteText, style: .red)
        case "skill":
            // Payload is {trigger, name, body} where body is the expanded
            // prompt — show the trigger, not the expansion.
            SkillRow(content: message.content, origin: message.inputOrigin)
        case "continuation":
            // The web draws nothing for a continuation without its summary.
            if let summary = message.content["summary"]?.stringValue, !summary.isEmpty {
                ContinuationBoundaryRow(messageID: message.message_id, summary: summary, createdAt: message.created_at)
            }
        case "system":
            if message.display_data?["productHistoricalHandoff"] != nil,
               let text = message.content["text"]?.stringValue, !text.isEmpty {
                ContinuationBoundaryRow(messageID: message.message_id, summary: text, createdAt: message.created_at)
            } else {
                SystemNote(text: noteText, style: .secondary)
            }
        default:
            SystemNote(text: noteText, style: .secondary)
        }
    }

    private var invokingToolUse: ToolUseRef? {
        message.content["tool_use_id"]?.stringValue.flatMap { toolIndex[$0] }
    }

    private var noteText: String {
        Self.noteText(messageType: message.message_type, content: message.content)
    }

    nonisolated static func noteText(messageType: String, content: JSONValue) -> String {
        let typedText: String?
        switch messageType {
        case "continuation":
            typedText = content["summary"]?.stringValue
        case "skill":
            typedText = content["trigger"]?.stringValue
                ?? content["name"]?.stringValue
        case "error":
            typedText = content["message"]?.stringValue
        default:
            typedText = nil
        }
        return typedText
            ?? content.stringValue
            ?? content["text"]?.stringValue
            ?? content.compactDescription
    }
}

private struct SourceServerURLKey: EnvironmentKey { static let defaultValue = "" }
extension EnvironmentValues {
    var sourceServerURL: String {
        get { self[SourceServerURLKey.self] }
        set { self[SourceServerURLKey.self] = newValue }
    }
}

struct InputOriginHeader: View {
    @Environment(\.sourceServerURL) private var serverURL
    let origin: InputOrigin
    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(origin.label).textSelection(.enabled)
            if let url = origin.slackSourceURL(serverURL: serverURL) {
                Link("Open Slack source", destination: url)
            }
            if let url = origin.sourceCallURL(serverURL: serverURL) {
                Link("Open originating send call", destination: url)
            } else if origin.sourceCallUnavailable {
                Text("Original send call unavailable (not recorded)")
                if let url = origin.sourceTranscriptURL(serverURL: serverURL) {
                    Link("Open recorded source transcript", destination: url)
                }
            }
        }.font(.caption).foregroundStyle(.secondary)
    }
}

/// A skill invocation shows its trigger without exposing the expanded prompt.
struct SkillRow: View {
    let content: JSONValue
    let origin: InputOrigin

    var body: some View {
        HStack {
            if origin.isUserApiInput { Spacer(minLength: 40) }
            VStack(alignment: origin.isUserApiInput ? .trailing : .leading, spacing: 4) {
                InputOriginHeader(origin: origin)
                Label(trigger, systemImage: "wand.and.stars")
                    .font(.callout.monospaced())
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Color.accentColor.opacity(0.15))
                    .clipShape(Capsule())
                if let files = content["files"]?.arrayValue {
                    ForEach(Array(files.enumerated()), id: \.offset) { _, file in
                        Label(
                            file["original_name"]?.stringValue ?? "attachment",
                            systemImage: "doc")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
            if !origin.isUserApiInput { Spacer(minLength: 40) }
        }
    }

    private var trigger: String {
        content["trigger"]?.stringValue
            ?? content["name"]?.stringValue.map { "/\($0)" }
            ?? "skill"
    }
}

struct UserMessageView: View {
    let content: JSONValue
    let origin: InputOrigin
    @Environment(\.dynamicTypeSize) private var size
    @Environment(\.legibilityWeight) private var legibility
    @Environment(\.displayScale) private var scale

    /// What one text of the whole message puts between a paragraph's last line and the
    /// next one's first, beyond the separate texts' heights. A text's lines are spaced by
    /// the font's line height plus its leading; its first line is the line height alone,
    /// rounded up to the pixel grid.
    private var paragraphGap: CGFloat {
        var traits = UITraitCollection(preferredContentSizeCategory: UIContentSizeCategory(size))
        if legibility == .bold { traits = UITraitCollection(traitsFrom: [traits, UITraitCollection(legibilityWeight: .bold)]) }
        let font = UIFont.preferredFont(forTextStyle: .body, compatibleWith: traits)
        let pixels = max(scale, 1)
        return font.lineHeight + font.leading - (font.lineHeight * pixels).rounded(.up) / pixels
    }

    var body: some View {
        HStack {
            if origin.isUserApiInput { Spacer(minLength: 40) }
            VStack(alignment: origin.isUserApiInput ? .trailing : .leading, spacing: 4) {
                InputOriginHeader(origin: origin)
                VStack(alignment: .leading, spacing: paragraphGap) {
                    let paragraphs = Self.paragraphs(content["text"]?.stringValue ?? content.compactDescription)
                    ForEach(Array(paragraphs.enumerated()), id: \.offset) { index, paragraph in
                        // The blank line after a paragraph is drawn as its own last line, as
                        // one Text of the whole message draws it.
                        Text(index < paragraphs.count - 1 ? paragraph + "\n" : paragraph)
                            .accessibilityLabel(paragraph)
                            // The message's element is its first paragraph: one per bubble.
                            .accessibilityIdentifier(index > 0 ? "" : origin.isUserApiInput ? "message.user" : "message.input")
                    }
                }
                .font(.body)
                .padding(10)
                .background(origin.isUserApiInput ? Color.accentColor : Color.secondary.opacity(0.12))
                .foregroundStyle(origin.isUserApiInput ? Color.white : Color.primary)
                .clipShape(RoundedRectangle(cornerRadius: 12))
                if let images = content["images"]?.arrayValue, !images.isEmpty {
                    ImageStrip(images: images, maxHeight: 140)
                }
                // File attachments exist on the record even though this
                // client can't open them — hiding them would silently
                // misrepresent the cached message.
                if let files = content["files"]?.arrayValue, !files.isEmpty {
                    ForEach(Array(files.enumerated()), id: \.offset) { _, file in
                        Label(
                            file["original_name"]?.stringValue ?? "attachment",
                            systemImage: "doc")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
            if !origin.isUserApiInput { Spacer(minLength: 40) }
        }
        .accessibilityElement(children: .contain)
    }

    /// The message's paragraphs, split at blank lines, a CRLF line end read as a newline:
    /// each is its own text, so VoiceOver moves through a long message a paragraph at a time.
    static func paragraphs(_ text: String) -> [String] {
        text.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: "\n\n")
    }
}

/// Agent content is a block array: text blocks render as prose, tool_use
/// blocks as collapsed cards.
struct AgentMessageView: View {
    let messageID: String
    let content: JSONValue
    /// The tool calls are drawn by the turn's chips instead (REQ-IOS-030); `think` stays.
    var hidesToolCalls = false

    @Environment(\.isInTranscript) private var isInTranscript

    /// The message's text blocks by their position in the content array.
    private var markdown: [Int: MarkdownContent] {
        Dictionary(uniqueKeysWithValues: MarkdownMessage.contents(Self.texts(content)).map {
            ($0.ordinal, $0)
        })
    }

    /// Only these are Markdown, and counted by `block_index`.
    static func texts(_ content: JSONValue) -> [(ordinal: Int, source: String)] {
        guard let blocks = content.arrayValue else {
            return content.stringValue.map { [(0, $0)] } ?? []
        }
        return blocks.enumerated().compactMap { ordinal, block in
            guard block["type"]?.stringValue == "text",
                  let text = block["text"]?.stringValue, !text.isEmpty
            else { return nil }
            return (ordinal, text)
        }
    }

    var body: some View {
        let markdown = markdown
        VStack(alignment: .leading, spacing: 6) {
            if let blocks = content.arrayValue {
                ForEach(Array(blocks.enumerated()), id: \.offset) { ordinal, block in
                    blockView(block, markdown: markdown[ordinal])
                }
            } else if let text = markdown[0] {
                proseView(text)
            } else {
                Text(content.compactDescription)
                    .font(.body)
                    .textSelection(.enabled)
                    .modifier(AgentBubble())
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.markdownMessageID, messageID)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("message.agent")
    }

    @ViewBuilder
    private func blockView(_ block: JSONValue, markdown: MarkdownContent?) -> some View {
        switch block["type"]?.stringValue {
        case "text":
            if let markdown { proseView(markdown) }
        case "tool_use":
            if !(hidesToolCalls && block["name"]?.stringValue != "think") {
                ToolUseBlockView(block: block, messageID: messageID)  // dispatches to native renderers
            }
        case "thinking", "redacted_thinking":
            // Deliberately suppressed: interleaved reasoning is rendered via
            // the think tool card, not raw thinking blocks.
            EmptyView()
        default:
            // Unknown block type (e.g. a newer server): degrade visibly to
            // compact JSON, never silently drop (REQ-IOS-010).
            Text(block.compactDescription)
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(4)
        }
    }

    /// Whether a block of a message's content is drawn, text or not.
    static func draws(_ block: JSONValue, hidesToolCalls: Bool) -> Bool {
        switch block["type"]?.stringValue {
        case "text": !(block["text"]?.stringValue ?? "").isEmpty
        case "tool_use": !(hidesToolCalls && block["name"]?.stringValue != "think")
        case "thinking", "redacted_thinking": false
        default: true
        }
    }

    private func proseView(_ content: MarkdownContent) -> some View {
        MarkdownView(content: content).modifier(AgentBubble())
            .environment(\.transcriptSelects, isInTranscript)
    }
}

/// The box around an agent's text, finished or streaming.
struct AgentBubble: ViewModifier {
    func body(content: Content) -> some View {
        content
            .padding(10)
            .background(Color(.secondarySystemBackground))
            .clipShape(RoundedRectangle(cornerRadius: 12))
    }
}

/// Fallback tool invocation card for tools without a native renderer (see
/// ToolViews.swift for the dispatch pattern): name + one-line input summary,
/// expandable to the full input.
struct GenericToolUseCard: View {
    let block: JSONValue
    /// A tool the app does not know: badged, so it is not taken for one drawn on purpose.
    var unknown: ToolIdentity?
    @RowOpen("genericUse") private var expanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let unknown {
                UnknownToolBadge(identity: unknown)
            }
            Button {
                withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "wrench.and.screwdriver")
                        .font(.caption)
                    Text(block["name"]?.stringValue ?? "tool")
                        .font(.caption.monospaced().bold())
                    Text(summary)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer()
                    Image(systemName: expanded ? "chevron.up" : "chevron.down")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            .buttonStyle(.plain)
            if expanded {
                ScrollView(.horizontal) {
                    Text(inputDetail)
                        .font(.caption.monospaced())
                        .textSelection(.enabled)
                }
            }
        }
        .padding(8)
        .background(Color(.tertiarySystemBackground))
        .overlay(
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityIdentifier("tool.genericUse")
    }

    private var summary: String {
        // Bash tool_use blocks carry a server-cleaned display command.
        if let display = block["display"]?.stringValue { return display }
        if let input = block["input"] {
            if let cmd = input["cmd"]?.stringValue ?? input["command"]?.stringValue {
                return cmd
            }
            return input.compactDescription
        }
        return ""
    }

    private var inputDetail: String {
        block["input"]?.compactDescription ?? ""
    }
}

/// Fallback tool result card for tools without a native renderer: status
/// line + collapsible output, error-tinted on failure.
struct GenericToolResultCard: View {
    let content: JSONValue
    /// The result of a tool the app does not know: badged as its call is.
    var unknown: ToolIdentity?
    @RowOpen("genericResult") private var expanded: Bool

    /// At most this much of a result is laid out: the whole is copied.
    /// As much as the raw view lays out (`ToolRaw.shownCharacters`).
    static let shownCharacters = ToolRaw.shownCharacters

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let unknown {
                UnknownToolBadge(identity: unknown)
            }
            Button {
                withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: isError ? "xmark.circle.fill" : "checkmark.circle.fill")
                        .font(.caption)
                        .foregroundStyle(isError ? .red : .green)
                    Text(isError ? "tool failed" : "tool result")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Text(firstLine)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer()
                    Image(systemName: expanded ? "chevron.up" : "chevron.down")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            .buttonStyle(.plain)
            .accessibilityValue(expanded ? "Expanded" : "Collapsed")
            // Typed image payloads (screenshots, read_image) render even
            // while collapsed — the image usually IS the result.
            if let images = content["images"]?.arrayValue, !images.isEmpty {
                ImageStrip(images: images)
            }
            if expanded {
                let shown = Self.shown(output)
                ScrollView([.horizontal, .vertical]) {
                    Text(output.isEmpty ? "(no output)" : shown.text)
                        .font(.caption.monospaced())
                        .textSelection(.enabled)
                }
                .frame(maxHeight: 300)
                if let total = shown.total {
                    HStack(spacing: 4) {
                        Text("Showing the first \(Self.shownCharacters.formatted()) of \(total.formatted()) characters.")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                        Spacer(minLength: 0)
                        ToolCopyButton(label: "Copy the whole result", text: output)
                    }
                }
            }
        }
        .padding(8)
        .background(isError ? Color.red.opacity(0.08) : Color(.tertiarySystemBackground))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityIdentifier("tool.genericResult")
    }

    private var isError: Bool {
        content["is_error"]?.boolValue ?? (content["error"] != nil && content["error"] != .null)
    }

    private var output: String {
        content["content"]?.stringValue
            ?? content["result"]?.stringValue
            ?? content["error"]?.stringValue
            ?? content.compactDescription
    }

    private var firstLine: String {
        output.split(separator: "\n", maxSplits: 1).first.map(String.init) ?? ""
    }

    /// The part of `output` to lay out, and its whole length when that is not all of it.
    static func shown(_ output: String) -> (text: String, total: Int?) {
        guard output.count > shownCharacters else { return (output, nil) }
        return (String(output.prefix(shownCharacters)), output.count)
    }
}

struct SystemNote: View {
    let text: String
    let style: Color

    init(text: String, style: Color) {
        self.text = text
        self.style = style
    }

    var body: some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(style)
            .frame(maxWidth: .infinity, alignment: .center)
            .padding(.vertical, 2)
    }
}
