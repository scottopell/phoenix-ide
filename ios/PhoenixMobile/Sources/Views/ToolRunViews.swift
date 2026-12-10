import SwiftUI

/// Whether runs of tool activity are drawn as one summary row (REQ-IOS-030). One switch for
/// the whole app, in Settings.
enum CompactToolActivity {
    static let key = "transcript.compactToolActivity"
    /// The default until the reader chooses.
    static let defaultOn = true
}

/// What the transcript draws as one row: a message, or a run of tool calls and their results.
enum TranscriptUnit: Identifiable {
    case message(Message)
    case toolRun(ToolRun)
    case agentTurn(AgentTurn)

    /// The first message's: what a jump to any of its messages scrolls to.
    var id: String {
        switch self {
        case .message(let message): message.message_id
        case .toolRun(let run): run.id
        case .agentTurn(let turn): turn.agent.message_id
        }
    }

    func contains(_ messageID: String) -> Bool {
        switch self {
        case .message(let message): message.message_id == messageID
        case .toolRun(let run): run.messages.contains { $0.message_id == messageID }
        case .agentTurn(let turn): turn.agent.message_id == messageID || turn.results.values.contains { $0.message_id == messageID }
        }
    }

    /// Messages in order, a run of tool activity as one unit. A run is consecutive agent
    /// messages that are only tool calls, `think` aside, with their results; it is one unit
    /// once it has at least two calls and every call has its result. A run still waiting
    /// for a result is drawn message by message, so what is under way stays in view.
    static func build(_ messages: [Message], compact: Bool) -> [TranscriptUnit] {
        guard compact else { return messages.map { .message($0) } }
        var units: [TranscriptUnit] = []
        var pending: [Message] = []
        var calls: [(id: String, name: String)] = []
        func flush() {
            let run = ToolRun(messages: pending, calls: calls)
            if calls.count >= 2, run.isComplete {
                units.append(.toolRun(run))
            } else {
                units += pending.map { .message($0) }
            }
            pending = []
            calls = []
        }
        var turn: AgentTurn?
        func closeTurn() {
            if let open = turn { units.append(.agentTurn(open)) }
            turn = nil
        }
        for message in messages {
            let resultID = message.message_type == "tool" ? message.content["tool_use_id"]?.stringValue : nil
            if let id = resultID, turn?.calls.contains(where: { $0.id == id }) == true {
                turn?.results[id] = message
            } else if let uses = toolOnlyCalls(message) {
                closeTurn()
                pending.append(message)
                calls += uses
            } else if let id = resultID, calls.contains(where: { $0.id == id }) {
                pending.append(message)
            } else if let started = AgentTurn(message) {
                flush()
                closeTurn()
                turn = started
            } else {
                flush()
                closeTurn()
                units.append(.message(message))
            }
        }
        flush()
        closeTurn()
        return units
    }

    /// The calls of an agent message that is nothing but tool calls, `think` excepted.
    private static func toolOnlyCalls(_ message: Message) -> [(id: String, name: String)]? {
        guard message.message_type == "agent", let blocks = message.content.arrayValue, !blocks.isEmpty else { return nil }
        var calls: [(id: String, name: String)] = []
        for block in blocks {
            guard block["type"]?.stringValue == "tool_use", let name = block["name"]?.stringValue, name != "think",
                  let id = block["id"]?.stringValue
            else { return nil }
            calls.append((id, name))
        }
        return calls
    }
}

/// How a call ended, from its result: under way while it has none or a bash command is
/// still running; failed when the result is marked an error or a bash command exited
/// non-zero or was killed, which the server returns without the mark (`BashResult.isFailure`).
enum ToolOutcome: Equatable {
    case underWay
    case done
    case failed

    init(name: String, result: Message?) {
        guard let result else { self = .underWay; return }
        let bash = name == "bash" ? result.content["content"]?.stringValue.flatMap { BashResult(resultText: $0) } : nil
        if bash?.isInFlight == true { self = .underWay; return }
        let marked = result.content["is_error"]?.boolValue
            ?? (result.content["error"] != nil && result.content["error"] != .null)
        self = marked || (bash?.isFailure ?? false) ? .failed : .done
    }
}

/// An agent message with prose and tool calls, and the calls' results.
struct AgentTurn {
    let agent: Message
    let calls: [(id: String, name: String, block: JSONValue)]
    var results: [String: Message] = [:]

    /// An agent message with text and at least one tool call other than `think`.
    init?(_ message: Message) {
        guard message.message_type == "agent", let blocks = message.content.arrayValue,
              blocks.contains(where: { $0["type"]?.stringValue == "text" && !($0["text"]?.stringValue ?? "").isEmpty })
        else { return nil }
        let calls = blocks.compactMap { block -> (id: String, name: String, block: JSONValue)? in
            guard block["type"]?.stringValue == "tool_use", let name = block["name"]?.stringValue, name != "think",
                  let id = block["id"]?.stringValue else { return nil }
            return (id, name, block)
        }
        guard !calls.isEmpty else { return nil }
        agent = message
        self.calls = calls
    }

    func outcome(_ callID: String) -> ToolOutcome {
        ToolOutcome(name: calls.first { $0.id == callID }?.name ?? "", result: results[callID])
    }
}

/// Consecutive tool calls and their results.
struct ToolRun {
    let messages: [Message]
    let calls: [(id: String, name: String)]

    var id: String { messages.first?.message_id ?? "" }

    private var results: [String: Message] {
        var results: [String: Message] = [:]
        for message in messages where message.message_type == "tool" {
            if let id = message.content["tool_use_id"]?.stringValue { results[id] = message }
        }
        return results
    }

    /// Every call has its result, and no bash command is still running.
    var isComplete: Bool {
        let results = results
        return calls.allSatisfy { ToolOutcome(name: $0.name, result: results[$0.id]) != .underWay }
    }

    var failed: Int {
        let results = results
        return calls.filter { ToolOutcome(name: $0.name, result: results[$0.id]) == .failed }.count
    }

    /// "6 tool calls".
    var label: String { calls.count == 1 ? "1 tool call" : "\(calls.count) tool calls" }

    /// "bash 4, read_file 2 · 1 failed": each tool by first use, and the failures.
    var summary: String {
        var order: [String] = []
        var counts: [String: Int] = [:]
        for call in calls {
            if counts[call.name] == nil { order.append(call.name) }
            counts[call.name, default: 0] += 1
        }
        var line = order.map { "\($0) \(counts[$0]!)" }.joined(separator: ", ")
        if failed > 0 { line += " · \(failed) failed" }
        return line
    }
}

/// A run of tool activity as one row, opened in place to its calls and results.
struct ToolRunRow: View {
    let run: ToolRun
    let toolIndex: [String: ToolUseRef]

    var body: some View {
        CollapsedInputRow(
            messageID: run.id, label: run.label, summary: run.summary,
            time: MachineInput.time(run.messages.last?.created_at), identifier: "transcript.toolRun"
        ) {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(run.messages) { message in
                    MessageView(message: message, toolIndex: toolIndex)
                }
            }
        }
    }
}
