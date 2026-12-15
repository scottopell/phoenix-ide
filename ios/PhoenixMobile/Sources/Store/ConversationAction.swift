import Foundation

struct TaskFeedback: Equatable {
    let text: String

    init?(_ raw: String) {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        self.text = text
    }
}

/// Session-scoped operations invoked by conversation controls.
enum ConversationAction: Equatable {
    /// Stop the in-flight agent turn.
    case cancel
    /// Clear a user-resumable error state so the conversation accepts
    /// input again. The server 409s for non-resumable errors.
    case dismissError
    /// Approve the proposed task plan (awaiting_task_approval only; the
    /// server 400s otherwise, e.g. when another client already decided).
    case approveTask(handoff: TaskApprovalHandoff)
    /// Reject the proposed task plan.
    case rejectTask
    /// Send the plan back with free-text change requests; the agent
    /// revises and re-proposes.
    case provideTaskFeedback(TaskFeedback)
    /// Answer the agent's questions (awaiting_user_response). Answers are
    /// keyed by question text, encoded per QuestionAnswers.
    /// `annotations`: what goes with each answer, by question text (`QuestionAnswers.annotations`).
    case respondToQuestions(
        requestId: String?, answers: [String: String], annotations: [String: QuestionAnnotation] = [:])
    /// Dismiss the questions without answering and return the conversation to idle.
    case dismissQuestion(requestId: String?)
    /// Continue a context-exhausted conversation in a new one, opening with `handoff`;
    /// `summaryMessageID` is the summary it is, when it is the generated one.
    case continueConversation(handoff: String, summaryMessageID: String?)
    /// Generate the continuation summary again after it failed.
    case retryContinuationSummary
    /// Send the saved opening handoff of `predecessor`'s continuation again, after it was
    /// not sent.
    case retryContinuationOpening(predecessor: String)

    /// A continuation leaves this conversation's state as it is: its answer names the
    /// conversation to open.
    var waitsForAuthoritativeStateChange: Bool {
        switch self {
        case .continueConversation, .retryContinuationOpening: return false
        default: return true
        }
    }
}

/// Delivery classification for user-authored iOS operations.
enum ClientOperation {
    case chat
    case archive
    case close
    case readState
    case rename
    case conversationAction(ConversationAction)

    enum DeliveryPolicy: Equatable {
        case onlineOnly
        case outboxed
    }

    var policy: DeliveryPolicy {
        switch self {
        case .chat:
            return .outboxed
        case .archive, .close, .readState, .rename, .conversationAction:
            return .onlineOnly
        }
    }
}

enum TaskApprovalHandoff: String, Equatable {
    case continueInCurrentConversation = "continue_in_current_conversation"
    case compactAndContinue = "compact_and_continue"
}

/// Whether a conversation's state controls can act, and if not, why.
enum ActionReadiness: Equatable {
    /// The state shown is the server's current one.
    case ready
    /// The state shown is from the cache until the server's snapshot confirms it.
    case confirming
    /// The conversation takes no actions (deleted, archived, archiving).
    case closed
}
