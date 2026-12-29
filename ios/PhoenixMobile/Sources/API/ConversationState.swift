import Foundation

enum ConversationErrorKind: String, Equatable {
    case auth
    case rateLimit = "rate_limit"
    case usageLimitReached = "usage_limit_reached"
    case network
    case invalidRequest = "invalid_request"
    case promptRejected = "prompt_rejected"
    case invalidResponse = "invalid_response"
    case serverError = "server_error"
    case serverOverloaded = "server_overloaded"
    case timedOut = "timed_out"
    case cancelled
    case subAgentError = "sub_agent_error"
    case contextExhausted = "context_exhausted"
    case contextCapacityConflict = "context_capacity_conflict"
    case plannedContextPressure = "planned_context_pressure"
    case outputTokensExhausted = "output_tokens_exhausted"
    case turnLimitExhausted = "turn_limit_exhausted"
    case contentFilter = "content_filter"
    case connectivityUnavailable = "connectivity_unavailable"
    case unknown

    var isUserResumable: Bool {
        switch self {
        case .auth, .rateLimit, .usageLimitReached, .network,
             .promptRejected, .invalidRequest, .invalidResponse, .serverError,
             .serverOverloaded, .timedOut, .connectivityUnavailable, .outputTokensExhausted:
            return true
        case .cancelled, .subAgentError, .contextExhausted, .contextCapacityConflict,
             .plannedContextPressure, .turnLimitExhausted, .contentFilter, .unknown:
            return false
        }
    }
}

/// Typed view of the server's conversation state — the discriminated union
/// `ConvState` (mirrored by `ConversationState` in ui/src/api.ts).
///
/// The pattern (shared with PhoenixEvent and the tool-renderer dispatch):
/// variants this client understands become typed cases with just the fields
/// the UI consumes; a recognized-but-unhandled variant lands in
/// `.other(type:)` so it can still be labeled; an unparseable payload lands
/// in `.unknown`. A newer server can therefore never break rendering — it
/// only degrades it.
///
/// Note: whether the agent is *busy* comes from the server's
/// `presentation_mode`, not from this type — don't re-derive it here.
enum ConversationState: Equatable {
    case idle
    case awaitingLlm
    /// Covers `llm_requesting` and `seeded_llm_requesting` (identical for
    /// display purposes).
    case llmRequesting(attempt: Int)
    case serverOverloadRetrying(attempt: Int, maxAttempts: Int, retryAt: String?, continuationTarget: Bool)
    case toolExecuting(toolName: String, pendingCount: Int, completedCount: Int)
    case awaitingSubAgents(pendingCount: Int, completedCount: Int)
    case awaitingContinuation
    case awaitingUserResponse(questions: [UserQuestion], requestId: String?)
    case awaitingTaskApproval(title: String, priority: String, plan: String)
    case awaitingRecovery(message: String)
    case provisioning(jobId: String)
    case error(message: String, kind: ConversationErrorKind)
    case creationFailed(message: String)
    /// Creation was stopped before the conversation began; the prompt it was asked with.
    case creationCancelled(prompt: String?)
    case contextExhausted(summary: String?)
    /// The continuation summary failed and can be retried; with `.contextCapacityConflict`
    /// the input and its output cannot fit, so the handoff is revised instead.
    case recoverableContinuationFailure(message: String, kind: ConversationErrorKind)
    case cancelling
    case cancellingTool
    case cancellingSubAgents
    case terminal
    case handedOff(successorConversationId: String?)
    /// A sub-agent that finished.
    case completed
    /// A sub-agent that ended in failure.
    case failed(message: String)
    /// Recognized envelope, variant without a typed case yet.
    case other(type: String)
    /// Payload didn't match the envelope at all (nil, or no type name).
    case unknown

    /// Parse the wire `state` value: either a bare string (legacy) or a
    /// `{ "type": ..., ...fields }` object.
    static func parse(_ json: JSONValue?) -> ConversationState {
        guard let json else { return .unknown }
        guard let type = json.stringValue ?? json["type"]?.stringValue else {
            return .unknown
        }
        switch type {
        case "idle":
            return .idle
        case "awaiting_llm":
            return .awaitingLlm
        case "llm_requesting", "seeded_llm_requesting":
            return .llmRequesting(attempt: json["attempt"]?.intValue ?? 1)
        case "server_overload_retrying":
            return .serverOverloadRetrying(
                attempt: json["retry"]?["attempt"]?.intValue ?? json["attempt"]?.intValue ?? 1,
                maxAttempts: json["max_attempts"]?.intValue ?? 5,
                retryAt: json["retry"]?["phase"]?["retry_at"]?.stringValue
                    ?? json["retry_at"]?.stringValue,
                continuationTarget: json["target"]?.stringValue == "continuation"
                    || json["retry"]?["target"]?["type"]?.stringValue == "continuation")
        case "tool_executing":
            return .toolExecuting(
                toolName: json["current_tool"]?["name"]?.stringValue ?? "tool",
                pendingCount: (json["remaining_tools"]?.arrayValue?.count ?? 0) + (json["current_tool"] == nil ? 0 : 1),
                completedCount: json["completed_results"]?.arrayValue?.count ?? 0)
        case "awaiting_sub_agents":
            return .awaitingSubAgents(
                pendingCount: json["pending"]?.arrayValue?.count ?? 0,
                completedCount: json["completed_results"]?.arrayValue?.count ?? 0)
        case "awaiting_continuation":
            return .awaitingContinuation
        case "awaiting_user_response":
            let questions = (json["questions"]?.arrayValue ?? [])
                .compactMap(UserQuestion.parse)
            return .awaitingUserResponse(
                questions: questions,
                requestId: json["request_id"]?.stringValue)
        case "awaiting_task_approval":
            guard let title = json["title"]?.stringValue,
                  let priority = json["priority"]?.stringValue,
                  let plan = json["plan"]?.stringValue
            else { return .other(type: type) }
            return .awaitingTaskApproval(
                title: title, priority: priority, plan: plan)
        case "awaiting_recovery":
            return .awaitingRecovery(
                message: json["message"]?.stringValue ?? "Recovery in progress")
        case "provisioning":
            guard let jobId = json["job_id"]?.stringValue, !jobId.isEmpty else {
                return .other(type: type)
            }
            return .provisioning(jobId: jobId)
        case "error":
            let errorKind = json["error_kind"]?.stringValue
                .flatMap(ConversationErrorKind.init(rawValue:)) ?? .unknown
            return .error(
                message: json["message"]?.stringValue ?? "Unknown error",
                kind: errorKind)
        case "creation_failed":
            return .creationFailed(
                message: json["error"]?.stringValue
                    ?? json["message"]?.stringValue
                    ?? "Conversation creation failed")
        case "creation_cancelled":
            return .creationCancelled(prompt: json["prompt"]?.stringValue)
        case "context_exhausted":
            return .contextExhausted(summary: json["summary"]?.stringValue)
        case "recoverable_continuation_failure":
            guard let failure = json["failure"], let message = failure["message"]?.stringValue else {
                return .other(type: type)
            }
            return .recoverableContinuationFailure(
                message: message,
                kind: failure["error_kind"]?.stringValue.flatMap(ConversationErrorKind.init(rawValue:)) ?? .unknown)
        case "completed":
            return .completed
        case "failed":
            return .failed(message: json["error"]?.stringValue ?? "The sub-agent failed")
        case "cancelling":
            return .cancelling
        case "cancelling_tool":
            return .cancellingTool
        case "cancelling_sub_agents":
            return .cancellingSubAgents
        case "terminal":
            return .terminal
        case "handed_off":
            return .handedOff(successorConversationId: json["successor_conv_id"]?.stringValue)
        default:
            return .other(type: type)
        }
    }
    /// Mirrors the server's chat/steering acceptance families. Plain
    /// cancellation rejects chat, while tool and sub-agent cancellation
    /// still accept a follow-up for after the current turn.
    var acceptsChatMessage: Bool {
        switch self {
        case .idle, .llmRequesting, .toolExecuting,
             .awaitingSubAgents, .cancellingTool, .cancellingSubAgents:
            return true
        case .serverOverloadRetrying(_, _, _, let continuationTarget):
            return !continuationTarget
        case .error(_, let kind):
            return kind.isUserResumable
        case .awaitingLlm, .awaitingContinuation, .cancelling,
             .awaitingUserResponse, .awaitingTaskApproval,
             .awaitingRecovery, .provisioning,
             .contextExhausted, .recoverableContinuationFailure,
             .creationFailed, .creationCancelled, .terminal, .handedOff, .completed, .failed,
             .other, .unknown:
            return false
        }
    }

    var isCancellable: Bool {
        switch self {
        case .llmRequesting, .serverOverloadRetrying, .toolExecuting, .awaitingSubAgents,
             .awaitingTaskApproval,
             .awaitingRecovery, .provisioning:
            return true
        case .idle, .awaitingLlm, .awaitingContinuation,
             .awaitingUserResponse, .error, .creationFailed, .creationCancelled, .contextExhausted,
             .recoverableContinuationFailure, .cancelling,
             .cancellingTool, .cancellingSubAgents, .terminal, .handedOff, .completed, .failed,
             .other, .unknown:
            return false
        }
    }

    var isProvisioningCreationShell: Bool {
        if case .provisioning = self { return true }
        return false
    }

    var isKnownWorkingState: Bool {
        switch self {
        case .awaitingLlm, .llmRequesting, .serverOverloadRetrying, .toolExecuting,
             .awaitingSubAgents, .awaitingContinuation, .awaitingRecovery,
             .provisioning, .cancelling,
             .cancellingTool, .cancellingSubAgents:
            return true
        default:
            return false
        }
    }
}

/// One question from an awaiting_user_response state (mirror of
/// `UserQuestion` in ui/src/api.ts). Answer encoding rules live in
/// QuestionAnswers.
struct UserQuestion: Equatable, Hashable {
    struct Option: Equatable, Hashable {
        var label: String
        var description: String
        /// What choosing the option would look like (code, a layout), as the agent wrote it.
        var preview: String? = nil
    }

    var question: String
    var header: String
    var options: [Option]
    var multiSelect: Bool

    static func parse(_ json: JSONValue) -> UserQuestion? {
        guard let question = json["question"]?.stringValue else { return nil }
        return UserQuestion(
            question: question,
            header: json["header"]?.stringValue ?? "",
            options: (json["options"]?.arrayValue ?? []).compactMap { option in
                guard let label = option["label"]?.stringValue else { return nil }
                return Option(
                    label: label,
                    description: option["description"]?.stringValue ?? "",
                    preview: option["preview"]?.stringValue)
            },
            multiSelect: json["multiSelect"]?.boolValue ?? false)
    }
}

/// Pure answer-map encoding, matching the web QuestionPanel's contract:
/// answers are keyed by question text; a single-select answer is the chosen
/// option label (or the free "Other" text); a multi-select answer joins the
/// chosen labels with ", ", appending trimmed "Other" text when present.
enum QuestionAnswers {
    /// nil when any question is unanswered (no selection and no Other text).
    static func encode(
        questions: [UserQuestion],
        selections: [String: Set<String>],
        otherTexts: [String: String]
    ) -> [String: String]? {
        var result: [String: String] = [:]
        for question in questions {
            let selected = selections[question.question] ?? []
            let other = (otherTexts[question.question] ?? "")
                .trimmingCharacters(in: .whitespacesAndNewlines)
            if question.multiSelect {
                var labels = question.options.map(\.label).filter(selected.contains)
                if !other.isEmpty { labels.append(other) }
                guard !labels.isEmpty else { return nil }
                result[question.question] = labels.joined(separator: ", ")
            } else {
                if let label = question.options.map(\.label).first(where: selected.contains) {
                    result[question.question] = label
                } else if !other.isEmpty {
                    result[question.question] = other
                } else {
                    return nil
                }
            }
        }
        return result
    }

    /// What to send with the answers, by question text, as the web's question panel
    /// sends it: selected preset labels, trimmed Other custom text, trimmed note, and
    /// for a single-select preset the chosen option's preview. An unanswered question
    /// with no note is left out.
    static func annotations(
        questions: [UserQuestion],
        selections: [String: Set<String>],
        otherTexts: [String: String] = [:],
        notes: [String: String]
    ) -> [String: QuestionAnnotation] {
        var result: [String: QuestionAnnotation] = [:]
        for question in questions {
            let note = (notes[question.question] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let chosen = selections[question.question] ?? []
            let other = (otherTexts[question.question] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let selectedLabels: [String]
            let customAnswer: String?
            let preview: String?
            if question.multiSelect {
                selectedLabels = question.options.map(\.label).filter(chosen.contains)
                customAnswer = other.isEmpty ? nil : other
                preview = nil
            } else if let label = question.options.map(\.label).first(where: chosen.contains) {
                selectedLabels = [label]
                customAnswer = nil
                preview = question.options.first { $0.label == label }?.preview
            } else {
                selectedLabels = []
                customAnswer = other.isEmpty ? nil : other
                preview = nil
            }
            let hasAnswer = !selectedLabels.isEmpty || customAnswer != nil
            let annotation = QuestionAnnotation(
                notes: note.isEmpty ? nil : note,
                preview: preview,
                selectedOptions: hasAnswer ? selectedLabels : nil,
                customAnswer: customAnswer
            )
            if annotation.notes != nil || annotation.preview != nil
                || annotation.selectedOptions != nil || annotation.customAnswer != nil
            {
                result[question.question] = annotation
            }
        }
        return result
    }
}

/// The server's QuestionAnnotation: what goes with one answer besides the answer.
struct QuestionAnnotation: Equatable, Hashable {
    var notes: String?
    var preview: String?
    var selectedOptions: [String]?
    var customAnswer: String?

    var wire: [String: Any] {
        var result: [String: Any] = [:]
        if let notes { result["notes"] = notes }
        if let preview { result["preview"] = preview }
        if let selectedOptions { result["selected_options"] = selectedOptions }
        if let customAnswer { result["custom_answer"] = customAnswer }
        return result
    }
}
