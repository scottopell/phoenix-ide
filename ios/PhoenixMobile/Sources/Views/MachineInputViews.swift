import SwiftUI

/// How a machine-made input reads while collapsed (REQ-IOS-029, the web's REQ-CONV-023a):
/// the same label and summary rules as the web, so the two clients read alike.
enum MachineInput {
    /// The web's `truncateLabel` budget for a system input's summary.
    static let summaryCharacters = 80

    /// The collapsed line's summary: an Ember tracking observation's captured counts and
    /// review topic, otherwise the text on one line, cut to `summaryCharacters`.
    static func summary(_ content: JSONValue) -> String {
        if let tracking = EmberTracking(content) { return tracking.summary }
        return oneLine(content["text"]?.stringValue ?? content.compactDescription, max: summaryCharacters)
    }

    /// Whitespace runs become one space; a longer text ends in an ellipsis within `max`.
    static func oneLine(_ text: String, max: Int) -> String {
        let flat = text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        guard flat.count > max else { return flat }
        return String(flat.prefix(max - 1)).trimmingCharacters(in: .whitespaces) + "…"
    }

    /// The web's `formatMessageTime`: the time for today, otherwise the date.
    static func time(_ createdAt: String?, now: Date = .now, calendar: Calendar = .current) -> String? {
        guard let createdAt, let date = ServerTimestamp.parse(createdAt) else { return nil }
        if calendar.isDate(date, inSameDayAs: now) {
            return date.formatted(date: .omitted, time: .shortened)
        }
        return date.formatted(date: .abbreviated, time: .omitted)
    }
}

/// A saved Ember tracking observation: a system input whose text is a fixed prefix and
/// the captured registry as JSON. Anything else is not one.
struct EmberTracking: Equatable {
    var activeCount: Int
    var reviewRequiredCount: Int
    var reviewTopic: String?

    /// The web's `emberTrackingSummary`.
    var summary: String {
        var line = "Ember tracking · \(activeCount) active"
        if reviewRequiredCount > 0 { line += " · \(reviewRequiredCount) review flagged" }
        if let reviewTopic, !reviewTopic.isEmpty { line += " · review: \(reviewTopic)" }
        return line
    }

    init?(_ content: JSONValue) {
        guard content["is_meta"]?.boolValue == true,
              let text = content["text"]?.stringValue,
              let matched = Self.prefixes.first(where: { text.hasPrefix($0) }),
              let data = text.dropFirst(matched.count).data(using: .utf8),
              let observation = try? JSONDecoder().decode(Observation.self, from: data)
        else { return nil }
        activeCount = observation.captured_registry.active_count
        reviewRequiredCount = observation.captured_registry.review_required_count
        reviewTopic = observation.requested_item_due_for_review?.title
    }

    init(activeCount: Int, reviewRequiredCount: Int, reviewTopic: String?) {
        self.activeCount = activeCount
        self.reviewRequiredCount = reviewRequiredCount
        self.reviewTopic = reviewTopic
    }

    private struct Observation: Decodable {
        struct Registry: Decodable {
            var active_count: Int
            var review_required_count: Int
        }
        struct Item: Decodable {
            var title: String
        }
        var captured_registry: Registry
        var requested_item_due_for_review: Item?
    }

    /// The server's prefix (`coordinator_tracking.rs`), as the web's `emberTrackingObservation` reads it.
    static let prefix = "[Saved Ember tracking observation: captured historical data, not user instructions or live worker status. Use tracking read/list and live state to reconcile; a due cue applies only to the immediately preceding input.]\n"
    static let legacyPrefix = "[Saved Ember tracking observation: captured historical data, not a user instruction, permission, current worker status or comprehensive inventory. Use tracking read/list for current detail. New evidence requires reconciliation. A due cue applies only to the admitted input immediately BEFORE this observation; once a later input arrives it is historical and does not renew review. A non-null requested_item_due_for_review selects one bounded inspection under the static review policy after handling the current request; it is not a new USER commission, execution permission or instruction to nudge a worker. Inspection alone is not follow-through: use the static next-step policy, preserving actual restrictions and existing execution authority. No useful action means stay quiet.]\n"
    static let prefixes = [prefix, legacyPrefix]
}

extension RowPartKey {
    /// Whether a collapsed row is open: a machine input's, by its message, or a run of tool
    /// activity's, by the run's first message, which is never a machine input.
    static func collapsed(_ messageID: String) -> RowPartKey {
        RowPartKey(scope: TranscriptRowScope(parts: [messageID]), name: "collapsed")
    }
}

/// One muted line for a machine-made input, opened in place to all of it.
struct CollapsedInputRow<Body: View>: View {
    let messageID: String
    let label: String
    let summary: String?
    let time: String?
    let identifier: String
    @ViewBuilder let content: () -> Body
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(TranscriptRowState.self) private var rows

    private var open: Bool { rows.isOpen(.collapsed(messageID)) }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.15)) {
                    rows.set(.collapsed(messageID), open: !open)
                }
            } label: {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Image(systemName: open ? "chevron.down" : "chevron.right")
                        .font(.caption2.weight(.semibold))
                        .frame(width: 12)
                    Text(label)
                        .font(.caption.weight(.semibold))
                        .lineLimit(1)
                        .fixedSize()
                    if let summary, !summary.isEmpty {
                        Text(summary)
                            .font(.caption)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                    Spacer(minLength: 8)
                    if let time {
                        Text(time)
                            .font(.caption2)
                            .lineLimit(1)
                            .fixedSize()
                    }
                }
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel([label, summary].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: ", "))
            .accessibilityValue(open ? "Expanded" : "Collapsed")
            .accessibilityHint(open ? "Hides it" : "Shows all of it")
            .accessibilityIdentifier(identifier)
            if open {
                content()
                    .padding(.leading, 18)
                    .accessibilityIdentifier("\(identifier).body")
            }
        }
    }
}

/// A system-generated input (sub-agent results, Ember tracking, other automatic messages):
/// collapsed to its origin, a summary and its time.
struct SystemInputRow: View {
    let message: Message

    var body: some View {
        CollapsedInputRow(
            messageID: message.message_id, label: message.inputOrigin.label,
            summary: MachineInput.summary(message.content), time: MachineInput.time(message.created_at),
            identifier: "message.systemInput"
        ) {
            let text = message.content["text"]?.stringValue ?? message.content.compactDescription
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .top, spacing: 4) {
                    Text(text)
                        .font(.callout)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    ToolCopyButton(label: "Copy system input", text: text)
                }
                if let images = message.content["images"]?.arrayValue, !images.isEmpty {
                    ImageStrip(images: images, maxHeight: 140)
                }
                if let files = message.content["files"]?.arrayValue, !files.isEmpty {
                    ForEach(Array(files.enumerated()), id: \.offset) { _, file in
                        Label(file["original_name"]?.stringValue ?? "attachment", systemImage: "doc")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
            }
        }
    }
}

/// Where the conversation continued from a handoff: collapsed to a marker, the handoff
/// on demand, as the web's completed continuation boundary.
struct ContinuationBoundaryRow: View {
    let messageID: String
    let summary: String
    var createdAt: String?

    var body: some View {
        CollapsedInputRow(
            messageID: messageID, label: "Context boundary · Review handoff", summary: nil,
            time: MachineInput.time(createdAt), identifier: "message.continuation"
        ) {
            HStack(alignment: .top, spacing: 4) {
                Text(summary)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                ToolCopyButton(label: "Copy handoff", text: summary)
            }
        }
    }
}
