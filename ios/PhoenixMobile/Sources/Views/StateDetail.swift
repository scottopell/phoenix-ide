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

        func text(now: Date) -> String {
            switch self {
            case .tool(let text), .status(let text):
                return text
            case .overloadRetry(let attempt, let maxAttempts, let retryAt):
                return StateDetailBody.overloadRetryText(
                    attempt: attempt, maxAttempts: maxAttempts, retryAt: retryAt, now: now)
            }
        }
    }

    enum Card: Equatable {
        case questions([UserQuestion], requestId: String?)
        case emptyQuestions(requestId: String?)
        case taskApproval(title: String, priority: String, plan: String)
        case needsAction(icon: String, title: String, detail: String?, footnote: String)
        case error(String, dismissible: Bool)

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
            }
        }
    }

    case none
    /// `completed` is evidence of progress (REQ-API-011).
    case working(Line, completed: String?)
    case card(Card)
    case openConversation(String)

    static func resolve(
        state: ConversationState, presentationMode: String, agentWorking: Bool, payload: JSONValue?
    ) -> StateDetail {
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
            return status("Sub-agents: \(completed) done, \(pending) running")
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
        case .contextExhausted(let summary):
            return presentationMode == "done" ? .none : .card(.needsAction(
                icon: "arrow.triangle.2.circlepath",
                title: "Context exhausted",
                detail: summary,
                footnote: "Continue this work from the web UI."))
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
                    footnote: "Handle this from the web UI."))
            default:
                return agentWorking ? status("Working…") : .none
            }
        case .idle, .awaitingLlm, .awaitingContinuation, .terminal:
            return agentWorking ? status("Working…") : .none
        }
    }

    private static func status(_ text: String) -> StateDetail {
        .working(.status(text), completed: nil)
    }
}

/// The words the state cards add around server text.
enum StateCardText {
    static let openConversation = "Open new conversation"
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
    static let questionConfirm = "Dismiss without answering? The conversation will return to idle."
    static let questionConfirmButton = "Dismiss questions"
    static let selectAll = "select all that apply"
    static let other = "Other…"
    static let answerPrompt = "Your answer"
}
