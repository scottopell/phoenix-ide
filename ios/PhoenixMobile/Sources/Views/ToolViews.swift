import SwiftUI

// Native tool rendering.
//
// The pattern: `ToolRenderer.table` names each tool's renderer, and two
// dispatch views (`ToolUseBlockView` for tool_use blocks inside agent
// messages, `ToolResultMessageView` for tool result messages) switch on it.
// Every tool without a dedicated renderer falls back to the generic JSON cards
// in MessageViews.swift, so an unknown tool always degrades visibly rather
// than vanishing.
//
// To add a native renderer for a tool:
//   1. Add its line to `ToolRenderer.table`, and its cases to `ToolUseBlockView`
//      and `ToolResultMessageView`.
//   2. Consult the tool's wire shape in its spec (specs/<tool>/) and the
//      web renderer (ui/src/components/MessageComponents.tsx) before
//      inventing one.
// The result-side join relies on `ConversationSession.toolUseIndex`
// (tool_use_id -> ToolUseRef) because result messages carry only the id.

/// The renderer a tool's calls and results are drawn with.
enum ToolRenderer: Equatable, CaseIterable {
    case bash
    case images
    case patch
    case presentSvg
    case readFile
    case askUserQuestion
    case postUserQuestion
    case answerConversationQuestion
    case questionTool
    case browser
    case browserProfile
    case search
    case keywordSearch
    case toolSearch
    case coordinator
    case proposeTask
    case skill
    case spawnAgents
    case continueSubagent
    case submit
    case terminalCommands
    case think
    case tmux
    case tmuxRun
    /// A known tool without a card of its own: the generic cards, unmarked.
    case plain
    /// A tool this app does not know: the generic cards, marked as not drawn for it.
    case generic

    /// Each tool the server installs, one line per tool, sorted by name. A tool not
    /// listed (an MCP tool, or one newer than this app) is drawn as `.generic`.
    static let table: KeyValuePairs<String, ToolRenderer> = [
        "answer_conversation_question": .answerConversationQuestion,
        "apply_goal": .plain,
        "ask_user_question": .askUserQuestion,
        "bash": .bash,
        "browser_clear_console_logs": .browser,
        "browser_click": .browser,
        "browser_eval": .browser,
        "browser_key_press": .browser,
        "browser_navigate": .browser,
        "browser_profile": .browserProfile,
        "browser_recent_console_logs": .browser,
        "browser_resize": .browser,
        "browser_snapshot": .browser,
        "browser_take_screenshot": .images,
        "browser_type": .browser,
        "browser_wait_for_selector": .browser,
        "close_conversation": .coordinator,
        "continue_conversation": .coordinator,
        "continue_subagent": .continueSubagent,
        "create_conversation": .coordinator,
        "decide_task_proposal": .plain,
        "external_skill": .skill,
        "inspect_task_proposal": .plain,
        "keyword_search": .keywordSearch,
        "list_user_questions": .questionTool,
        "list_watched_conversations": .coordinator,
        "patch": .patch,
        "post_user_question": .postUserQuestion,
        "prepare_goal": .coordinator,
        "present_svg": .presentSvg,
        "previous_transcripts": .coordinator,
        "propose_task": .proposeTask,
        "query_database": .coordinator,
        "read_authority": .coordinator,
        "read_automatic_continuation": .coordinator,
        "read_conversation": .coordinator,
        "read_event_evidence": .coordinator,
        "read_file": .readFile,
        "read_goal": .coordinator,
        "read_image": .images,
        "reminders": .coordinator,
        "rename_conversation": .coordinator,
        "resolve_reference": .coordinator,
        "search": .search,
        "search_conversations": .coordinator,
        "send_conversation_message": .coordinator,
        "set_authority": .plain,
        "set_automatic_continuation": .plain,
        "set_ember_quiescence": .plain,
        "skill": .skill,
        "slack_gateway_reply": .coordinator,
        "spawn_agents": .spawnAgents,
        "submit_error": .submit,
        "submit_partial": .submit,
        "submit_result": .submit,
        "terminal_command_history": .terminalCommands,
        "terminal_last_command": .terminalCommands,
        "think": .think,
        "tmux": .tmux,
        "tmux_run": .tmuxRun,
        "tool_search": .toolSearch,
        "tracking": .coordinator,
        "unwatch_conversation": .coordinator,
        "watch_conversation": .coordinator,
        "withdraw_user_question": .questionTool,
        "work_scope_load": .coordinator,
    ]

    private static let byName = Dictionary(uniqueKeysWithValues: table.map { ($0.key, $0.value) })

    init(toolName: String?) {
        self = toolName.flatMap { Self.byName[$0] } ?? .generic
    }

    var searchTool: SearchTool? {
        switch self {
        case .search: .search
        case .keywordSearch: .keywordSearch
        case .toolSearch: .toolSearch
        default: nil
        }
    }
}

/// Dispatch for one tool_use block inside an agent message.
struct ToolUseBlockView: View {
    let block: JSONValue
    /// The message the call is in; nil where it is drawn apart from its transcript.
    var messageID: String?

    static func drawing(_ block: JSONValue) -> ToolDrawing<ToolCallCard> {
        switch ToolCallCard(block) {
        case .generic: return .generic
        case let card: return .own(card, raw: .call(block["input"]))
        }
    }

    var body: some View {
        switch Self.drawing(block) {
        case .hidden: EmptyView()
        case .generic:
            GenericToolUseCard(block: block, unknown: ToolIdentity.unknown(block["name"]?.stringValue))
                .rowScope("use:\(block["id"]?.stringValue ?? "")")
        case .own(let card, let raw):
            ToolRawMenu(raw: raw) { NativeToolCall(card: card, block: block, messageID: messageID) }
                .rowScope("use:\(block["id"]?.stringValue ?? "")")
        }
    }
}

/// What a tool call is drawn as: a card of its own, or the generic card.
enum ToolCallCard {
    case think
    case bash
    case patch
    case spawnAgents([SubAgentTask])
    case continueSubagent
    case submit(toolName: String)
    case tmux
    case tmuxRun
    case question(posted: Bool)
    case answerQuestion
    case browser
    case search(SearchTool)
    case coordinator
    case proposeTask
    case skill
    case generic

    init(_ block: JSONValue) {
        let name = block["name"]?.stringValue
        switch ToolRenderer(toolName: name) {
        case .think: self = .think
        case .bash: self = .bash
        case .patch: self = .patch
        case .spawnAgents: self = SubAgentTask.all(block["input"]).map { .spawnAgents($0) } ?? .generic
        case .continueSubagent: self = .continueSubagent
        case .submit: self = .submit(toolName: name ?? "")
        case .tmux: self = .tmux
        case .tmuxRun: self = .tmuxRun
        case .askUserQuestion: self = .question(posted: false)
        case .postUserQuestion: self = .question(posted: true)
        case .answerConversationQuestion: self = .answerQuestion
        case .images, .presentSvg, .readFile, .terminalCommands, .questionTool, .plain, .generic: self = .generic
        case .coordinator: self = .coordinator
        case .browser, .browserProfile: self = .browser
        case .search, .keywordSearch, .toolSearch:
            self = ToolRenderer(toolName: name).searchTool.map(ToolCallCard.search) ?? .generic
        case .proposeTask: self = .proposeTask
        case .skill: self = .skill
        }
    }
}

/// A call's own card. `ToolUseBlockView` puts each in a `ToolRawMenu`.
private struct NativeToolCall: View {
    let card: ToolCallCard
    let block: JSONValue
    let messageID: String?

    var body: some View {
        switch card {
        case .think: ThinkCard(block: block)
        case .bash: BashUseCard(block: block)
        case .patch: PatchUseCard(block: block)
        case .spawnAgents(let tasks): SpawnAgentsUseCard(tasks: tasks)
        case .continueSubagent: ContinueSubagentUseCard(block: block)
        case .submit(let toolName): SubmitUseCard(toolName: toolName, block: block)
        case .tmux: TmuxUseCard(block: block)
        case .tmuxRun: TmuxRunUseCard(block: block)
        case .question(let posted): QuestionUseCard(block: block, messageID: messageID, posted: posted)
        case .answerQuestion: AnswerQuestionUseCard(block: block)
        case .browser: BrowserUseCard(block: block)
        case .search(let tool): SearchUseCard(tool: tool, block: block)
        case .coordinator: CoordinatorUseCard(block: block)
        case .proposeTask: ProposeTaskUseCard(block: block)
        case .skill: SkillUseCard(block: block)
        case .generic: GenericToolUseCard(block: block)
        }
    }
}

/// Dispatch for one tool result message. `toolUse` is the invoking block's
/// identity, or nil when the join failed (result arrived before its agent
/// message, or history was truncated) — the generic card handles that.
struct ToolResultMessageView: View {
    let content: JSONValue
    let toolUse: ToolUseRef?
    /// The result message's `display_data`: UI data some tools attach.
    var displayData: JSONValue?
    /// Which message the result is; nil where it is drawn apart from its transcript.
    var origin: ToolResultOrigin?

    static func drawing(
        content: JSONValue, toolUse: ToolUseRef?, displayData: JSONValue?, origin: ToolResultOrigin? = nil
    ) -> ToolDrawing<ToolResultCard> {
        switch ToolResultCard(content: content, toolUse: toolUse, displayData: displayData, origin: origin) {
        case .hidden: return .hidden
        case .generic: return .generic
        case let card: return .own(card, raw: .result(content))
        }
    }

    var body: some View {
        switch Self.drawing(content: content, toolUse: toolUse, displayData: displayData, origin: origin) {
        case .hidden: EmptyView()
        // Without the call, nothing is known of the tool to badge.
        case .generic:
            GenericToolResultCard(content: content, unknown: ToolIdentity.unknown(toolUse?.name))
                .rowScope("result:\(content["tool_use_id"]?.stringValue ?? "")")
        case .own(let card, let raw):
            ToolRawMenu(raw: raw) { NativeToolResult(card: card) }
                .rowScope("result:\(content["tool_use_id"]?.stringValue ?? "")")
        }
    }
}

/// What a tool result is drawn as: a card of its own, the generic card, or nothing.
enum ToolResultCard {
    case bash(BashResult, isError: Bool)
    case readFile(ReadFileDisplay, ReadFileText)
    case patch(PatchDisplay, PatchNotes)
    case images([ToolResultImage], caption: String, detail: String)
    case subAgentSummary(SubAgentSummary)
    case subAgentsStarted([SubAgentTask])
    case tmux(TmuxResult)
    case tmuxRun(TmuxRunResult)
    case terminalError(TerminalError)
    case terminalCommands([TerminalCommandRecord])
    case questionTool(QuestionToolResult)
    case browser(String)
    case profile(ProfileSummary)
    case search(SearchResult)
    case coordinator(String)
    case planning(PlanningResult)
    case svgArtifact(SvgArtifact, messageID: String)
    case generic
    case hidden

    init(content: JSONValue, toolUse: ToolUseRef?, displayData: JSONValue?, origin: ToolResultOrigin? = nil) {
        let isError = content["is_error"]?.boolValue
            ?? (content["error"] != nil && content["error"] != .null)
        let text = content["content"]?.stringValue
            ?? content["result"]?.stringValue
            ?? content["error"]?.stringValue
            ?? ""
        let renderer = ToolRenderer(toolName: toolUse?.name)
        switch renderer {
        case .think:
            // The think result is a fixed boilerplate string ("Thoughts
            // recorded…") aimed at the LLM, not the user; the ThinkCard
            // already shows the substance. Suppress unless it errored.
            self = isError ? .generic : .hidden
        case .bash:
            // Unparseable envelope (e.g. plain-text legacy output):
            // degrade to the generic card, never to nothing.
            self = BashResult(resultText: text).map { .bash($0, isError: isError) } ?? .generic
        case .readFile:
            // An error has no display data; data that is not a read_file's is shown as it is.
            if !isError, let display = ReadFileDisplay(displayData) {
                self = .readFile(display, ReadFileText(text))
            } else {
                self = .generic
            }
        case .patch:
            // A failed patch has no diff; data that is not a patch's, as from an older
            // server, is shown as it is.
            if !isError, let display = PatchDisplay(displayData) {
                self = .patch(display, PatchNotes(text))
            } else {
                self = .generic
            }
        case .images:
            let images = ToolResultImage.all(content: content, displayData: displayData)
            self = !isError && !images.isEmpty
                ? .images(
                    images,
                    caption: ImageResultCard.caption(toolName: toolUse?.name ?? "", input: toolUse?.input),
                    detail: ImageResultCard.detail(text))
                : .generic
        case .spawnAgents:
            switch SpawnAgentsResult(isError: isError, displayData: displayData, input: toolUse?.input) {
            case .summary(let summary): self = .subAgentSummary(summary)
            case .started(let tasks): self = .subAgentsStarted(tasks)
            case .asIs: self = .generic
            }
        case .continueSubagent:
            self = !isError ? SubAgentSummary(displayData).map { .subAgentSummary($0) } ?? .generic : .generic
        case .submit:
            // The result repeats what was submitted, which the call's card shows.
            self = isError ? .generic : .hidden
        case .tmux, .tmuxRun, .terminalCommands:
            switch TerminalResult(renderer: renderer, isError: isError, displayData: displayData, text: text) {
            case .tmux(let result): self = .tmux(result)
            case .tmuxRun(let result): self = .tmuxRun(result)
            case .error(let error): self = .terminalError(error)
            case .commands(let records): self = .terminalCommands(records)
            case .asIs: self = .generic
            }
        case .postUserQuestion, .answerConversationQuestion, .questionTool:
            // A refusal, and output not shaped as the tool's, is shown as it is.
            if !isError, let name = toolUse?.name, let result = QuestionToolResult(toolName: name, text: text) {
                self = .questionTool(result)
            } else {
                self = .generic
            }
        case .search, .keywordSearch, .toolSearch:
            // A failed search, and output not shaped as the tool's, is shown as it is.
            if !isError, let tool = renderer.searchTool, let result = SearchResult(tool, text: text) {
                self = .search(result)
            } else {
                self = .generic
            }
        case .proposeTask, .skill:
            // A refusal, and output not shaped as the tool's, is shown as it is.
            if !isError, let name = toolUse?.name, let result = PlanningResult(toolName: name, text: text) {
                self = .planning(result)
            } else {
                self = .generic
            }
        case .presentSvg:
            // A failed or unrecognized result, and one without its message, is shown as it is.
            if !isError, let origin,
               let artifact = SvgArtifact(resultText: text, conversationID: origin.conversationID) {
                self = .svgArtifact(artifact, messageID: origin.messageID)
            } else {
                self = .generic
            }
        case .browser:
            // A failed action is shown as it is.
            self = !isError && !text.isEmpty ? .browser(text) : .generic
        case .browserProfile:
            // An action, or a payload, without figures of its own is a browser action's result.
            if let action = toolUse?.input?["action"]?.stringValue,
               let summary = ProfileSummary(action: action, displayData: displayData, text: text, isError: isError) {
                self = .profile(summary)
            } else {
                self = !isError && !text.isEmpty ? .browser(text) : .generic
            }
        case .coordinator:
            // A refusal is shown as it is; an empty result has nothing to collapse.
            self = !isError && !text.isEmpty ? .coordinator(text) : .generic
        case .askUserQuestion, .plain, .generic:
            self = .generic
        }
    }
}

/// A result's own card. `ToolResultMessageView` puts each in a `ToolRawMenu`.
private struct NativeToolResult: View {
    let card: ToolResultCard

    var body: some View {
        switch card {
        case .bash(let result, let isError): BashResultCard(result: result, isError: isError)
        case .readFile(let display, let text): ReadFileResultCard(display: display, text: text)
        case .patch(let display, let notes): PatchResultCard(display: display, notes: notes)
        case .images(let images, let caption, let detail): ImageResultCard(images: images, caption: caption, detail: detail)
        case .subAgentSummary(let summary): SubAgentSummaryCard(summary: summary)
        case .subAgentsStarted(let tasks): SubAgentStartedCard(tasks: tasks)
        case .tmux(let result): TmuxResultCard(result: result)
        case .tmuxRun(let result): TmuxRunResultCard(result: result)
        case .terminalError(let error): TerminalErrorCard(error: error)
        case .terminalCommands(let records): TerminalCommandsCard(records: records)
        case .questionTool(let result): QuestionToolResultCard(result: result)
        case .browser(let text): BrowserResultCard(text: text)
        case .profile(let summary): ProfileResultCard(summary: summary)
        case .search(let result): SearchResultCard(result: result)
        case .coordinator(let text): CoordinatorResultCard(text: text)
        case .planning(let result): PlanningResultCard(result: result)
        case .svgArtifact(let artifact, let messageID): SvgArtifactCard(artifact: artifact, messageID: messageID)
        case .generic, .hidden: EmptyView()
        }
    }
}

// MARK: - think

/// A think tool call: the agent's recorded reasoning. Rendered as a quiet
/// quote block, clipped when long.
struct ThinkCard: View {
    let block: JSONValue
    @RowOpen("think") private var expanded: Bool

    private var thoughts: String {
        block["input"]?["thoughts"]?.stringValue ?? ""
    }

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Rectangle()
                .fill(Color(.systemGray4))
                .frame(width: 3)
                .clipShape(Capsule())
            VStack(alignment: .leading, spacing: 4) {
                Label("thought", systemImage: "lightbulb")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                Text(thoughts)
                    .font(.callout.italic())
                    .foregroundStyle(.secondary)
                    .lineLimit(expanded ? nil : 4)
                    .toolTextSelectable(thoughts)
            }
        }
        .padding(.vertical, 2)
        .accessibilityIdentifier("tool.think")
        .contentShape(Rectangle())
        .onTapGesture {
            withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
        }
    }
}

// MARK: - bash

/// A bash tool call: the command, monospaced, prefixed with a prompt glyph.
/// Prefers the server-cleaned `display` string (cd prefix stripped) merged
/// into the block. Non-run ops (peek/wait/kill) render as `op handle`.
struct BashUseCard: View {
    let block: JSONValue
    @RowOpen("bashUse") private var expanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text("$")
                    .font(.caption.monospaced().bold())
                    .foregroundStyle(.green)
                Text(command)
                    .font(.caption.monospaced())
                    .lineLimit(expanded ? nil : 2)
                    .toolTextSelectable(command)
                Spacer(minLength: 0)
                if let label {
                    Text(label)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityIdentifier("tool.bash")
        .contentShape(Rectangle())
        .onTapGesture {
            withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
        }
    }

    private var command: String {
        if let display = block["display"]?.stringValue, !display.isEmpty {
            return display
        }
        let op = operation?["op"]?.stringValue ?? "run"
        if op == "run" {
            return operation?["cmd"]?.stringValue ?? ""
        }
        let handle = operation?["handle"]?.stringValue ?? ""
        return "\(op) \(handle)"
    }

    private var label: String? {
        operation?["label"]?.stringValue
    }

    private var operation: JSONValue? {
        let input = block["input"]
        return input?["request"] ?? input
    }
}

/// Parsed bash tool response envelope (success shapes tagged by `status`,
/// error shapes tagged by `error` — REQ-BASH-002/003/006/008). Fields are
/// intentionally non-uniform per status; absent ones simply don't render.
struct BashResult {
    var status: String?
    var errorId: String?
    var errorMessage: String?
    var hint: String?
    var handle: String?
    var label: String?
    var exitCode: Int?
    var signalNumber: Int?
    var finalCause: String?
    var durationMs: Double?
    var waitedMs: Double?
    var truncatedBefore: Bool
    var outputText: String
    /// The offset of the window's first line, when the result names it (REQ-BASH-004):
    /// its lines are numbered on from there.
    var startOffset: Int?
    /// The window's own lines, and the live un-newlined line after them.
    var windowLines: [String]
    var partial: String?

    /// nil when the text is not a JSON object (legacy plain-text output).
    init?(resultText: String) {
        guard let data = resultText.data(using: .utf8),
              let json = try? JSONDecoder().decode(JSONValue.self, from: data),
              case .object = json
        else { return nil }

        status = json["status"]?.stringValue
        errorId = json["error"]?.stringValue
        errorMessage = json["error_message"]?.stringValue
        hint = json["hint"]?.stringValue
        handle = json["handle"]?.stringValue
        label = json["label"]?.stringValue
        exitCode = json["exit_code"]?.intValue
        signalNumber = json["signal_number"]?.intValue
        finalCause = json["final_cause"]?.stringValue
        durationMs = json["duration_ms"]?.numberValue
        waitedMs = json["waited_ms"]?.numberValue
        truncatedBefore = json["truncated_before"]?.boolValue ?? false
        // `partial` is the live trailing un-newlined line (progress bars,
        // prompts); without it a command that hasn't flushed a newline
        // renders as silent.
        // Lines are strings in model-facing results (REQ-BASH-004); results
        // stored before that carry `{ offset, bytes }` objects.
        windowLines = (json["lines"]?.arrayValue ?? []).compactMap { $0.stringValue ?? $0["bytes"]?.stringValue }
        startOffset = json["start_offset"]?.intValue
        partial = json["partial"]?.stringValue.flatMap { $0.isEmpty ? nil : $0 }
        var text = windowLines.joined(separator: "\n")
        if let partial {
            text = text.isEmpty ? partial : text + "\n" + partial
        }
        outputText = text

        guard status != nil || errorId != nil else { return nil }
    }

    var isFailure: Bool {
        if errorId != nil { return true }
        if let exitCode, exitCode != 0 { return true }
        if status == "killed" || finalCause == "killed" || signalNumber != nil { return true }
        return false
    }

    var isInFlight: Bool {
        status == "running" || status == "still_running" || status == "kill_pending_kernel"
    }

    /// One-glance summary: "exited 0 · 1.2s", "still running · b-1", …
    var headline: String {
        if let errorId {
            return errorId.replacingOccurrences(of: "_", with: " ")
        }
        var parts: [String] = []
        switch status {
        case "exited": parts.append("exited \(exitCode.map(String.init) ?? "?")")
        case "killed": parts.append("killed\(signalNumber.map { " (signal \($0))" } ?? "")")
        case "running": parts.append("running")
        case "still_running": parts.append("still running")
        case "kill_pending_kernel": parts.append("kill pending")
        case "tombstoned":
            if finalCause == "killed" {
                parts.append("killed\(signalNumber.map { " (signal \($0))" } ?? "")")
            } else if finalCause == "exited" {
                parts.append("exited \(exitCode.map(String.init) ?? "?")")
            } else {
                parts.append("finished")
                if let exitCode { parts.append("exit \(exitCode)") }
            }
        case "waiter_panicked": parts.append("waiter panicked")
        default: parts.append(status ?? "?")
        }
        if isInFlight, let handle { parts.append(handle) }
        if let ms = durationMs ?? waitedMs {
            parts.append(Self.formatDuration(ms))
        }
        return parts.joined(separator: " · ")
    }

    static func formatDuration(_ ms: Double) -> String {
        if ms < 1000 { return "\(Int(ms))ms" }
        if ms < 60_000 { return String(format: "%.1fs", ms / 1000) }
        return String(format: "%.1fm", ms / 60_000)
    }
}

/// Bash result: status header (colored by outcome) + collapsible monospace
/// output. Output preview shows the tail — for a failed command the error
/// is usually the last lines, not the first.
struct BashResultCard: View {
    let result: BashResult
    let isError: Bool
    @RowOpen("bashResult") private var expanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button {
                withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
            } label: {
                HStack(spacing: 6) {
                    statusIcon
                    Text(result.headline)
                        .font(.caption)
                        .foregroundStyle(failed ? .red : .secondary)
                    if let label = result.label {
                        Text(label)
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    if !result.outputText.isEmpty {
                        Image(systemName: expanded ? "chevron.up" : "chevron.down")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .buttonStyle(.plain)

            if let message = result.errorMessage {
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.red)
            }
            if expanded, let hint = result.hint {
                Text(hint)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }

            if !result.outputText.isEmpty {
                if expanded {
                    if result.truncatedBefore {
                        Text("[output truncated before this view]")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                    ScrollView([.horizontal, .vertical]) {
                        Text(result.outputText)
                            .font(.caption.monospaced())
                            .toolTextSelectable(result.outputText)
                    }
                    .frame(maxHeight: 300)
                } else {
                    Text(tailPreview)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(failed ? Color.red.opacity(0.08) : Color(.tertiarySystemBackground))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityIdentifier("tool.bashResult")
    }

    private var failed: Bool { result.isFailure || isError }

    @ViewBuilder
    private var statusIcon: some View {
        if result.isInFlight {
            Image(systemName: "circle.dotted")
                .font(.caption)
                .foregroundStyle(.orange)
        } else if failed {
            Image(systemName: "xmark.circle.fill")
                .font(.caption)
                .foregroundStyle(.red)
        } else {
            Image(systemName: "checkmark.circle.fill")
                .font(.caption)
                .foregroundStyle(.green)
        }
    }

    private var tailPreview: String {
        let lines = result.outputText.split(separator: "\n", omittingEmptySubsequences: false)
        return lines.suffix(2).joined(separator: "\n")
    }
}
