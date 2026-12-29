import Foundation

// Wire types for the Phoenix HTTP API. Field names match the server's JSON
// (snake_case) so no key-mapping strategy is needed. Fields the app doesn't
// consume are omitted — unknown keys are ignored by JSONDecoder.

enum ServerTimestamp {
    static func parse(_ value: String) -> Date? {
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = fractional.date(from: value) { return date }

        return ISO8601DateFormatter().date(from: value)
    }
}

struct Conversation: Codable, Identifiable, Equatable, Hashable, Sendable {
    /// Transcript-row identity. This remains the owner for `ConversationSession`,
    /// SSE routes, message snapshots, and outboxes.
    var id: String
    /// Durable aggregate identity for user-facing list/cache ownership.
    /// additive-optional: legacy `/api/conversations` rows omit it; nil means
    /// the transcript-row id is the only available identity.
    var product_conversation_id: String?
    var chain_root_id: String?
    var slug: String?
    var title: String?
    var model: String?
    var cwd: String?
    // additive-optional: older persisted rows omit worktree_path; nil falls back to cwd.
    var worktree_path: String?
    var created_at: String?
    var updated_at: String?
    var message_count: Int?
    var state: JSONValue?
    var state_updated_at: String?
    var branch_name: String?
    var task_title: String?
    var archived: Bool?
    // Additive optional for pre-aggregate persisted list/session caches (REQ-IOS-014).
    var product_close_action: ProductConversationCloseAction?
    var project_name: String?
    var conv_mode_label: String?
    /// Server-derived display mode: idle | working | needs_action | error |
    /// done. Authoritative over any client-side guess from `state` — e.g. a
    /// `context_exhausted` conversation is needs-action until continued,
    /// done after, which is not decidable from the state type alone.
    var presentation_mode: String?
    /// Server-derived "user must act" flag paired with presentation_mode.
    var requires_action: Bool?
    var transcript_generation: Int64?
    /// The conversation this one was continued in, once a context continuation exists.
    // additive-optional: the snapshot cache predates it; nil reads as not continued.
    var continued_in_conv_id: String?
    // additive-optional: older persisted rows omit role; nil is correct.
    var runtime_role: String?
    /// The server response that supplied `product_conversation_id`, set when a
    /// row is built from one. Conversation payloads never carry it.
    // additive-optional: rows cached before the field have none, and
    // `serverIdentity` then accepts only an identity that differs from the row.
    var identity_source: String?

    static let listIdentitySource = "list"

    /// The ProductConversation identity a server response supplied. A row id
    /// standing in for a missing identity is not one, and after the migration
    /// that kept root row ids as identities, equality cannot tell them apart.
    var serverIdentity: String? {
        guard let product_conversation_id else { return nil }
        return identity_source != nil || product_conversation_id != id
            ? product_conversation_id : nil
    }

    /// ProductConversation aggregate identity when present; transcript-row
    /// fallback preserves compatibility with cached legacy rows.
    var aggregateIdentity: String { product_conversation_id ?? id }

    /// Canonical transcript row for list navigation. Aggregate-backed rows use
    /// the latest transcript row; legacy rows fall back to their own id.
    var transcriptRowIdentity: String { id }

    var isCoordinator: Bool { runtime_role == "coordinator" }

    /// The confirmed active server workspace or Coordinator Home root directory for
    /// root-bound read-only document opening. Nil for archived conversations or when
    /// no non-root absolute path was supplied by the server.
    var activeFileRoot: String? {
        guard archived != true else { return nil }
        let raw = isCoordinator ? cwd : (worktree_path ?? cwd)
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"), trimmed != "/" else { return nil }
        return trimmed
    }

    /// A closed conversation is never unread, whatever read state the server has
    /// for it (REQ-IOS-023).
    var canBeUnread: Bool { archived != true }

    func adopting(_ identity: String, source: String?) -> Conversation {
        var copy = self
        copy.product_conversation_id = identity
        copy.identity_source = source
        return copy
    }

    /// `state` is a discriminated union on the wire — either a bare string
    /// or `{ "type": "...", ... }`. Both shapes collapse to the type name.
    var stateType: String? {
        if let s = state?.stringValue { return s }
        return state?["type"]?.stringValue
    }

    /// Short label for list rows: task title, server title, then cwd tail.
    var displayTitle: String {
        if let title = task_title, !title.isEmpty { return title }
        if let title, !title.isEmpty { return title }
        if let cwd, !cwd.isEmpty {
            return (cwd as NSString).lastPathComponent
        }
        if let slug, !slug.isEmpty { return slug }
        return id
    }

    /// Stable secondary label for list rows. Legacy/imported rows can have
    /// a null slug, so identity is the lossless floor.
    var displaySlug: String { slug.flatMap { $0.isEmpty ? nil : $0 } ?? id }

    var updatedAtDate: Date? {
        updated_at.flatMap { ServerTimestamp.parse($0) }
    }
}

struct ProductConversationListResponse: Codable, Equatable, Sendable {
    var product_conversations: [ProductConversationListRow]
    var coordinator: CoordinatorListEntry?
}

struct CoordinatorListEntry: Codable, Equatable, Sendable {
    var product_conversation_id: String
    var read_state: ProductConversationReadState
}

enum ProductConversationUnreadReason: String, Codable, Equatable, Sendable {
    case marked
    case newActivity = "new_activity"
}

/// Server-authoritative read state of a ProductConversation (REQ-CONV-027).
enum ProductConversationReadState: Codable, Equatable, Sendable {
    case read
    case unread(ProductConversationUnreadReason)

    private enum CodingKeys: String, CodingKey { case state, reason }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(String.self, forKey: .state) {
        case "read":
            self = .read
        case "unread":
            self = .unread(try container.decode(ProductConversationUnreadReason.self, forKey: .reason))
        case let other:
            throw DecodingError.dataCorruptedError(
                forKey: .state, in: container, debugDescription: "unknown read state \(other)")
        }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .read:
            try container.encode("read", forKey: .state)
        case .unread(let reason):
            try container.encode("unread", forKey: .state)
            try container.encode(reason, forKey: .reason)
        }
    }

    var unreadReason: ProductConversationUnreadReason? {
        if case .unread(let reason) = self { return reason }
        return nil
    }
}

/// Why the client advances the read cursor. Only `acknowledged` clears an
/// explicit unread mark; `observed` never undoes a mark set elsewhere.
enum ProductConversationReadAdvance: String, Sendable {
    case acknowledged
    case observed
}

/// `GET /api/recent-management-root-suggestions` (wire type
/// `RecentManagementRootSuggestionsResponse` in ui/src/api.ts).
struct RecentDirectorySuggestions: Decodable, Sendable {
    struct Suggestion: Decodable, Sendable { let path: String }
    let suggestions: [Suggestion]
    var paths: [String] { suggestions.map(\.path) }
}

struct ProductConversationListRow: Codable, Equatable, Sendable {
    var product_conversation_id: String
    var canonical_route: String
    var canonical_root: ProductConversationTranscriptRow
    var lifecycle: ProductConversationLifecycle
    var latest_transcript_row_id: String
    var updated_at: String
    var presentation: ProductConversationPresentation
    var read_state: ProductConversationReadState
    var cached_pr: ProductConversationPr?
}

/// Cached pull request for a ProductConversation's work scope
/// (wire type ui/src/generated/ProductConversationPrView.ts).
struct ProductConversationPr: Codable, Equatable, Sendable {
    enum DisplayState: String, Codable, Equatable, Sendable {
        case open, draft, merged, closed
    }

    enum FeedbackStatus: String, Codable, Equatable, Sendable {
        case open
        case inProgress = "in_progress"
        case approved
    }

    var number: UInt32
    var title: String
    var url: String
    var display_state: DisplayState
    var base: String
    var head: String
    var feedback_status: FeedbackStatus
}

struct ProductConversationSnapshot: Codable, Equatable, Sendable {
    var product_conversation_id: String
    var close: ProductConversationClose?
    var canonical_route: String
    var requested_transcript_row_id: String
    var canonical_root: ProductConversationTranscriptRow
    var ordinary_lifecycle: ProductConversationOrdinaryLifecycle
    var latest_transcript_row_id: String
    var writable_transcript_row_id: String?
    var updated_at: String
    var presentation: ProductConversationPresentation
    var work_identity: ProductConversationWorkIdentity?
    var source: ProductConversationSource?
    var chain_qa_compatibility: ProductConversationChainQaCompatibility?
    var segments: [ProductConversationSegment]
    var before: String?
    var has_older: Bool
    /// The opening of the product conversation's latest continuation.
    var latest_opening: ContinuationOpening
}

/// Whether a continuation's opening handoff was sent, as the server read it
/// (`ContinuationOpeningRead`).
enum ContinuationOpening: Codable, Equatable, Sendable {
    struct Edge: Codable, Equatable, Sendable {
        var product_conversation_id: String
        var predecessor_transcript_row_id: String
        var successor_transcript_row_id: String
        var continuation_message_id: String
    }

    case none
    /// The continuation exists and its opening has not been accepted.
    case pending(Edge)
    case accepted(Edge)
    /// A status newer than the app.
    case unknown(String)

    private enum CodingKeys: String, CodingKey { case status, edge }

    init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let status = try container.decode(String.self, forKey: .status)
        switch status {
        case "none": self = .none
        case "pending": self = .pending(try container.decode(Edge.self, forKey: .edge))
        case "accepted": self = .accepted(try container.decode(Edge.self, forKey: .edge))
        default: self = .unknown(status)
        }
    }

    func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .none: try container.encode("none", forKey: .status)
        case .pending(let edge):
            try container.encode("pending", forKey: .status)
            try container.encode(edge, forKey: .edge)
        case .accepted(let edge):
            try container.encode("accepted", forKey: .status)
            try container.encode(edge, forKey: .edge)
        case .unknown(let status): try container.encode(status, forKey: .status)
        }
    }

    /// The opening of the continuation of `transcript` is not sent.
    func isPending(after transcript: String) -> Bool {
        if case .pending(let edge) = self { return edge.predecessor_transcript_row_id == transcript }
        return false
    }
}

struct ProductConversationTranscriptRow: Codable, Equatable, Sendable {
    var transcript_row_id: String
    var slug: String?
    var title: String?
}

enum ProductConversationOrdinaryLifecycle: String, Codable, Equatable, Sendable {
    case open
    case history
}

enum ProductConversationLifecycle: Codable, Equatable, Sendable {
    case open(closeAction: ProductConversationCloseAction)
    case history

    private enum CodingKeys: String, CodingKey { case state, close_action }
    private enum State: String, Codable { case open, history }

    init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(State.self, forKey: .state) {
        case .open:
            self = .open(closeAction: try container.decode(ProductConversationCloseAction.self, forKey: .close_action))
        case .history:
            self = .history
        }
    }

    func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .open(let closeAction):
            try container.encode(State.open, forKey: .state)
            try container.encode(closeAction, forKey: .close_action)
        case .history:
            try container.encode(State.history, forKey: .state)
        }
    }
}

enum ProductConversationCloseAction: Codable, Equatable, Hashable, Sendable {
    case available
    case unavailable(reason: ProductConversationCloseUnavailableReason)

    private enum CodingKeys: String, CodingKey { case availability, reason }
    private enum Availability: String, Codable { case available, unavailable }

    init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(Availability.self, forKey: .availability) {
        case .available:
            self = .available
        case .unavailable:
            self = .unavailable(reason: try container.decode(ProductConversationCloseUnavailableReason.self, forKey: .reason))
        }
    }

    func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .available:
            try container.encode(Availability.available, forKey: .availability)
        case .unavailable(let reason):
            try container.encode(Availability.unavailable, forKey: .availability)
            try container.encode(reason, forKey: .reason)
        }
    }
}

enum ProductConversationCloseUnavailableReason: String, Codable, Equatable, Hashable, Sendable {
    case active_close_attempt
    case awaiting_task_approval
    case awaiting_continuation
    case handed_off_without_continuation
}

enum ProductConversationPresentation: Codable, Equatable, Sendable {
    case needsAction(displayName: String)
    case state(displayName: String, presentationMode: String)

    private enum CodingKeys: String, CodingKey {
        case kind
        case display_name
        case presentation_mode
    }

    private enum Kind: String, Codable {
        case needs_action
        case state
    }

    init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(Kind.self, forKey: .kind) {
        case .needs_action:
            self = .needsAction(displayName: try container.decode(String.self, forKey: .display_name))
        case .state:
            self = .state(
                displayName: try container.decode(String.self, forKey: .display_name),
                presentationMode: try container.decode(String.self, forKey: .presentation_mode))
        }
    }

    func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .needsAction(let displayName):
            try container.encode(Kind.needs_action, forKey: .kind)
            try container.encode(displayName, forKey: .display_name)
        case .state(let displayName, let presentationMode):
            try container.encode(Kind.state, forKey: .kind)
            try container.encode(displayName, forKey: .display_name)
            try container.encode(presentationMode, forKey: .presentation_mode)
        }
    }
}

struct ProductConversationWorkIdentity: Codable, Equatable, Sendable {
    var work_transcript_row_id: String
    var worktree_path: String
    var branch_name: String?
    var base_branch: String
    var task_id: String?
    var task_title: String?
}

enum ProductConversationSource: Codable, Equatable, Sendable {
    case present(
        sourceProductConversationId: String,
        sourceConversationId: String,
        relation: ProductConversationSourceRelation,
        relationKey: String)
    case deleted(
        sourceProductConversationId: String,
        sourceConversationId: String,
        relation: ProductConversationSourceRelation,
        relationKey: String)

    private enum CodingKeys: String, CodingKey {
        case status
        case source_product_conversation_id
        case source_conversation_id
        case relation
        case relation_key
    }

    private enum Status: String, Codable {
        case present
        case deleted
    }

    init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let sourceProductConversationId = try container.decode(String.self, forKey: .source_product_conversation_id)
        let sourceConversationId = try container.decode(String.self, forKey: .source_conversation_id)
        let relation = try container.decode(ProductConversationSourceRelation.self, forKey: .relation)
        let relationKey = try container.decode(String.self, forKey: .relation_key)
        switch try container.decode(Status.self, forKey: .status) {
        case .present:
            self = .present(
                sourceProductConversationId: sourceProductConversationId,
                sourceConversationId: sourceConversationId,
                relation: relation,
                relationKey: relationKey)
        case .deleted:
            self = .deleted(
                sourceProductConversationId: sourceProductConversationId,
                sourceConversationId: sourceConversationId,
                relation: relation,
                relationKey: relationKey)
        }
    }

    func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .present(let sourceProductConversationId, let sourceConversationId, let relation, let relationKey):
            try container.encode(Status.present, forKey: .status)
            try container.encode(sourceProductConversationId, forKey: .source_product_conversation_id)
            try container.encode(sourceConversationId, forKey: .source_conversation_id)
            try container.encode(relation, forKey: .relation)
            try container.encode(relationKey, forKey: .relation_key)
        case .deleted(let sourceProductConversationId, let sourceConversationId, let relation, let relationKey):
            try container.encode(Status.deleted, forKey: .status)
            try container.encode(sourceProductConversationId, forKey: .source_product_conversation_id)
            try container.encode(sourceConversationId, forKey: .source_conversation_id)
            try container.encode(relation, forKey: .relation)
            try container.encode(relationKey, forKey: .relation_key)
        }
    }
}

enum ProductConversationSourceRelation: String, Codable, Equatable, Sendable {
    case approved_task
}

struct ProductConversationChainQaCompatibility: Codable, Equatable, Sendable {
    var url: String
    var root_transcript_row_id: String
}

struct ProductConversationSegment: Codable, Equatable, Sendable {
    var segment_ordinal: Int64
    var transcript_row_id: String
    var slug: String?
    var title: String?
    var messages: [Message]
    var handoff: ProductConversationHandoff?
}

enum ProductConversationHandoff: Codable, Equatable, Sendable {
    case completed(
        predecessorTranscriptRowId: String,
        successorTranscriptRowId: String,
        continuationMessageId: String,
        acceptedSuccessorMessageId: String,
        summary: String)
    case historical(
        predecessorTranscriptRowId: String,
        successorTranscriptRowId: String,
        continuationMessageId: String,
        summary: String)

    private enum CodingKeys: String, CodingKey {
        case kind
        case predecessor_transcript_row_id
        case successor_transcript_row_id
        case continuation_message_id
        case accepted_successor_message_id
        case summary
    }

    private enum Kind: String, Codable {
        case completed
        case historical
    }

    init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(Kind.self, forKey: .kind) {
        case .completed:
            self = .completed(
                predecessorTranscriptRowId: try container.decode(String.self, forKey: .predecessor_transcript_row_id),
                successorTranscriptRowId: try container.decode(String.self, forKey: .successor_transcript_row_id),
                continuationMessageId: try container.decode(String.self, forKey: .continuation_message_id),
                acceptedSuccessorMessageId: try container.decode(String.self, forKey: .accepted_successor_message_id),
                summary: try container.decode(String.self, forKey: .summary))
        case .historical:
            self = .historical(
                predecessorTranscriptRowId: try container.decode(String.self, forKey: .predecessor_transcript_row_id),
                successorTranscriptRowId: try container.decode(String.self, forKey: .successor_transcript_row_id),
                continuationMessageId: try container.decode(String.self, forKey: .continuation_message_id),
                summary: try container.decode(String.self, forKey: .summary))
        }
    }

    func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .completed(
            let predecessorTranscriptRowId,
            let successorTranscriptRowId,
            let continuationMessageId,
            let acceptedSuccessorMessageId,
            let summary
        ):
            try container.encode(Kind.completed, forKey: .kind)
            try container.encode(predecessorTranscriptRowId, forKey: .predecessor_transcript_row_id)
            try container.encode(successorTranscriptRowId, forKey: .successor_transcript_row_id)
            try container.encode(continuationMessageId, forKey: .continuation_message_id)
            try container.encode(acceptedSuccessorMessageId, forKey: .accepted_successor_message_id)
            try container.encode(summary, forKey: .summary)
        case .historical(
            let predecessorTranscriptRowId,
            let successorTranscriptRowId,
            let continuationMessageId,
            let summary
        ):
            try container.encode(Kind.historical, forKey: .kind)
            try container.encode(predecessorTranscriptRowId, forKey: .predecessor_transcript_row_id)
            try container.encode(successorTranscriptRowId, forKey: .successor_transcript_row_id)
            try container.encode(continuationMessageId, forKey: .continuation_message_id)
            try container.encode(summary, forKey: .summary)
        }
    }
}

struct ProductConversationClose: Codable, Equatable, Sendable {
    var attempt_id: String
    var phase: ProductConversationClosePhase
    var confirmation_snapshot: ProductConversationCloseInspection?
    var inspections: [ProductConversationCloseInspection]
    var losses: [ProductConversationCloseLoss]
    var residuals: [ProductConversationCloseResidual]
}

enum ProductConversationClosePhase: String, Codable, Equatable, Sendable {
    case awaiting_blocker_resolution
    case awaiting_stop_work_confirmation
    case settling_active_work
    case cancel_requested_during_settlement
    case awaiting_retirement_inspection
    case awaiting_loss_confirmation
    case retirement_requested
    case needs_repair
    case completed
}

struct ProductConversationCloseInspection: Codable, Equatable, Sendable {
    var scope: String
    var generation: String
    var fingerprint: String
}

struct ProductConversationCloseLoss: Codable, Equatable, Sendable {
    var scope: String
    var generation: String
    var category: String
    var identity: String
}

struct ProductConversationCloseResidual: Codable, Equatable, Sendable {
    var scope: String
    var resource_kind: String
    var identity: String
    var reason: String
    var detail: String?
}

struct SourceToolCall: Codable, Equatable, Sendable {
    let message_id: String
    let tool_use_id: String
}

enum InputOrigin: Codable, Equatable, Sendable {
    case unknownHistorical
    case userApi
    case internalConversation(productConversationId: String, transcriptId: String, sourceCall: SourceToolCall? = nil)
    case systemGenerated
    case slackGateway(requestId: String)
    case subscriptionEvent(eventId: String)
    case scheduledReminder(reminderId: String)
    case coordinatorQuestionReply
    case subAgentTask

    private enum CodingKeys: String, CodingKey {
        case kind, product_conversation_id, transcript_id, event_id, source_call, request_id, reminder_id
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        switch try container.decode(String.self, forKey: .kind) {
        case "unknown_historical": self = .unknownHistorical
        case "user_api": self = .userApi
        case "internal_conversation":
            self = .internalConversation(
                productConversationId: try container.decode(String.self, forKey: .product_conversation_id),
                transcriptId: try container.decode(String.self, forKey: .transcript_id),
                sourceCall: try container.decodeIfPresent(SourceToolCall.self, forKey: .source_call))
        case "system_generated": self = .systemGenerated
        case "slack_gateway":
            self = .slackGateway(requestId: try container.decode(String.self, forKey: .request_id))
        case "subscription_event":
            self = .subscriptionEvent(eventId: try container.decode(String.self, forKey: .event_id))
        case "scheduled_reminder":
            self = .scheduledReminder(reminderId: try container.decode(String.self, forKey: .reminder_id))
        case "coordinator_question_reply": self = .coordinatorQuestionReply
        case "sub_agent_task": self = .subAgentTask
        default:
            // A kind this client predates must not fail the whole response.
            self = .unknownHistorical
        }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .unknownHistorical: try container.encode("unknown_historical", forKey: .kind)
        case .userApi: try container.encode("user_api", forKey: .kind)
        case let .internalConversation(productId, transcriptId, sourceCall):
            try container.encode("internal_conversation", forKey: .kind)
            try container.encode(productId, forKey: .product_conversation_id)
            try container.encode(transcriptId, forKey: .transcript_id)
            try container.encode(sourceCall, forKey: .source_call)
        case .systemGenerated: try container.encode("system_generated", forKey: .kind)
        case let .slackGateway(requestId):
            try container.encode("slack_gateway", forKey: .kind)
            try container.encode(requestId, forKey: .request_id)
        case let .subscriptionEvent(eventId):
            try container.encode("subscription_event", forKey: .kind)
            try container.encode(eventId, forKey: .event_id)
        case let .scheduledReminder(reminderId):
            try container.encode("scheduled_reminder", forKey: .kind)
            try container.encode(reminderId, forKey: .reminder_id)
        case .coordinatorQuestionReply: try container.encode("coordinator_question_reply", forKey: .kind)
        case .subAgentTask: try container.encode("sub_agent_task", forKey: .kind)
        }
    }

    func sourceTranscriptURL(serverURL: String) -> URL? {
        guard case let .internalConversation(_, transcriptId, _) = self,
              let base = URL(string: serverURL),
              base.scheme == "https" || base.scheme == "http", base.host != nil else { return nil }
        return base.appendingPathComponent("c").appendingPathComponent(transcriptId)
    }

    func slackSourceURL(serverURL: String) -> URL? {
        guard case let .slackGateway(requestId) = self,
              let base = URL(string: serverURL),
              base.scheme == "https" || base.scheme == "http", base.host != nil else { return nil }
        return base.appendingPathComponent("api/slack-gateway/requests")
            .appendingPathComponent(requestId).appendingPathComponent("source")
    }

    func sourceCallURL(serverURL: String) -> URL? {
        guard case let .internalConversation(_, transcriptId, sourceCall) = self,
              let sourceCall, let base = sourceTranscriptURL(serverURL: serverURL),
              var components = URLComponents(url: base, resolvingAgainstBaseURL: false) else { return nil }
        components.queryItems = [URLQueryItem(name: "source_transcript", value: transcriptId), URLQueryItem(name: "source_tool", value: sourceCall.tool_use_id)]
        components.fragment = "message-\(sourceCall.message_id)"
        return components.url
    }

    var sourceCallUnavailable: Bool {
        if case .internalConversation(_, _, nil) = self { return true }
        return false
    }

    var isUserApiInput: Bool {
        self == .userApi
    }

    var label: String {
        switch self {
        case .unknownHistorical: "Unknown input"
        case .userApi: "User API"
        case let .internalConversation(productId, transcriptId, _):
            "Conversation from @transcript:\(transcriptId) (conversation ID \(productId))"
        case .systemGenerated: "System input"
        case .slackGateway: "Slack request"
        case .subscriptionEvent: "Conversation event"
        case .scheduledReminder: "Scheduled reminder"
        case .coordinatorQuestionReply: "Question reply"
        case .subAgentTask: "Sub-agent task"
        }
    }
}

struct Message: Codable, Identifiable, Equatable, Sendable {
    var message_id: String
    var conversation_id: String?
    var sequence_id: Int64
    var message_type: String
    var content: JSONValue
    var display_data: JSONValue?
    var created_at: String?

    // nil is a cached pre-provenance message, never evidence of a user API send.
    var origin: InputOrigin? = nil
    /// The blocking question this message answered or dismissed (REQ-AUQ-014).
    // owned: messages cached before the app read it have none; their asks show as waiting
    // until the transcript is fetched again.
    var question_resolution: QuestionResolution? = nil

    var id: String { message_id }
    var inputOrigin: InputOrigin { origin ?? .unknownHistorical }

    var createdAtDate: Date? {
        created_at.flatMap { ServerTimestamp.parse($0) }
    }
}

struct QuestionResolution: Codable, Equatable, Sendable {
    enum Outcome: Codable, Equatable, Sendable {
        case answered
        case dismissed
        /// An outcome this app does not know: the ask is then not taken as settled, and
        /// the value is kept as the server sent it, so a cached message writes it back.
        case unknown(String)

        init(rawValue: String) {
            switch rawValue {
            case "answered": self = .answered
            case "dismissed": self = .dismissed
            default: self = .unknown(rawValue)
            }
        }

        var rawValue: String {
            switch self {
            case .answered: "answered"
            case .dismissed: "dismissed"
            case .unknown(let raw): raw
            }
        }

        init(from decoder: Decoder) throws {
            self.init(rawValue: try decoder.singleValueContainer().decode(String.self))
        }

        func encode(to encoder: Encoder) throws {
            var container = encoder.singleValueContainer()
            try container.encode(rawValue)
        }
    }

    var ask_message_id: String
    var outcome: Outcome
}

struct ImagePayload: Codable, Equatable, Sendable {
    var data: String
    var media_type: String
}

// MARK: - Response envelopes

struct AuthStatusResponse: Codable {
    var auth_required: Bool
    var authenticated: Bool
}

struct ConversationListResponse: Codable {
    var conversations: [Conversation]
}


struct ConversationResponse: Codable {
    var conversation: Conversation
}

/// A window of a transcript's messages, as `GET …/messages` returns it.
struct MessageSlice: Codable {
    var messages: [Message]
    var transcript_generation: Int64?
    var has_older_messages: Bool
}

struct ConversationWithMessagesResponse: Codable {
    var conversation: Conversation
    var messages: [Message]
    var agent_working: Bool?
    var presentation_mode: String?
}

struct ChatResponse: Codable {
    var queued: Bool
    /// Present and true when the conversation was busy and the message was
    /// accepted onto the steering queue instead of processed immediately.
    var steering: Bool?
    /// True when this message id was persisted by an earlier request. The
    /// duplicate POST produces no new SSE message, so the client must fetch
    /// the authoritative row explicitly before pruning its outbox entry.
    var already_persisted: Bool?
}

struct ReconcileAcceptedMessagesResponse: Codable {
    var conversation_idle: Bool
    var entries: [AcceptedMessageReconciliation]
}

struct AcceptedMessageReconciliation: Codable {
    enum Status: String, Codable {
        case persisted
        case steeringQueued = "steering_queued"
        case absent
    }

    var message_id: String
    var status: Status
    var message: Message?
}

struct CancelResponse: Codable {
    var ok: Bool
    var no_op: Bool?
}

struct ValidateCwdResponse: Codable {
    var valid: Bool
    var error: String?
    var is_git: Bool?
}

struct ModelsResponse: Codable {
    var models: [JSONValue]
    var `default`: String?
    var llm_configured: Bool?

    /// The effort levels a model takes, when the server knows them.
    func effortLevels(of id: String) -> [String] {
        guard let entry = models.first(where: { $0["id"]?.stringValue == id }),
              entry["effort_capabilities"]?["support"]?.stringValue == "supported",
              case .array(let levels)? = entry["effort_capabilities"]?["levels"]
        else { return [] }
        return levels.compactMap(\.stringValue)
    }

    /// Model IDs, tolerant of the entry shape (string or object with `id`).
    var modelIDs: [String] {
        models.compactMap { $0.stringValue ?? $0["id"]?.stringValue }
    }
}

/// Response from `GET /api/files/read` (`ReadFileResponse` in Rust).
enum ReadFileResponse: Decodable, Equatable, Sendable {
    case text(content: String, encoding: String, category: String)
    case image(mimeType: String, url: String)

    private enum CodingKeys: String, CodingKey {
        case kind, content, encoding, category, mime_type, url
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try container.decode(String.self, forKey: .kind)
        switch kind {
        case "text":
            let content = try container.decode(String.self, forKey: .content)
            let encoding = try container.decodeIfPresent(String.self, forKey: .encoding) ?? "utf-8"
            let category = try container.decodeIfPresent(String.self, forKey: .category) ?? "unknown"
            self = .text(content: content, encoding: encoding, category: category)
        case "image":
            let mimeType = try container.decode(String.self, forKey: .mime_type)
            let url = try container.decode(String.self, forKey: .url)
            self = .image(mimeType: mimeType, url: url)
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .kind,
                in: container,
                debugDescription: "Unsupported ReadFileResponse kind: \(kind)"
            )
        }
    }
}
