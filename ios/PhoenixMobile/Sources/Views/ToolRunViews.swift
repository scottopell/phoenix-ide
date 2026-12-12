import SwiftUI

/// Whether runs of tool activity are drawn as one summary row (REQ-IOS-030). One switch for
/// the whole app, in Settings.
enum CompactToolActivity {
    static let key = "transcript.compactToolActivity"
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

    /// The messages it draws, in order.
    var messages: [Message] {
        switch self {
        case .message(let message): [message]
        case .toolRun(let run): run.messages
        case .agentTurn(let turn): [turn.agent] + turn.asides + turn.calls.compactMap { turn.results[$0.id] }
        }
    }

    /// The result each of its chips draws. A turn's bash chip draws the last result for the
    /// command it started, which a later message can change while its own messages stay.
    var shownResults: [Message?] {
        guard case .agentTurn(let turn) = self else { return [] }
        return turn.calls.map { turn.shownResult($0.id) }
    }

    /// It draws something other than `old` did.
    func differs(from old: TranscriptUnit) -> Bool {
        old.messages != messages || old.shownResults != shownResults
    }

    func contains(_ messageID: String) -> Bool {
        switch self {
        case .message(let message): message.message_id == messageID
        case .toolRun(let run): run.messages.contains { $0.message_id == messageID }
        case .agentTurn(let turn):
            turn.agent.message_id == messageID || turn.asides.contains { $0.message_id == messageID }
                || turn.results.values.contains { $0.message_id == messageID }
        }
    }

    /// The last result each bash handle reported, in message order.
    /// Each bash handle's last result and the last lines of its output. Reads return
    /// windows of output, not all of it: each window's lines take their places by offset
    /// among those seen before.
    private static func latestBash(_ messages: [Message]) -> [String: BashObservation] {
        var calls: [String: (name: String, incremental: Bool)] = [:]
        var latest: [String: BashObservation] = [:]
        for message in messages {
            if message.message_type == "tool" {
                guard let id = message.content["tool_use_id"]?.stringValue, let call = calls[id], call.name == "bash",
                      let text = message.content["content"]?.stringValue,
                      let outcome = BashOutcome.of(message.message_id, text), let handle = outcome.handle
                else { continue }
                let seen = latest[handle]?.tail ?? BashTail(lines: [])
                latest[handle] = BashObservation(result: message, tail: outcome.tail.merged(onto: seen, incremental: call.incremental))
            } else if let blocks = message.content.arrayValue {
                for block in blocks where block["type"]?.stringValue == "tool_use" {
                    guard let id = block["id"]?.stringValue, let name = block["name"]?.stringValue else { continue }
                    let input = block["input"]
                    let request = input?["request"] ?? input
                    // The server reads `lines` over `since`, and drops a `since` of 0.
                    let since = request?["since"]?.numberValue ?? 0
                    calls[id] = (name, since > 0 && request?["lines"] == nil)
                }
            }
        }
        return latest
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
        /// Calls of the run still without their result, by id: a result joins the run only
        /// while one of its calls with that id is unanswered.
        var unanswered: [String: Int] = [:]
        func flush() {
            let run = ToolRun(messages: pending, calls: calls)
            if calls.count >= 2, run.isComplete {
                units.append(.toolRun(run))
            } else {
                units += pending.map { .message($0) }
            }
            pending = []
            calls = []
            unanswered = [:]
        }
        let latest = latestBash(messages)
        var turn: AgentTurn?
        func closeTurn() {
            if let open = turn { units.append(.agentTurn(open)) }
            turn = nil
        }
        for message in messages {
            let resultID = message.message_type == "tool" ? message.content["tool_use_id"]?.stringValue : nil
            if let id = resultID, turn?.calls.contains(where: { $0.id == id }) == true {
                turn?.results[id] = message
            } else if let id = resultID, turn?.thinkIDs.contains(id) == true {
                // A `think` call's result stays with its turn, drawn after its prose.
                turn?.asides.append(message)
            } else if let uses = toolOnlyCalls(message) {
                closeTurn()
                pending.append(message)
                calls += uses
                for use in uses { unanswered[use.id, default: 0] += 1 }
            } else if message.message_type == "tool", let id = message.content["tool_use_id"]?.stringValue,
                      (unanswered[id] ?? 0) > 0 {
                unanswered[id]! -= 1
                pending.append(message)
            } else if let started = AgentTurn(message) {
                flush()
                closeTurn()
                turn = started
                turn?.latest = latest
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
/// non-zero or was killed, which the server returns without the mark (`BashOutcome.failure`).
enum ToolOutcome: Equatable {
    case underWay
    case done
    case failed

    init(name: String, result: Message?) {
        guard let result else { self = .underWay; return }
        let bash = name == "bash" ? result.content["content"]?.stringValue.flatMap { BashOutcome.of(result.message_id, $0) } : nil
        if bash?.inFlight == true { self = .underWay; return }
        let marked = result.content["is_error"]?.boolValue
            ?? (result.content["error"] != nil && result.content["error"] != .null)
        self = marked || (bash?.failure ?? false) ? .failed : .done
    }
}

/// An agent message with prose and tool calls, and the calls' results.
struct AgentTurn {
    let agent: Message
    let calls: [(id: String, name: String, block: JSONValue)]
    /// Its `think` calls, which its prose draws, not its chips.
    let thinkIDs: Set<String>
    var results: [String: Message] = [:]
    /// The results of its `think` calls, in order.
    var asides: [Message] = []
    /// The last result reported for each bash handle in the transcript.
    var latest: [String: BashObservation] = [:]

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
        thinkIDs = Set(blocks.compactMap { block in
            block["type"]?.stringValue == "tool_use" && block["name"]?.stringValue == "think" ? block["id"]?.stringValue : nil
        })
        agent = message
        self.calls = calls
    }

    func outcome(_ callID: String) -> ToolOutcome {
        ToolOutcome(name: calls.first { $0.id == callID }?.name ?? "", result: shownResult(callID))
    }

    /// The result a call's chip draws: for a bash command, the last result reported for its
    /// handle, so a later wait that saw it end gives its exit, time and output.
    func shownResult(_ callID: String) -> Message? {
        guard let own = results[callID] else { return nil }
        guard calls.first(where: { $0.id == callID })?.name == "bash",
              let text = own.content["content"]?.stringValue,
              let handle = BashOutcome.of(own.message_id, text)?.handle
        else { return own }
        return latest[handle]?.result ?? own
    }

    /// The last output lines a bash call's chip shows: every observation of its command
    /// so far, not only the last one, which may be an empty incremental read.
    func tail(_ callID: String) -> [String]? {
        guard let own = results[callID], calls.first(where: { $0.id == callID })?.name == "bash",
              let text = own.content["content"]?.stringValue,
              let handle = BashOutcome.of(own.message_id, text)?.handle
        else { return nil }
        return latest[handle]?.tail.lines.map(\.text)
    }
}

/// Consecutive tool calls and their results.
struct ToolRun {
    let messages: [Message]
    let calls: [(id: String, name: String)]

    var id: String { messages.first?.message_id ?? "" }

    /// Each call's result by the call's place in `calls`. A result answers the latest call
    /// before it with its id that has none yet: a provider may use an id again.
    private var results: [Int: Message] {
        Dictionary(uniqueKeysWithValues: answers.map { ($0.call, $0.result) })
    }

    /// Each answered call's place in `calls` and its result, in the order the results came.
    private var answers: [(call: Int, result: Message)] {
        var answers: [(call: Int, result: Message)] = []
        var open: [Int] = []
        var next = 0
        for message in messages {
            if message.message_type == "tool" {
                guard let id = message.content["tool_use_id"]?.stringValue,
                      let at = open.lastIndex(where: { calls[$0].id == id })
                else { continue }
                answers.append((open.remove(at: at), message))
            } else if let blocks = message.content.arrayValue {
                let count = blocks.filter { $0["type"]?.stringValue == "tool_use" && $0["name"]?.stringValue != "think" }.count
                open += (next..<min(next + count, calls.count))
                next += count
            }
        }
        return answers
    }

    /// Every call has its result, and no bash command is still running: a command's state
    /// is the last one reported for its handle, so a later wait that saw it end closes it.
    var isComplete: Bool {
        let answers = answers
        let results = Dictionary(uniqueKeysWithValues: answers.map { ($0.call, $0.result) })
        var latest: [String: Bool] = [:]
        for (i, result) in answers {
            if let outcome = bash(calls[i], result), let handle = outcome.handle { latest[handle] = outcome.inFlight }
        }
        return calls.indices.allSatisfy { i in
            guard let result = results[i] else { return false }
            guard let outcome = bash(calls[i], result) else { return true }
            return !(outcome.handle.flatMap { latest[$0] } ?? outcome.inFlight)
        }
    }

    var failed: Int {
        results.filter { i, result in ToolOutcome(name: calls[i].name, result: result) == .failed }.count
    }

    private func bash(_ call: (id: String, name: String), _ result: Message) -> BashOutcome? {
        guard call.name == "bash", let text = result.content["content"]?.stringValue else { return nil }
        return BashOutcome.of(result.message_id, text)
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

/// What a run needs from a bash result, read once per result: the transcript groups its
/// runs again on each redraw, and decoding every command's output each time stalls it.
/// A bash handle as last observed: its latest result, and its output's last lines.
struct BashObservation: Equatable {
    let result: Message
    let tail: BashTail
}

/// The last lines of a command's output, each with its offset when the result gave one.
struct BashTail: Equatable, Sendable {
    struct Line: Equatable, Sendable {
        let offset: Int?
        let text: String
    }

    var lines: [Line] = []

    /// A result's window: its lines numbered from `startOffset`, the live line after them,
    /// trailing blank lines dropped, the last few kept.
    init(startOffset: Int?, window: [String], partial: String?) {
        var numbered = window.enumerated().map { index, text in Line(offset: startOffset.map { $0 + index }, text: text) }
        if let partial { numbered.append(Line(offset: startOffset.map { $0 + window.count }, text: partial)) }
        while let last = numbered.last, last.text.allSatisfy(\.isWhitespace) { numbered.removeLast() }
        lines = Array(numbered.suffix(BashOutcome.tailLines))
    }

    init(lines: [Line]) { self.lines = lines }

    /// This window over what was seen before. Every read returns a window, not all of
    /// the output: an empty one changes nothing. With offsets, the window's lines take
    /// their places, replacing those at the same offsets and after, while earlier lines
    /// stay; if the window starts past the line after the last seen, lines between went
    /// unseen and only the window is shown. Without offsets, an incremental read follows
    /// what was seen and a tail read replaces it.
    func merged(onto seen: BashTail, incremental: Bool) -> BashTail {
        guard !lines.isEmpty else { return seen }
        guard let start = lines.first?.offset else {
            return incremental ? BashTail(lines: Array((seen.lines + lines).suffix(BashOutcome.tailLines))) : self
        }
        let seenOffsets = seen.lines.compactMap(\.offset)
        guard seenOffsets.count == seen.lines.count, let last = seenOffsets.last, start <= last + 1 else { return self }
        let kept = seen.lines.filter { $0.offset! < start }
        return BashTail(lines: Array((kept + lines).suffix(BashOutcome.tailLines)))
    }
}

struct BashOutcome: Sendable {
    let handle: String?
    let inFlight: Bool
    let failure: Bool
    /// The result's own output, its last lines.
    let tail: BashTail

    static let tailLines = 3

    private static let cache = Cache()

    #if DEBUG
    /// Results decoded since launch.
    static var decodes: Int { cache.decodes }
    #endif

    /// A text's last lines, trailing blank lines dropped.
    static func lastLines(_ text: String) -> [String] {
        let lines = text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
        let trimmed = lines.reversed().drop { $0.allSatisfy(\.isWhitespace) }.reversed()
        return trimmed.suffix(tailLines).map(String.init)
    }

    /// The outcome of result `id` whose text is `text`; nil for plain-text output.
    static func of(_ id: String, _ text: String) -> BashOutcome? {
        cache.outcome(id, text)
    }

    /// Outcomes by result: a stored tool result does not change under its message id, and
    /// its length keys apart the fixtures that reuse an id. Bounded; nothing of the text kept.
    private final class Cache: @unchecked Sendable {
        private final class Entry {
            let outcome: BashOutcome?
            init(_ outcome: BashOutcome?) { self.outcome = outcome }
        }

        private let entries: NSCache<NSString, Entry> = {
            let cache = NSCache<NSString, Entry>()
            cache.countLimit = 4_000
            return cache
        }()
        private let lock = NSLock()
        private var decoded = 0

        var decodes: Int {
            lock.lock()
            defer { lock.unlock() }
            return decoded
        }

        func outcome(_ id: String, _ text: String) -> BashOutcome? {
            let key = "\(id)#\(text.utf8.count)" as NSString
            if let entry = entries.object(forKey: key) { return entry.outcome }
            let outcome = BashResult(resultText: text).map {
                BashOutcome(handle: $0.handle, inFlight: $0.isInFlight, failure: $0.isFailure,
                            tail: BashTail(startOffset: $0.startOffset, window: $0.windowLines, partial: $0.partial))
            }
            entries.setObject(Entry(outcome), forKey: key)
            lock.lock()
            decoded += 1
            lock.unlock()
            return outcome
        }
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
