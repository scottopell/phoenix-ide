import Foundation

/// A pending child's live status, projected onto the parent's stream by the
/// `sub_agent_activity` event and the init `sub_agent_activity` snapshot
/// (mirror of `SubAgentActivity` in ui/src/generated/). Never persisted.
struct SubAgentActivity: Decodable, Equatable, Sendable {
    struct Retry: Equatable, Sendable {
        var attempt: Int
        var maxAttempts: Int
        var reason: Reason
        /// nil when the server's timestamp could not be read.
        var retryAt: Date?
    }

    /// `LlmAttemptReason`. A reason this client predates is kept, unshown.
    enum Reason: Equatable, Sendable {
        case rateLimit
        case serverError
        case serverOverloaded
        case network
        case timedOut
        case unrecognized(String)

        init(wire: String) {
            switch wire {
            case "rate_limit": self = .rateLimit
            case "server_error": self = .serverError
            case "server_overloaded": self = .serverOverloaded
            case "network": self = .network
            case "timed_out": self = .timedOut
            default: self = .unrecognized(wire)
            }
        }

        /// Same words as the web's `llmAttemptReasonText`.
        var text: String {
            switch self {
            case .rateLimit: "rate limit"
            case .serverError: "server error"
            case .serverOverloaded: "model overloaded"
            case .network: "network error"
            case .timedOut: "request timeout"
            // The state area never shows protocol identifiers (REQ-IOS-011).
            case .unrecognized: "error"
            }
        }
    }

    /// The sub-agent run; the key this activity is stored under.
    var agentId: String
    var childId: String
    /// The child's state kind (`ConvStateKind`, e.g. `llm_requesting`); nil
    /// when the server sent none this client can read.
    var state: String?
    /// The tool the child is running, while it runs tools.
    var tool: String?
    /// nil when the server's timestamp could not be read.
    var stateUpdatedAt: Date?
    var retry: Retry?

    static func parse(_ json: JSONValue) -> SubAgentActivity? {
        guard let agentId = json["agent_id"]?.stringValue,
              let childId = json["child_id"]?.stringValue
        else { return nil }
        var retry: Retry?
        if let wire = json["retry"],
           let attempt = wire["attempt"]?.intValue,
           let maxAttempts = wire["max_attempts"]?.intValue,
           let reason = wire["reason"]?.stringValue {
            retry = Retry(
                attempt: attempt,
                maxAttempts: maxAttempts,
                reason: Reason(wire: reason),
                retryAt: wire["retry_at"]?.stringValue.flatMap { ServerTimestamp.parse($0) })
        }
        return SubAgentActivity(
            agentId: agentId,
            childId: childId,
            state: json["state"]?.stringValue,
            tool: json["tool"]?.stringValue,
            stateUpdatedAt: json["state_updated_at"]?.stringValue.flatMap { ServerTimestamp.parse($0) },
            retry: retry)
    }

    init(
        agentId: String, childId: String, state: String?, tool: String?, stateUpdatedAt: Date?,
        retry: Retry?
    ) {
        self.agentId = agentId
        self.childId = childId
        self.state = state
        self.tool = tool
        self.stateUpdatedAt = stateUpdatedAt
        self.retry = retry
    }

    init(from decoder: Decoder) throws {
        let json = try JSONValue(from: decoder)
        guard let activity = Self.parse(json) else {
            throw DecodingError.dataCorrupted(.init(
                codingPath: decoder.codingPath,
                debugDescription: "sub_agent_activity needs agent_id and child_id"))
        }
        self = activity
    }

    /// Init's snapshot replaces what is held; a live event replaces one run's
    /// entry unless it is older, as a replayed ring entry can be.
    static func upsert(_ activity: SubAgentActivity, into held: inout [String: SubAgentActivity]) {
        if let existing = held[activity.agentId]?.stateUpdatedAt,
           let incoming = activity.stateUpdatedAt,
           incoming < existing {
            return
        }
        held[activity.agentId] = activity
    }
}
