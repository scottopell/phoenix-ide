import SwiftUI


/// Decodes a terminal tool's payload: its display data, else its result text as JSON.
private func decodeTerminal<T: Decodable>(_ type: T.Type, displayData: JSONValue?, text: String) -> T? {
    if let displayData, let data = try? JSONEncoder().encode(displayData),
       let decoded = try? JSONDecoder().decode(T.self, from: data)
    {
        return decoded
    }
    guard let data = text.data(using: .utf8) else { return nil }
    return try? JSONDecoder().decode(T.self, from: data)
}

/// A `tmux` result (`TmuxToolResponse`).
struct TmuxResult: Decodable, Equatable {
    /// `ok`, `timed_out` or `cancelled`.
    let status: String
    let exit_code: Int?
    let duration_ms: Int
    let stdout: String
    let stderr: String
    let truncated: Bool

    static func decode(displayData: JSONValue?, text: String) -> TmuxResult? {
        decodeTerminal(TmuxResult.self, displayData: displayData, text: text)
    }
}

/// A `tmux_run` result.
struct TmuxRunResult: Decodable, Equatable {
    struct Output: Decodable, Equatable {
        let stdout: String
        let stderr: String
        let truncated: Bool
    }

    /// `started`, `exited`, `ready`, `readiness_timed_out` or `start_failed`.
    let status: String
    let window_name: String
    let window_id: String
    let cwd: String
    let command: String
    let exit_code: Int?
    let captured_output: Output

    static func decode(displayData: JSONValue?, text: String) -> TmuxRunResult? {
        decodeTerminal(TmuxRunResult.self, displayData: displayData, text: text)
    }
}

extension TmuxResult {
    /// How the call ended. `ok` means the wait ended: a process ended by a signal has
    /// no exit code, which is not a success.
    var outcomeLabel: String {
        switch status {
        case "ok": exit_code.map { "exited \($0)" } ?? "ended without an exit code"
        case "timed_out": "timed out"
        case "cancelled": "cancelled"
        default: status
        }
    }

    fileprivate var outcomeColor: Color {
        switch status {
        case "ok": exit_code.map { $0 == 0 ? .green : .red } ?? .orange
        case "timed_out": .orange
        default: .secondary
        }
    }
}

extension TmuxRunResult {
    /// How far the run got, and its exit code whenever it has one: a run can be ready,
    /// or not ready in time, and have exited too.
    var outcomeLabel: String {
        let stage: String
        switch status {
        // The result is written once, when the command has started: whether it still runs
        // is not known here.
        case "started": stage = "started"
        case "ready": stage = "ready"
        case "exited": return exit_code.map { "exited \($0)" } ?? "ended without an exit code"
        case "readiness_timed_out": stage = "not ready in time"
        case "start_failed": stage = "failed to start"
        default: stage = status
        }
        return exit_code.map { "\(stage) · exited \($0)" } ?? stage
    }

    /// It exited with a code other than 0, or did not start.
    var outcomeFailed: Bool {
        status == "start_failed" || (exit_code.map { $0 != 0 } ?? false)
    }

    fileprivate var outcomeColor: Color {
        switch status {
        case "started": .blue
        case "ready": .green
        case "exited": exit_code == nil ? .orange : .green
        case "readiness_timed_out": .orange
        default: .secondary
        }
    }
}

/// A tmux or tmux_run failure (`TmuxErrorResponse`): a stable id and a message.
struct TerminalError: Decodable, Equatable {
    let error: String
    let message: String

    static func decode(displayData: JSONValue?, text: String) -> TerminalError? {
        decodeTerminal(TerminalError.self, displayData: displayData, text: text)
    }
}

/// One command from the in-app terminal, as `terminal_last_command` and
/// `terminal_command_history` return them.
struct TerminalCommandRecord: Decodable, Equatable {
    let command: String
    let output: String
    let exit_code: Int?
    let duration_ms: Int
    let started_at: Int

    /// When the command started: `started_at` is in seconds since 1970.
    var startedAt: Date { Date(timeIntervalSince1970: TimeInterval(started_at)) }

    /// The records of a result: one object, or an array of them.
    static func all(_ text: String) -> [TerminalCommandRecord]? {
        guard let data = text.data(using: .utf8) else { return nil }
        if let one = try? JSONDecoder().decode(TerminalCommandRecord.self, from: data) { return [one] }
        if let many = try? JSONDecoder().decode([TerminalCommandRecord].self, from: data), !many.isEmpty {
            return many
        }
        return nil
    }
}

/// What a terminal tool's result shows. `tmux` and `tmux_run` write the same JSON
/// object to their display data and their text, an error envelope included;
/// `terminal_last_command` and `terminal_command_history` write their records as JSON
/// text, and an error as plain text, which is shown as it is.
enum TerminalResult: Equatable {
    case tmux(TmuxResult)
    case tmuxRun(TmuxRunResult)
    case error(TerminalError)
    case commands([TerminalCommandRecord])
    case asIs

    init(renderer: ToolRenderer, isError: Bool, displayData: JSONValue?, text: String) {
        switch renderer {
        case .tmux, .tmuxRun:
            if let error = TerminalError.decode(displayData: displayData, text: text) {
                self = .error(error)
            } else if renderer == .tmux, let result = TmuxResult.decode(displayData: displayData, text: text) {
                self = .tmux(result)
            } else if renderer == .tmuxRun, let result = TmuxRunResult.decode(displayData: displayData, text: text) {
                self = .tmuxRun(result)
            } else {
                self = .asIs
            }
        case .terminalCommands:
            if !isError, let records = TerminalCommandRecord.all(text) {
                self = .commands(records)
            } else {
                self = .asIs
            }
        default:
            self = .asIs
        }
    }
}

/// Output as it is shown: without the blank lines a terminal pane ends in.
func terminalOutput(_ text: String) -> String {
    var end = text.endIndex
    while end > text.startIndex, text[text.index(before: end)].isWhitespace { end = text.index(before: end) }
    return String(text[..<end])
}

/// How long something took, as a short figure.
func terminalDuration(_ milliseconds: Int) -> String {
    milliseconds < 1_000
        ? "\(milliseconds) ms"
        : String(format: "%.1f s", Double(milliseconds) / 1_000)
}

/// Output, monospaced, collapsed to a few lines, saying when the tool cut it.
struct TerminalOutputBlock: View {
    let text: String
    var isError = false
    var truncated = false
    @RowOpen("output") private var expanded: Bool

    static let collapsedLines = 8

    /// The lines of `text`, split at every kind of line end: in Swift "\r\n" is one
    /// character, so splitting at "\n" alone leaves CRLF output one line.
    static func lines(_ text: String) -> [Substring] {
        text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
    }

    var body: some View {
        let lines = Self.lines(text)
        VStack(alignment: .leading, spacing: 4) {
            ScrollView(.horizontal, showsIndicators: false) {
                Text(expanded ? text : lines.prefix(Self.collapsedLines).joined(separator: "\n"))
                    .font(.caption.monospaced())
                    .foregroundStyle(isError ? .red : .primary)
                    .toolTextSelectable(expanded ? text : lines.prefix(Self.collapsedLines).joined(separator: "\n"))
                    .padding(6)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(.secondarySystemBackground))
            .clipShape(RoundedRectangle(cornerRadius: 6))
            if lines.count > Self.collapsedLines {
                Button(expanded ? "Show less" : "Show all \(lines.count) lines") {
                    withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                }
                .font(.caption)
                .frame(minHeight: 44)
            }
            if truncated {
                Text("Output was cut by the tool.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

/// A one-line header: what ran and how it ended.
private struct TerminalHeader: View {
    let title: String
    let outcome: String
    let outcomeColor: Color
    @RowOpen("header") private var expanded: Bool

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Text(title)
                .font(.caption.monospaced())
                .lineLimit(expanded ? nil : 2)
                .truncationMode(.middle)
                .toolTextSelectable(title)
            Spacer(minLength: 4)
            Text(outcome)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(outcomeColor)
        }
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
        .accessibilityHint(expanded ? "" : "Shows the whole command")
    }
}

/// All of a call's input, as the model sent it: what the card's summary leaves out
/// (a run's readiness and whether its window stays open, a call's wait).
private struct TerminalCallInput: View {
    let block: JSONValue

    var body: some View {
        Text(block["input"]?.compactDescription ?? "")
            .font(.caption2.monospaced())
            .foregroundStyle(.secondary)
            .toolTextSelectable(block["input"]?.compactDescription ?? "")
            .accessibilityIdentifier("tool.terminal.input")
    }
}

/// A `tmux` call: `tmux <args>`.
struct TmuxUseCard: View {
    let block: JSONValue
    @RowOpen("tmuxUse") private var expanded: Bool

    var body: some View {
        let args = block["input"]?["args"]?.arrayValue?.compactMap(\.stringValue) ?? []
        VStack(alignment: .leading, spacing: 2) {
            Label("tmux \(args.joined(separator: " "))", systemImage: "rectangle.split.3x1")
                .font(.callout.monospaced())
                .lineLimit(expanded ? nil : 2)
                .toolTextSelectable("tmux \(args.joined(separator: " "))")
            if expanded { TerminalCallInput(block: block) }
        }
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityHint(expanded ? "" : "Shows the whole call")
        .accessibilityIdentifier("tool.tmux.use")
    }
}

/// A `tmux_run` call: the command, and the window it runs in when named.
struct TmuxRunUseCard: View {
    let block: JSONValue
    @RowOpen("tmuxRunUse") private var expanded: Bool

    var body: some View {
        let input = block["input"]
        VStack(alignment: .leading, spacing: 2) {
            Text("$ \(input?["cmd"]?.stringValue ?? "")")
                .font(.callout.monospaced())
                .lineLimit(expanded ? nil : 3)
                .toolTextSelectable("$ \(input?["cmd"]?.stringValue ?? "")")
            if let name = input?["name"]?.stringValue, !name.isEmpty {
                Text("in tmux window \(name)")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            if expanded { TerminalCallInput(block: block) }
        }
        .contentShape(Rectangle())
        .onTapGesture { withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() } }
        .accessibilityElement(children: .combine)
        .accessibilityHint(expanded ? "" : "Shows the whole command")
        .accessibilityIdentifier("tool.tmuxRun.use")
    }
}

/// A `tmux` result: how it ended, then its output and errors.
struct TmuxResultCard: View {
    let result: TmuxResult

    private var outcome: (String, Color) { (result.outcomeLabel, result.outcomeColor) }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            TerminalHeader(
                title: "tmux · \(terminalDuration(result.duration_ms))",
                outcome: outcome.0, outcomeColor: outcome.1)
            let stdout = terminalOutput(result.stdout), stderr = terminalOutput(result.stderr)
            if !stdout.isEmpty {
                TerminalOutputBlock(text: stdout, truncated: result.truncated && stderr.isEmpty)
            }
            if !stderr.isEmpty {
                TerminalOutputBlock(text: stderr, isError: true, truncated: result.truncated).rowScope("stderr")
            }
            if stdout.isEmpty && stderr.isEmpty {
                Text("No output")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.tmux.result")
    }
}

/// A `tmux_run` result: its window, how far it got, then what it printed.
struct TmuxRunResultCard: View {
    let result: TmuxRunResult

    private var outcome: (String, Color) { (result.outcomeLabel, result.outcomeFailed ? .red : result.outcomeColor) }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            TerminalHeader(title: "$ \(result.command)", outcome: outcome.0, outcomeColor: outcome.1)
            Text("window \(result.window_name) (\(result.window_id)) · \(result.cwd)")
                .font(.caption2.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.head)
                .toolTextSelectable("window \(result.window_name) (\(result.window_id)) · \(result.cwd)")
            let stdout = terminalOutput(result.captured_output.stdout)
            let stderr = terminalOutput(result.captured_output.stderr)
            let truncated = result.captured_output.truncated
            if !stdout.isEmpty {
                TerminalOutputBlock(text: stdout, truncated: truncated && stderr.isEmpty)
            }
            if !stderr.isEmpty {
                TerminalOutputBlock(text: stderr, isError: true, truncated: truncated).rowScope("stderr")
            }
            if stdout.isEmpty && stderr.isEmpty {
                Text("No output yet")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.tmuxRun.result")
    }
}

/// A tmux or tmux_run failure: its id and message.
struct TerminalErrorCard: View {
    let error: TerminalError

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Label(error.error, systemImage: "xmark.octagon")
                .font(.caption.weight(.semibold).monospaced())
                .foregroundStyle(.red)
            Text(error.message)
                .font(.caption)
                .toolTextSelectable(error.message)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.red.opacity(0.08))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("tool.terminal.error")
    }
}

/// Commands from the in-app terminal: each with how it ended and its output.
struct TerminalCommandsCard: View {
    let records: [TerminalCommandRecord]

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(records.enumerated()), id: \.offset) { offset, record in
                VStack(alignment: .leading, spacing: 4) {
                    let code = record.exit_code
                    TerminalHeader(
                        title: "$ \(record.command)",
                        outcome: code.map { "exited \($0) · \(terminalDuration(record.duration_ms))" } ?? terminalDuration(record.duration_ms),
                        outcomeColor: code.map { $0 == 0 ? .green : .red } ?? .secondary)
                    Text("started \(record.startedAt.formatted(date: .abbreviated, time: .standard))")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("tool.terminal.startedAt")
                    let output = terminalOutput(record.output)
                    if !output.isEmpty {
                        TerminalOutputBlock(text: output)
                    }
                }
                .rowScope("command\(offset)")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.terminal.commands")
    }
}
