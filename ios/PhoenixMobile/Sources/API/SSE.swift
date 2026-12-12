import Foundation

/// One server-sent event frame: the `event:` name plus the joined `data:`
/// payload. Comment lines (`:` prefix — the server's keep-alives) never
/// surface as frames.
struct SSEFrame: Sendable {
    var event: String
    var data: String
}

struct ProductConversationDeletionEvent: Decodable, Equatable, Sendable {
    var conversation_id: String
    var deleted_conversation_ids: [String]

    static func decode(frame: SSEFrame) -> Self? {
        guard frame.event == "conversation_hard_deleted",
              let data = frame.data.data(using: .utf8)
        else { return nil }
        return try? JSONDecoder().decode(Self.self, from: data)
    }
}

/// An event of the list stream: the whole list, and the count of list writes it
/// reflects, which grows from one event of a connection to the next.
struct ProductConversationsSnapshotEvent: Decodable, Sendable {
    var sequence_id: Int64
    var list: ProductConversationListResponse

    static func decode(frame: SSEFrame) -> Self? {
        guard frame.event == "product_conversations_snapshot",
              let data = frame.data.data(using: .utf8)
        else { return nil }
        return try? JSONDecoder().decode(Self.self, from: data)
    }
}

/// Incremental SSE frame parser. Byte-based rather than line-convenience
/// APIs because frame boundaries are *empty* lines, which line sequences
/// tend to swallow.
struct SSEParser: Sendable {
    private var lineBuffer: [UInt8] = []
    private var eventName = ""
    private var dataLines: [String] = []

    /// Feed one byte; returns a completed frame when a blank line closes one.
    mutating func consume(_ byte: UInt8) -> SSEFrame? {
        if byte == 0x0A {  // \n
            let line = String(decoding: lineBuffer, as: UTF8.self)
            lineBuffer.removeAll(keepingCapacity: true)
            return consumeLine(line)
        }
        if byte != 0x0D {  // strip \r
            lineBuffer.append(byte)
        }
        return nil
    }

    private mutating func consumeLine(_ line: String) -> SSEFrame? {
        if line.isEmpty {
            // Blank line: dispatch the accumulated frame, if any.
            guard !dataLines.isEmpty || !eventName.isEmpty else { return nil }
            let frame = SSEFrame(
                event: eventName.isEmpty ? "message" : eventName,
                data: dataLines.joined(separator: "\n"))
            eventName = ""
            dataLines = []
            return frame
        }
        if line.hasPrefix(":") { return nil }  // comment / keep-alive

        let field: Substring
        let value: Substring
        if let colon = line.firstIndex(of: ":") {
            field = line[line.startIndex..<colon]
            var v = line[line.index(after: colon)...]
            if v.hasPrefix(" ") { v = v.dropFirst() }
            value = v
        } else {
            field = line[...]
            value = ""
        }

        switch field {
        case "event": eventName = String(value)
        case "data": dataLines.append(String(value))
        default: break  // id/retry unused
        }
        return nil
    }
}

// MARK: - Decoded Phoenix events

/// The subset of the Phoenix SSE wire protocol this client consumes.
/// (See specs/sse_wire/sse_wire.allium for the full server contract.)
/// Events the app doesn't render map to `.other` so the reducer can still
/// advance its sequence floor.
enum PhoenixEvent: Sendable {
    case initSnapshot(InitSnapshot)
    /// `opening`: the conversation's own continuation opening, when the message is it.
    case message(seq: Int64, message: Message, opening: ContinuationOpening? = nil)
    case messageUpdated(
        seq: Int64, messageId: String, content: JSONValue?, displayData: JSONValue?,
        durationMs: Double?, transcriptGeneration: Int64?)
    case stateChange(
        seq: Int64, state: JSONValue, presentationMode: String?, stateUpdatedAt: String?)
    case token(seq: Int64, text: String, requestId: String)
    case agentDone(seq: Int64)
    case conversationUpdate(seq: Int64, conversation: JSONValue)
    case steerMessageQueued(seq: Int64, messageId: String)
    /// A queued message was taken out of the queue, from this client or another.
    case steerMessageCancelled(seq: Int64, messageId: String)
    case errorEvent(seq: Int64, message: String, retryable: Bool)
    case conversationBecameTerminal(seq: Int64)
    case conversationHardDeleted(seq: Int64, conversationId: String)
    case subAgentActivity(seq: Int64, activity: SubAgentActivity)
    case other(type: String, seq: Int64?)

    struct InitSnapshot: Sendable {
        enum TranscriptCoverage: String, Sendable {
            case complete
            case tail
            case preserve
        }

        var conversation: Conversation
        var messages: [Message]
        var agentWorking: Bool
        var presentationMode: String?
        var lastSequenceId: Int64
        /// Sequence floor for replaying `pendingEvents`: the seq of the last
        /// persisted message at subscribe time. Ring entries are strictly
        /// above this and at or below `lastSequenceId`.
        var pendingAnchorSequenceId: Int64
        /// Replay-ring contents (each entry is a full wire event JSON with a
        /// `type` discriminator). Replayed through the normal reducer after
        /// the snapshot lands so a reconnect mid-turn keeps the in-flight view.
        var pendingEvents: [JSONValue]
        var pendingTruncated: Bool
        var transcriptGeneration: Int64 = 1
        var transcriptCoverage: TranscriptCoverage = .complete
        /// Live status of the children pending at subscribe time. Older
        /// servers omit it.
        var subAgentActivity: [SubAgentActivity] = []
        /// This conversation's own continuation opening, when it is a continuation.
        var opening: ContinuationOpening? = nil
    }

    /// Decode from an SSE frame. `frame.event` carries the type name; the
    /// data payload is the tagged wire JSON.
    static func decode(frame: SSEFrame) -> PhoenixEvent? {
        guard let data = frame.data.data(using: .utf8),
              let json = try? JSONDecoder().decode(JSONValue.self, from: data)
        else { return nil }
        return decode(type: frame.event, json: json, rawData: data)
    }

    /// Decode a replay-ring entry (init `pending_events`), whose type lives
    /// in the payload's `type` field.
    static func decode(pendingEntry: JSONValue) -> PhoenixEvent? {
        guard let type = pendingEntry["type"]?.stringValue,
              let data = try? JSONEncoder().encode(pendingEntry)
        else { return nil }
        return decode(type: type, json: pendingEntry, rawData: data)
    }

    private static func decode(type: String, json: JSONValue, rawData: Data) -> PhoenixEvent? {
        let seq = json["sequence_id"]?.numberValue.map { Int64($0) } ?? 0

        switch type {
        case "init":
            struct InitWire: Codable {
                var conversation: Conversation
                var messages: [Message]
                var agent_working: Bool?
                var presentation_mode: String?
                var last_sequence_id: Int64?
                var pending_anchor_sequence_id: Int64?
                var pending_events: [JSONValue]?
                var pending_truncated: Bool?
                var transcript_generation: Int64?
                var transcript_coverage: String?
                // Entries stay raw so that one unreadable entry cannot fail the snapshot.
                var sub_agent_activity: [JSONValue]?
                var opening: ContinuationOpening?
            }
            guard let wire = try? JSONDecoder().decode(InitWire.self, from: rawData) else {
                return nil
            }
            let lastSeq = wire.last_sequence_id ?? seq
            return .initSnapshot(
                InitSnapshot(
                    conversation: wire.conversation,
                    messages: wire.messages,
                    agentWorking: wire.agent_working ?? false,
                    presentationMode: wire.presentation_mode,
                    lastSequenceId: lastSeq,
                    pendingAnchorSequenceId: wire.pending_anchor_sequence_id ?? lastSeq,
                    pendingEvents: wire.pending_events ?? [],
                    pendingTruncated: wire.pending_truncated ?? false,
                    transcriptGeneration: wire.transcript_generation
                        ?? wire.conversation.transcript_generation ?? 1,
                    transcriptCoverage: InitSnapshot.TranscriptCoverage(
                        rawValue: wire.transcript_coverage ?? "complete") ?? .complete,
                    subAgentActivity: (wire.sub_agent_activity ?? []).compactMap(SubAgentActivity.parse),
                    opening: wire.opening))

        case "message":
            struct MessageWire: Codable {
                var sequence_id: Int64
                var message: Message
                var opening: ContinuationOpening?
            }
            guard let wire = try? JSONDecoder().decode(MessageWire.self, from: rawData) else {
                return nil
            }
            return .message(seq: wire.sequence_id, message: wire.message, opening: wire.opening)

        case "message_updated":
            guard let messageId = json["message_id"]?.stringValue else { return nil }
            return .messageUpdated(
                seq: seq, messageId: messageId,
                content: json["content"], displayData: json["display_data"],
                durationMs: json["duration_ms"]?.numberValue,
                transcriptGeneration: json["transcript_generation"]?.numberValue.map(Int64.init))

        case "state_change":
            return .stateChange(
                seq: seq,
                state: json["state"] ?? .null,
                presentationMode: json["presentation_mode"]?.stringValue,
                stateUpdatedAt: json["state_updated_at"]?.stringValue)

        case "token":
            guard let text = json["text"]?.stringValue,
                  let requestId = json["request_id"]?.stringValue
            else { return nil }
            return .token(seq: seq, text: text, requestId: requestId)

        case "agent_done":
            return .agentDone(seq: seq)

        case "conversation_update":
            return .conversationUpdate(seq: seq, conversation: json["conversation"] ?? .null)

        case "steer_message_queued":
            guard let messageId = json["message_id"]?.stringValue else { return nil }
            return .steerMessageQueued(seq: seq, messageId: messageId)

        case "steer_message_cancelled":
            guard let messageId = json["message_id"]?.stringValue else { return nil }
            return .steerMessageCancelled(seq: seq, messageId: messageId)

        case "error":
            let typedError = json["error"]
            return .errorEvent(
                seq: seq,
                message: json["message"]?.stringValue
                    ?? typedError?["message"]?.stringValue
                    ?? "Unknown error",
                retryable: typedError?["kind"]?.stringValue == "retryable"
                    || json["can_auto_retry"]?.boolValue == true)

        case "conversation_became_terminal":
            return .conversationBecameTerminal(seq: seq)

        case "conversation_hard_deleted":
            guard let conversationId = json["conversation_id"]?.stringValue else { return nil }
            return .conversationHardDeleted(seq: seq, conversationId: conversationId)

        case "sub_agent_activity":
            guard let activity = json["activity"].flatMap(SubAgentActivity.parse) else { return nil }
            return .subAgentActivity(seq: seq, activity: activity)

        default:
            return .other(type: type, seq: seq)
        }
    }
}
