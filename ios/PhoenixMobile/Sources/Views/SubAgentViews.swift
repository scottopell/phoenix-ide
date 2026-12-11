import SwiftUI

/// What became of one sub-agent (`SubAgentOutcome`, tagged by `type`).
enum SubAgentOutcome: Equatable {
    case success(String)
    case implicitCompletion(String)
    case budgetExhausted(report: String?)
    case failure(error: String, kind: String?)
    case timedOut
    /// A kind this app does not know yet: shown, not dropped.
    case unknown(String)
}

extension SubAgentOutcome: Decodable {
    private enum Keys: String, CodingKey { case type, result, report, error, error_kind }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: Keys.self)
        let type = try container.decode(String.self, forKey: .type)
        switch type {
        case "success":
            self = .success(try container.decodeIfPresent(String.self, forKey: .result) ?? "")
        case "implicit_completion":
            self = .implicitCompletion(try container.decodeIfPresent(String.self, forKey: .result) ?? "")
        case "budget_exhausted":
            self = .budgetExhausted(report: try container.decodeIfPresent(String.self, forKey: .report))
        case "failure":
            self = .failure(
                error: try container.decodeIfPresent(String.self, forKey: .error) ?? "",
                kind: try? container.decodeIfPresent(String.self, forKey: .error_kind))
        case "timed_out":
            self = .timedOut
        default:
            self = .unknown(type)
        }
    }
}

/// One finished sub-agent of a `spawn_agents` call.
struct SubAgentResult: Decodable, Equatable {
    let agent_id: String
    let child_id: String?
    let task: String
    let outcome: SubAgentOutcome
}

/// A `spawn_agents` result's display data: `{type: "subagent_summary", results}`.
struct SubAgentSummary: Decodable, Equatable {
    let type: String
    let results: [SubAgentResult]

    /// Nil when the data is not a sub-agent summary.
    init?(_ value: JSONValue?) {
        guard let value, let data = try? JSONEncoder().encode(value),
              let decoded = try? JSONDecoder().decode(SubAgentSummary.self, from: data),
              decoded.type == "subagent_summary"
        else { return nil }
        self = decoded
    }
}

/// One task of a `spawn_agents` call.
struct SubAgentTask: Equatable {
    let task: String
    let mode: String?
    let agentType: String?

    /// The tasks of a call's input; nil when it has none.
    static func all(_ input: JSONValue?) -> [SubAgentTask]? {
        guard let tasks = input?["tasks"]?.arrayValue, !tasks.isEmpty else { return nil }
        return tasks.map { task in
            SubAgentTask(
                task: task["task"]?.stringValue ?? "",
                mode: task["mode"]?.stringValue,
                agentType: task["agent_type"]?.stringValue)
        }
    }
}

/// What a `spawn_agents` result shows. Its sub-agents' summary once the server writes
/// it there; before that, and when the server writes the summary elsewhere (as when
/// the call shared a batch with other tools, or was cancelled), the result has no
/// display data, and only says the tasks were started. An error, or other data, is
/// shown as it is.
enum SpawnAgentsResult: Equatable {
    case summary(SubAgentSummary)
    case started([SubAgentTask])
    case asIs

    init(isError: Bool, displayData: JSONValue?, input: JSONValue?) {
        if !isError, let summary = SubAgentSummary(displayData) {
            self = .summary(summary)
        } else if !isError, displayData == nil, let tasks = SubAgentTask.all(input) {
            self = .started(tasks)
        } else {
            self = .asIs
        }
    }
}

extension SubAgentOutcome {
    var label: String {
        switch self {
        case .success: "Completed"
        case .implicitCompletion: "Completed implicitly"
        case .budgetExhausted: "Ran out of turns"
        case .failure: "Failed"
        case .timedOut: "Timed out"
        case .unknown(let type): type
        }
    }

    /// What it said: its result, report or error.
    var detail: String {
        switch self {
        case .success(let text), .implicitCompletion(let text): text
        case .budgetExhausted(let report): report ?? "No progress report was submitted."
        case .failure(let error, _): error
        case .timedOut: "The sub-agent exceeded its time limit."
        case .unknown: ""
        }
    }

    var symbol: String {
        switch self {
        case .success, .implicitCompletion: "checkmark.circle.fill"
        case .budgetExhausted: "hourglass"
        case .failure: "xmark.circle.fill"
        case .timedOut: "clock.badge.exclamationmark"
        case .unknown: "questionmark.circle"
        }
    }

    var color: Color {
        switch self {
        case .success, .implicitCompletion: .green
        case .budgetExhausted, .timedOut: .orange
        case .failure: .red
        case .unknown: .secondary
        }
    }
}

/// A `spawn_agents` call: each task, with its mode and agent type.
struct SpawnAgentsUseCard: View {
    let tasks: [SubAgentTask]
    @RowOpen("spawn") private var expanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Label("\(tasks.count) sub-agent\(tasks.count == 1 ? "" : "s")", systemImage: "person.2")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            ForEach(Array(tasks.enumerated()), id: \.offset) { _, task in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(task.task)
                        .font(.callout)
                        .lineLimit(expanded ? nil : 2)
                    Spacer(minLength: 4)
                    if let tag = [task.agentType, task.mode].compactMap({ $0 }).first {
                        Text(tag)
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
        .accessibilityHint(expanded ? "" : "Shows each task in full")
        .accessibilityIdentifier("tool.subagents.use")
    }
}

/// A `spawn_agents` result: each sub-agent's task, how it ended and what it said.
struct SubAgentSummaryCard: View {
    let summary: SubAgentSummary

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(summary.results.enumerated()), id: \.offset) { _, result in
                SubAgentResultRow(result: result).rowScope("agent:\(result.agent_id)")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.subagents.result")
    }
}

/// One sub-agent's outcome, its detail collapsed to three lines.
struct SubAgentResultRow: View {
    let result: SubAgentResult
    @RowOpen("result") private var expanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: result.outcome.symbol)
                    .foregroundStyle(result.outcome.color)
                Text(result.task)
                    .font(.callout)
                    .lineLimit(expanded ? nil : 2)
            }
            Text(result.outcome.label)
                .font(.caption.weight(.semibold))
                .foregroundStyle(result.outcome.color)
            if !result.outcome.detail.isEmpty {
                Text(result.outcome.detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(expanded ? nil : 3)
                    .toolTextSelectable(result.outcome.detail)
            }
            if expanded, let child = result.child_id {
                SubAgentChildID(id: child)
            }
        }
        .subAgentRow()
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
        .accessibilityHint(expanded ? "" : "Shows its task and what it said in full")
    }
}

/// A sub-agent's own closing call: its result, progress report or error.
struct SubmitUseCard: View {
    let toolName: String
    let block: JSONValue
    @RowOpen("submit") private var expanded: Bool

    private var title: String {
        switch toolName {
        case "submit_result": "Result submitted"
        case "submit_partial": "Progress report"
        default: "Error reported"
        }
    }

    private var text: String {
        let input = block["input"]
        return input?["result"]?.stringValue ?? input?["report"]?.stringValue ?? input?["error"]?.stringValue ?? ""
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Label(title, systemImage: toolName == "submit_error" ? "xmark.octagon" : "paperplane")
                .font(.caption.weight(.semibold))
                .foregroundStyle(toolName == "submit_error" ? .red : .secondary)
            Text(text)
                .font(.callout)
                .lineLimit(expanded ? nil : 6)
                .toolTextSelectable(text)
        }
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
        .accessibilityHint(expanded ? "" : "Shows all of it")
        .accessibilityIdentifier("tool.subagents.submit")
    }
}

/// A `continue_subagent` call: which sub-agent goes on, for how long, and why.
struct ContinueSubagentUseCard: View {
    let block: JSONValue
    @RowOpen("continue") private var expanded: Bool

    /// The call's turns, when they are a whole number above zero. A call the server
    /// rejected keeps what the model sent, which may be neither.
    static func turns(_ input: JSONValue?) -> Int? {
        input?["additional_turns"]?.numberValue.flatMap { Int(exactly: $0) }.flatMap { $0 > 0 ? $0 : nil }
    }

    var body: some View {
        let input = block["input"]
        let turns = Self.turns(input)
        VStack(alignment: .leading, spacing: 3) {
            Label(
                "Continue a sub-agent\(turns.map { " for \($0) more turn\($0 == 1 ? "" : "s")" } ?? "")",
                systemImage: "arrow.clockwise")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            if let instruction = input?["instruction"]?.stringValue, !instruction.isEmpty {
                Text(instruction)
                    .font(.callout)
                    .lineLimit(expanded ? nil : 4)
            }
            if expanded, let child = input?["child_id"]?.stringValue {
                SubAgentChildID(id: child)
            }
        }
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
        .accessibilityHint(expanded ? "" : "Shows which sub-agent it continues")
        .accessibilityIdentifier("tool.subagents.continue")
    }
}

/// A `spawn_agents` result without a summary: each task, as started.
struct SubAgentStartedCard: View {
    let tasks: [SubAgentTask]
    @RowOpen("started") private var expanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(tasks.enumerated()), id: \.offset) { _, task in
                VStack(alignment: .leading, spacing: 3) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Image(systemName: "circle.dotted")
                            .foregroundStyle(.secondary)
                        Text(task.task)
                            .font(.callout)
                            .lineLimit(expanded ? nil : 2)
                    }
                    Text("Started")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                }
                .subAgentRow()
            }
        }
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
        .accessibilityHint(expanded ? "" : "Shows each task in full")
        .accessibilityIdentifier("tool.subagents.started")
    }
}

/// Which sub-agent a continuation is of: the id its spawn's summary gave it.
struct SubAgentChildID: View {
    let id: String

    var body: some View {
        Text("Sub-agent \(id)")
            .font(.caption.monospaced())
            .foregroundStyle(.secondary)
            .toolTextSelectable("Sub-agent \(id)")
            .accessibilityIdentifier("tool.subagents.child")
    }
}

private extension View {
    /// One sub-agent's row: a rounded panel set off from the transcript.
    func subAgentRow() -> some View {
        padding(8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(.secondarySystemBackground))
            .clipShape(RoundedRectangle(cornerRadius: 8))
    }
}
