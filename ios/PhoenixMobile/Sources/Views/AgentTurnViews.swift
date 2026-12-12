import SwiftUI

/// An agent message with prose and tool calls (REQ-IOS-030): its prose, then a chip for each
/// call; a chip opens that call's card and result in place.
struct AgentTurnRow: View {
    let turn: AgentTurn
    let toolIndex: [String: ToolUseRef]

    // As `MessageView` scopes a message's rows: a call id reused in another turn keeps its
    // own disclosure state, and the open chip is the turn's own.
    var body: some View {
        AgentTurnContent(turn: turn, toolIndex: toolIndex).rowScope(turn.agent.message_id)
    }
}

private struct AgentTurnContent: View {
    let turn: AgentTurn
    let toolIndex: [String: ToolUseRef]
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    /// The call whose card and result are open: one per turn at most.
    @RowSelection("toolChip") private var selection: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            AgentMessageView(messageID: turn.agent.message_id, content: turn.agent.content, hidesToolCalls: true)
            ForEach(turn.asides, id: \.message_id) { aside in
                ToolResultMessageView(
                    content: aside.content, toolUse: aside.content["tool_use_id"]?.stringValue.flatMap { toolIndex[$0] },
                    displayData: aside.display_data,
                    origin: ToolResultOrigin(messageID: aside.message_id, conversationID: aside.conversation_id))
                    .rowScope(aside.message_id)
            }
            ChipFlow(spacing: 6) {
                ForEach(turn.calls, id: \.id) { call in
                    chip(call)
                }
            }
            if let selection, let call = turn.calls.first(where: { $0.id == selection }) {
                VStack(alignment: .leading, spacing: 6) {
                    ToolUseBlockView(block: call.block, messageID: turn.agent.message_id)
                    if let result = turn.results[call.id] {
                        ToolResultMessageView(
                            content: result.content, toolUse: toolIndex[call.id], displayData: result.display_data,
                            origin: ToolResultOrigin(messageID: result.message_id, conversationID: result.conversation_id))
                    }
                }
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier("transcript.toolChip.opened")
            }
        }
    }

    @ViewBuilder
    private func chip(_ call: (id: String, name: String, block: JSONValue)) -> some View {
        let open = selection == call.id
        let toggle = {
            withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.15)) {
                selection = open ? nil : call.id
            }
        }
        if call.name == "bash" {
            BashChip(block: call.block, result: turn.shownResult(call.id), lines: turn.tail(call.id),
                     outcome: turn.outcome(call.id), open: open, action: toggle)
        } else {
            ToolChip(name: call.name, summary: ToolChip.summary(call.block["input"]), outcome: turn.outcome(call.id), open: open, action: toggle)
        }
    }
}

/// A call as one small chip: its tool, what it was given, and how it ended.
struct ToolChip: View {
    let name: String
    let summary: String
    let outcome: ToolOutcome
    let open: Bool
    let action: () -> Void

    /// What distinguishes one call from another: a path, a command, a pattern, else the
    /// first plain value, on one line.
    static func summary(_ input: JSONValue?) -> String {
        guard let input else { return "no input" }
        for key in ["path", "file_path", "cmd", "command", "pattern", "query", "url"] {
            if let value = input[key]?.stringValue, !value.isEmpty { return MachineInput.oneLine(value, max: 40) }
        }
        // spawn_agents: the first task, and how many more.
        if let tasks = SubAgentTask.all(input), let first = tasks.first {
            let line = MachineInput.oneLine(first.task, max: 40)
            return tasks.count > 1 ? "\(line) +\(tasks.count - 1)" : line
        }
        if let value = firstString(input) { return MachineInput.oneLine(value, max: 40) }
        if case .object(let fields) = input, !fields.isEmpty {
            return fields.count == 1 ? "1 field" : "\(fields.count) fields"
        }
        return "no input"
    }

    /// The first non-empty string, depth first, an object's fields by name.
    private static func firstString(_ value: JSONValue) -> String? {
        switch value {
        case .string(let text): return text.isEmpty ? nil : text
        case .array(let items): return items.lazy.compactMap(firstString).first
        case .object(let fields): return fields.keys.sorted().lazy.compactMap { fields[$0].flatMap(firstString) }.first
        default: return nil
        }
    }

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                OutcomeMark(outcome: outcome)
                Text(name).font(.caption.weight(.semibold))
                if !summary.isEmpty {
                    Text(summary).font(.caption.monospaced()).lineLimit(1).truncationMode(.middle)
                }
            }
            .padding(.horizontal, 10)
            .frame(minHeight: 44)
            .background(open ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.12), in: Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityLabel([name, summary, outcome.spoken].filter { !$0.isEmpty }.joined(separator: ", "))
        .accessibilityValue(open ? "Opened" : "")
        .accessibilityAddTraits(open ? .isSelected : [])
        .accessibilityIdentifier("transcript.toolChip")
    }
}

/// A bash call as a wide chip: its command, how it ended and how long it took, and the last
/// lines of its output.
struct BashChip: View {
    let block: JSONValue
    let result: Message?
    /// The command's last output lines across its observations, when its turn knows them.
    var lines: [String]? = nil
    let outcome: ToolOutcome
    let open: Bool
    let action: () -> Void

    static let tailLines = BashOutcome.tailLines

    private var bash: BashResult? { result?.content["content"]?.stringValue.flatMap { BashResult(resultText: $0) } }

    var command: String {
        if let display = block["display"]?.stringValue, !display.isEmpty { return display }
        let input = block["input"]
        let request = input?["request"] ?? input
        let op = request?["op"]?.stringValue ?? "run"
        if op == "run" { return request?["cmd"]?.stringValue ?? "" }
        return "\(op) \(request?["handle"]?.stringValue ?? "")"
    }

    var status: String {
        switch outcome {
        case .underWay: return "running"
        case .failed:
            if let code = bash?.exitCode { return "exited \(code)" }
            if bash?.status == "killed" || bash?.finalCause == "killed" { return "killed" }
            return "failed"
        case .done:
            if let code = bash?.exitCode { return "exited \(code)" }
            return "done"
        }
    }

    var duration: String? {
        // A command still running reports how long it was waited on, as the server sends it.
        guard let ms = bash?.durationMs ?? bash?.waitedMs else { return nil }
        return ms < 1_000 ? "\(Int(ms)) ms" : String(format: "%.1f s", ms / 1_000)
    }

    var tail: [Substring] {
        if let lines { return lines.map { Substring($0) } }
        guard let text = bash?.outputText ?? result?.content["content"]?.stringValue else { return [] }
        return BashOutcome.lastLines(text).map { Substring($0) }
    }

    /// What VoiceOver reads: the command, how it ended and how long it took, then the
    /// output lines the chip shows.
    var spoken: String {
        let head = ["bash", command, [status, duration].compactMap { $0 }.joined(separator: ", ")].joined(separator: ", ")
        let lines = tail.map(String.init).filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
        return lines.isEmpty ? head : head + ". " + lines.joined(separator: "\n")
    }

    var body: some View {
        Button(action: action) {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    OutcomeMark(outcome: outcome)
                    Text("$ \(command)").font(.caption.monospaced()).lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 6)
                    Text([status, duration].compactMap { $0 }.joined(separator: " · "))
                        .font(.caption2)
                        .foregroundStyle(outcome == .failed ? .red : .secondary)
                }
                ForEach(Array(tail.enumerated()), id: \.offset) { _, line in
                    Text(String(line)).font(.caption2.monospaced()).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            .padding(8)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .background(open ? Color.accentColor.opacity(0.18) : Color.secondary.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(spoken)
        .accessibilityValue(open ? "Opened" : "")
        .accessibilityAddTraits(open ? .isSelected : [])
        .accessibilityIdentifier("transcript.bashChip")
    }
}

/// Done, failed or under way, as a small mark.
struct OutcomeMark: View {
    let outcome: ToolOutcome

    var body: some View {
        switch outcome {
        case .done: Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
        case .failed: Image(systemName: "xmark.circle.fill").foregroundStyle(.red)
        case .underWay: ProgressView().controlSize(.mini)
        }
    }
}

extension ToolOutcome {
    var spoken: String {
        switch self {
        case .done: "done"
        case .failed: "failed"
        case .underWay: "under way"
        }
    }
}

/// Chips left to right, wrapping onto the next line; a chip wider than the line takes the line.
struct ChipFlow: Layout {
    var spacing: CGFloat = 6

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        return place(subviews, width: width).size
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for (subview, frame) in zip(subviews, place(subviews, width: bounds.width).frames) {
            subview.place(at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                          proposal: ProposedViewSize(frame.size))
        }
    }

    private func place(_ subviews: Subviews, width: CGFloat) -> (frames: [CGRect], size: CGSize) {
        var frames: [CGRect] = []
        var x: CGFloat = 0, y: CGFloat = 0, line: CGFloat = 0, widest: CGFloat = 0
        for subview in subviews {
            var size = subview.sizeThatFits(ProposedViewSize(width: width, height: nil))
            size.width = min(size.width, width)
            if x > 0, x + size.width > width {
                x = 0
                y += line + spacing
                line = 0
            }
            frames.append(CGRect(origin: CGPoint(x: x, y: y), size: size))
            x += size.width + spacing
            line = max(line, size.height)
            widest = max(widest, x - spacing)
        }
        return (frames, CGSize(width: width.isFinite ? width : widest, height: y + line))
    }
}

extension RowPartKey {
    /// Which of a turn's calls is open, by the turn's agent message.
    static func turnCall(_ agentMessageID: String) -> RowPartKey {
        RowPartKey(scope: TranscriptRowScope(parts: [agentMessageID]), name: "toolChip")
    }
}
