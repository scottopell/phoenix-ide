import SwiftUI

/// Ember's coordination tools, drawn by one card: what each call is about on one line,
/// and its result collapsed.
enum CoordinatorTool {
    /// Where each tool's target is in its input, as dotted paths tried in order; a tool
    /// whose input is a `request` variant names that variant's `op` first.
    static let targetFields: [String: [String]] = [
        "create_conversation": ["request.objective", "request.cwd"],
        "read_conversation": ["conversation_id"],
        "continue_conversation": ["product_conversation_id", "predecessor_transcript_id"],
        "close_conversation": ["request.product_conversation_id", "request.reference"],
        "rename_conversation": ["request.title", "request.reference"],
        "send_conversation_message": ["target"],
        "search_conversations": ["query"],
        "watch_conversation": ["product_conversation_id"],
        "unwatch_conversation": ["product_conversation_id"],
        "list_watched_conversations": [],
        "read_event_evidence": ["event_id"],
        "resolve_reference": ["reference"],
        "read_authority": [],
        "previous_transcripts": ["request.query", "request.product_conversation_id", "request.reference"],
        "query_database": ["sql"],
        "work_scope_load": ["scope_key"],
        "prepare_goal": ["target", "objective", "action.state", "operation"],
        "read_goal": ["minimum_version"],
        "reminders": ["text", "op"],
        "tracking": ["quotation"],
        "read_automatic_continuation": ["target", "product_conversation_id"],
        "slack_gateway_reply": ["text"],
    ]

    /// One line naming what the call is about: only from the fields that name it, never a
    /// value that merely comes first, so a revision or a reason is not taken for a target.
    static func summary(tool: String, input: JSONValue?) -> String {
        guard let input else { return "" }
        let op = input["request"]?["op"]?.stringValue
        for path in targetFields[tool] ?? [] {
            var value: JSONValue? = input
            for key in path.split(separator: ".") { value = value?[String(key)] }
            guard let value, let text = scalar(value), !text.isEmpty else { continue }
            // A message names where it goes, then what it says.
            if tool == "send_conversation_message", let message = input["message"]?.stringValue, !message.isEmpty {
                return MachineInput.oneLine("\(text): \(message)", max: 120)
            }
            let line = path.hasPrefix("request.") ? op.map { "\($0): \(text)" } ?? text : text
            return MachineInput.oneLine(line, max: 120)
        }
        return op ?? ""
    }

    /// A string as it is, a number as written, without trapping on one too big for an integer.
    static func scalar(_ value: JSONValue) -> String? {
        switch value {
        case .string(let text): return text
        case .number(let number): return formatted(number)
        default: return nil
        }
    }

    static func formatted(_ number: Double) -> String {
        guard number.isFinite else { return String(number) }
        return number == number.rounded() && abs(number) < 9.0e15 ? String(Int64(number)) : String(number)
    }

    /// The line a result is summed up by: its status when it says one, else its first line.
    static func resultSummary(_ text: String) -> String {
        if let data = text.data(using: .utf8),
           let value = try? JSONDecoder().decode(JSONValue.self, from: data),
           let status = value["status"]?.stringValue ?? value["outcome"]?.stringValue
        {
            return status.replacingOccurrences(of: "_", with: " ")
        }
        let first = text.split(separator: "\n", omittingEmptySubsequences: true).first.map(String.init) ?? ""
        return MachineInput.oneLine(first, max: 120)
    }
}

/// A coordination call: the tool and what it is about.
struct CoordinatorUseCard: View {
    let block: JSONValue

    var body: some View {
        let name = block["name"]?.stringValue ?? "tool"
        let summary = CoordinatorTool.summary(tool: name, input: block["input"])
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Image(systemName: "point.3.connected.trianglepath.dotted")
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(name)
                .font(.caption.monospaced().bold())
                .lineLimit(1)
                .fixedSize(horizontal: true, vertical: false)
                .layoutPriority(1)
            if !summary.isEmpty {
                Text(summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            Spacer(minLength: 0)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("tool.coordinator.use")
    }
}

/// A coordination result: one line, and the rest on request.
struct CoordinatorResultCard: View {
    let text: String
    @RowOpen("coordinatorResult") private var expanded: Bool

    static let collapsedLines = 6
    /// What is drawn of a result at most, as the generic card's bound.
    static let shownCharacters = 8_000

    /// What an expanded result leaves out, when it leaves anything out.
    static func truncationNotice(_ text: String) -> String? {
        guard text.count > shownCharacters else { return nil }
        return "Showing the first \(shownCharacters.formatted()) of \(text.count.formatted()) characters. Copy takes the whole result."
    }

    var body: some View {
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false)
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "checkmark.circle")
                    .foregroundStyle(.secondary)
                Text(CoordinatorTool.resultSummary(text))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                ToolCopyButton(label: "Copy the result", text: text)
            }
            if expanded {
                Text(String(text.prefix(Self.shownCharacters)))
                    .font(.caption.monospaced())
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(6)
                    .background(Color(.secondarySystemBackground))
                    .clipShape(RoundedRectangle(cornerRadius: 6))
                if let notice = Self.truncationNotice(text) {
                    Text(notice)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("tool.coordinator.truncated")
                }
            }
            // Whenever the line above leaves anything out, the rest is a tap away.
            if CoordinatorTool.resultSummary(text) != text.trimmingCharacters(in: .whitespacesAndNewlines) {
                Button(expanded ? "Show less" : "Show result") {
                    withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                }
                .font(.caption)
                .frame(minHeight: 44)
                .accessibilityIdentifier("tool.coordinator.expand")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.coordinator.result")
    }
}
