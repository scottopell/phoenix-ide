import SwiftUI

/// Ember's coordination tools, drawn by one card: what each call is about on one line,
/// and its result collapsed.
enum CoordinatorTool {
    /// The fields that name each tool's target, in the order they are looked for.
    static let targetFields: [String: [String]] = [
        "create_conversation": ["objective", "request", "workspace"],
        "read_conversation": ["conversation_id"],
        "continue_conversation": ["product_conversation_id", "predecessor_transcript_id"],
        "close_conversation": ["request", "product_conversation_id"],
        "rename_conversation": ["title", "new_title", "product_conversation_id"],
        "send_conversation_message": ["target"],
        "search_conversations": ["query"],
        "watch_conversation": ["product_conversation_id"],
        "unwatch_conversation": ["product_conversation_id"],
        "list_watched_conversations": [],
        "read_event_evidence": ["event_id"],
        "resolve_reference": ["reference"],
        "read_authority": [],
        "previous_transcripts": ["request"],
        "query_database": ["sql"],
        "work_scope_load": ["scope_key"],
        "prepare_goal": ["operation", "action"],
        "read_goal": ["minimum_version"],
        "reminders": ["text", "op"],
        "tracking": ["quotation"],
        "read_automatic_continuation": ["target", "product_conversation_id"],
        "slack_gateway_reply": ["text"],
    ]

    /// One line naming what the call is about; empty for a call about nothing in particular.
    static func summary(tool: String, input: JSONValue?) -> String {
        guard let input else { return "" }
        for field in targetFields[tool] ?? [] {
            if let value = input[field], let text = firstString(value), !text.isEmpty {
                // A message names where it goes, then what it says.
                if tool == "send_conversation_message", let message = input["message"]?.stringValue, !message.isEmpty {
                    return MachineInput.oneLine("\(text): \(message)", max: 120)
                }
                return MachineInput.oneLine(text, max: 120)
            }
        }
        return (targetFields[tool]?.isEmpty ?? true) ? "" : (firstString(input).map { MachineInput.oneLine($0, max: 120) } ?? "")
    }

    /// The first non-empty string, depth first, an object's fields by name.
    static func firstString(_ value: JSONValue) -> String? {
        switch value {
        case .string(let text): return text.isEmpty ? nil : text
        case .number(let number): return number == number.rounded() ? String(Int64(number)) : String(number)
        case .array(let items): return items.lazy.compactMap(firstString).first
        case .object(let fields): return fields.keys.sorted().lazy.compactMap { fields[$0].flatMap(firstString) }.first
        default: return nil
        }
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
            }
            if lines.count > 1 || text.count > 120 {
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
