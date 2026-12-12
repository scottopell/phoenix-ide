import SwiftUI

/// What the state area shows, as one value: a status line and a card cannot
/// both be present. Protocol identifiers never reach it; text supplied by the
/// server is carried verbatim (REQ-IOS-011).
enum StateDetail: Equatable {
    enum Line: Equatable {
        case tool(String)
        case status(String)
        /// Counts down, so its text depends on the time it is shown.
        case overloadRetry(attempt: Int, maxAttempts: Int, retryAt: String?)
        /// The counts, then one timed line per pending child with live activity.
        case subAgents(summary: String, children: [SubAgentLine])

        func text(now: Date) -> String {
            switch self {
            case .tool(let text), .status(let text):
                return text
            case .overloadRetry(let attempt, let maxAttempts, let retryAt):
                return StateDetailBody.overloadRetryText(
                    attempt: attempt, maxAttempts: maxAttempts, retryAt: retryAt, now: now)
            case .subAgents(let summary, let children):
                return ([summary] + children.map { $0.text(now: now) }).joined(separator: "\n")
            }
        }
    }

    struct SubAgentLine: Equatable, Identifiable {
        /// First line of the child's task, or empty.
        var task: String
        var activity: SubAgentActivity

        var id: String { activity.agentId }

        func text(now: Date) -> String {
            let status = SubAgentStatusText.line(activity, now: now)
            return task.isEmpty ? status : "\(status) — \(task)"
        }
    }

    enum Card: Equatable {
        case questions([UserQuestion], requestId: String?)
        case emptyQuestions(requestId: String?)
        case taskApproval(title: String, priority: String, plan: String)
        case needsAction(icon: String, title: String, detail: String?, footnote: String)
        case error(String, dismissible: Bool)
        /// A context-exhausted conversation, with the handoff it continues with once ready.
        case continuation(summary: String?)
        /// The continuation summary failed and can be generated again.
        case continuationFailed(String)
        /// The continuation exists but its opening handoff was not sent.
        case continuationOpeningPending(String)

        /// A different card, or a different plan or request, starts with fresh
        /// answers, feedback and focus.
        var identity: AnyHashable {
            switch self {
            case .questions(let questions, let requestId):
                [AnyHashable("questions"), AnyHashable(requestId),
                 AnyHashable(requestId == nil ? questions : [])]
            case .emptyQuestions: "emptyQuestions"
            case .taskApproval(let title, let priority, let plan):
                [AnyHashable("taskApproval"), AnyHashable(title), AnyHashable(priority),
                 AnyHashable(plan)]
            case .needsAction: "needsAction"
            case .error: "error"
            case .continuation: "continuation"
            case .continuationFailed: "continuationFailed"
            case .continuationOpeningPending: "continuationOpeningPending"
            }
        }
    }

    case none
    /// `completed` is evidence of progress (REQ-API-011).
    case working(Line, completed: String?)
    case card(Card)
    case openConversation(String)

    static func resolve(
        state: ConversationState, presentationMode: String, agentWorking: Bool, payload: JSONValue?,
        subAgentActivity: [String: SubAgentActivity] = [:], continuedIn: String? = nil,
        openingPending: Bool = false, ownOpeningPending: Bool = false
    ) -> StateDetail {
        // A continuation whose opening was not sent has not begun: that is what it shows.
        if ownOpeningPending { return .card(.continuationOpeningPending(continuedIn ?? "")) }
        switch state {
        case .toolExecuting(let name, let pending, let completed):
            return .working(
                .tool(pending == 1
                    ? "Running \(name.replacingOccurrences(of: "_", with: " "))"
                    : "\(pending) tools pending"),
                completed: completed > 0 ? "\(completed) done" : nil)
        case .llmRequesting(let attempt):
            return status(attempt > 1 ? "Thinking… (attempt \(attempt))" : "Thinking…")
        case .serverOverloadRetrying(let attempt, let maxAttempts, let retryAt, _):
            return .working(
                .overloadRetry(attempt: attempt, maxAttempts: maxAttempts, retryAt: retryAt),
                completed: nil)
        case .awaitingSubAgents(let pending, let completed):
            let summary = "Sub-agents: \(completed) done, \(pending) running"
            let children = subAgentLines(payload: payload, activity: subAgentActivity)
            return children.isEmpty
                ? status(summary)
                : .working(.subAgents(summary: summary, children: children), completed: nil)
        case .awaitingUserResponse(let questions, let requestId):
            return .card(questions.isEmpty
                ? .emptyQuestions(requestId: requestId)
                : .questions(questions, requestId: requestId))
        case .awaitingTaskApproval(let title, let priority, let plan):
            return .card(.taskApproval(title: title, priority: priority, plan: plan))
        case .awaitingRecovery(let message):
            return status(message)
        case .provisioning:
            return status("Preparing conversation…")
        case .error(let message, _):
            return .card(.error(message, dismissible: true))
        case .creationFailed(let message):
            return .card(.error(message, dismissible: false))
        case .creationCancelled(let prompt):
            return .card(.needsAction(
                icon: "xmark.circle",
                title: StateCardText.creationCancelledTitle,
                detail: prompt,
                footnote: StateCardText.creationCancelledFootnote))
        case .recoverableContinuationFailure(let message, let kind):
            guard kind == .contextCapacityConflict else { return .card(.continuationFailed(message)) }
            return .card(.needsAction(
                icon: "arrow.triangle.2.circlepath",
                title: StateCardText.continuationFailedTitle,
                detail: message,
                footnote: StateCardText.continuationConflictFootnote))
        case .failed(let message):
            return .card(.error(message, dismissible: false))
        case .contextExhausted(let summary):
            if let continuedIn {
                return openingPending ? .card(.continuationOpeningPending(continuedIn)) : .openConversation(continuedIn)
            }
            return presentationMode == "done" ? .none : .card(.continuation(summary: summary))
        case .cancelling, .cancellingTool, .cancellingSubAgents:
            return status("Cancelling…")
        case .handedOff(let successor):
            return successor.map(StateDetail.openConversation) ?? .none
        case .other, .unknown:
            switch presentationMode {
            case "error":
                return .card(.error(
                    StateDetailBody.fallbackErrorMessage(type: "", state: payload),
                    dismissible: false))
            case "needs_action":
                return .card(.needsAction(
                    icon: "person.crop.circle.badge.exclamationmark",
                    title: "Action needed",
                    detail: nil,
                    footnote: StateCardText.unknownStateFootnote))
            default:
                return agentWorking ? status("Working…") : .none
            }
        case .idle, .awaitingLlm, .awaitingContinuation, .terminal, .completed:
            return agentWorking ? status("Working…") : .none
        }
    }

    private static func status(_ text: String) -> StateDetail {
        .working(.status(text), completed: nil)
    }

    /// The parent's pending runs, in its order, that have live activity.
    private static func subAgentLines(
        payload: JSONValue?, activity: [String: SubAgentActivity]
    ) -> [SubAgentLine] {
        guard !activity.isEmpty else { return [] }
        return (payload?["pending"]?.arrayValue ?? []).compactMap { pending in
            guard let agentId = pending["agent_id"]?.stringValue,
                  let live = activity[agentId]
            else { return nil }
            let task = (pending["task"]?.stringValue ?? "")
                .split(whereSeparator: \.isNewline)
                .first
                .map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
            return SubAgentLine(task: task, activity: live)
        }
    }
}

/// One pending child's live status line, as the web's pending sub-agent card
/// words it:
/// - backing off: `retry 2/3 server error in 3s`
/// - retry in flight: `attempt 2/3 (server error) · 4m 10s`
/// - running a tool: `Running bash · 12s`
/// - otherwise: the child's state line and the time it has been in it, `Thinking… · 42s`
enum SubAgentStatusText {
    static func line(_ activity: SubAgentActivity, now: Date) -> String {
        if let retry = activity.retry, let retryAt = retry.retryAt {
            let attempt = "\(retry.attempt)/\(retry.maxAttempts)"
            if now < retryAt {
                let wait = Int(ceil(retryAt.timeIntervalSince(now)))
                return "retry \(attempt) \(retry.reason.text) in \(elapsed(seconds: wait))"
            }
            let inFlight = Int(now.timeIntervalSince(retryAt))
            return "attempt \(attempt) (\(retry.reason.text)) · \(elapsed(seconds: inFlight))"
        }
        let phase = phaseText(state: activity.state, tool: activity.tool, now: now)
        guard let since = activity.stateUpdatedAt else { return phase }
        return "\(phase) · \(elapsed(seconds: max(0, Int(now.timeIntervalSince(since)))))"
    }

    /// `42s`, `4m 10s`, `4m`, `1h 02m`.
    static func elapsed(seconds: Int) -> String {
        if seconds < 60 { return "\(seconds)s" }
        if seconds < 3600 {
            let rest = seconds % 60
            return rest > 0 ? "\(seconds / 60)m \(rest)s" : "\(seconds / 60)m"
        }
        let minutes = (seconds % 3600) / 60
        return "\(seconds / 3600)h \(minutes < 10 ? "0" : "")\(minutes)m"
    }

    /// The line the state area would show for the child's state kind, or the
    /// tool it is running.
    static func phaseText(state kind: String?, tool: String?, now: Date) -> String {
        if let tool {
            return "Running \(tool.replacingOccurrences(of: "_", with: " "))"
        }
        // A bare kind has no counts for the state area's tool or sub-agent lines.
        switch kind {
        case "tool_executing": return "Running tool"
        case "awaiting_sub_agents": return "Running sub-agents"
        default: break
        }
        let state = ConversationState.parse(kind.map(JSONValue.string))
        switch StateDetail.resolve(
            state: state, presentationMode: "working", agentWorking: true, payload: nil) {
        case .working(let line, _):
            return line.text(now: now)
        case .card(.error):
            return StateCardText.errorTitle
        case .none, .card, .openConversation:
            return "Waiting"
        }
    }
}

/// The words the state cards add around server text.
enum StateCardText {
    static let openConversation = "Open new conversation"
    static let creationCancelledTitle = "Conversation creation cancelled"
    static let creationCancelledFootnote = "Start over or discard it from the web UI."
    static let continuationFailedTitle = "Continuation summary failed"
    static let retrySummary = "Retry summary"
    static let openingPendingTitle = "Continuation opening not sent"
    static let openingPendingDetail = "The new conversation exists, but its opening handoff was not sent."
    static let retryOpening = "Retry saved handoff"
    static let continuationTitle = "Context exhausted"
    static let continueHere = "Continue"
    static let continuationFootnote = "Continues in a new conversation that opens with this handoff. To edit the handoff, use the web UI."
    static let loadingHandoff = "Loading the handoff…"
    static let continuationOffline = "Offline — this needs a connection and is never queued."
    static let continuationConflictFootnote = "Revise the handoff from the web UI."
    static let unknownStateFootnote = "This app does not know this state yet. Handle it from the web UI."
    static let errorTitle = "Agent error"
    static let unrecognizedError = "Something went wrong. See the web UI."
    static let dismissError = "Dismiss error"

    static let emptyTitle = "The agent is waiting for a response"
    static let emptyDetail = "The question payload is empty. Dismiss it to unblock the conversation."
    static let dismissQuestion = "Dismiss question"
    static let emptyConfirm = "Dismiss this unanswered prompt?"
    static let emptyOffline = "Offline — dismissal needs a connection and is never queued."

    static let taskTitle = "Task plan awaiting approval"
    static let untitledTask = "(untitled task)"
    static let showFullPlan = "Show full plan"
    static let showLess = "Show less"
    static let feedbackPrompt = "What should change?"
    static let reject = "Reject"
    static let requestChanges = "Request changes"
    static let sendChanges = "Send changes"
    static let approve = "Approve…"
    static let approveHere = "Continue"
    static let approveCompact = "Compact and continue"
    static let taskOffline = "Offline — approval needs a connection and is never queued."
    static let rejectConfirm = "Reject this task plan?"
    static let rejectPlan = "Reject plan"

    static func questionTitle(count: Int) -> String {
        count == 1 ? "The agent asked a question" : "The agent asked \(count) questions"
    }
    static let dismissQuestions = "Dismiss"
    static let sendAnswers = "Send answers"
    static let questionOffline = "Offline — answering needs a connection and is never queued."
    static let confirming = "Checking with the server that this is still current…"
    static let questionConfirm = "Dismiss without answering? The conversation will return to idle."
    static let questionConfirmButton = "Dismiss questions"
    static let selectAll = "select all that apply"
    static let other = "Other…"
    static let answerPrompt = "Your answer"
    static let addNote = "Add a note"
    static let noteTitle = "Note on this answer"
    static let notePrompt = "A note for the agent on this answer"
}
