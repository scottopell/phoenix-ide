#if DEBUG
import SwiftUI

/// The coordination tools' fixture: calls with their targets, results collapsed.
extension FixtureScenario {
    static var coordinatorScenario: FixtureScenario {
        FixtureScenario(
            id: .coordinator,
            title: "Coordination",
            summary: "Ember's coordination calls: a message, a search, a query, a watch list, a reminder and a refusal.",
            screen: .init(
                title: "Coordination",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: coordinatorMessages,
                toolIndex: ConversationSession.toolUseIndex(coordinatorMessages),
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Coordination fixture",
                bannerDetail: "Each coordination call as the server records it.",
                accessibilityID: "fixture.footer.coordinator"))
    }

    static var coordinatorMessages: [Message] {
        var sequence: Int64 = 0
        func message(_ id: String, _ type: String, _ content: JSONValue) -> Message {
            sequence += 1
            return Message(
                message_id: id, conversation_id: "fixture-conv", sequence_id: sequence, message_type: type,
                content: content, display_data: nil, created_at: "2025-01-02T03:04:15Z")
        }
        func call(_ id: String, _ name: String, _ input: JSONValue) -> JSONValue {
            .array([.object(["type": .string("tool_use"), "id": .string(id), "name": .string(name), "input": input])])
        }
        func result(_ id: String, _ text: String, error: Bool = false) -> JSONValue {
            var value: [String: JSONValue] = ["tool_use_id": .string(id), "content": .string(text)]
            if error { value["is_error"] = .bool(true) }
            return .object(value)
        }
        let rows = (1...12).map { "| \($0) | conversation-\($0) | working |" }.joined(separator: "\n")
        return [
            message("m-send", "agent", call("k-send", "send_conversation_message", .object([
                "target": .string("@conv:release-notes"), "message": .string("Please add the iOS changes to the draft."),
                "message_id": .string("msg-1"),
            ]))),
            message("m-send-result", "tool", result("k-send", #"{"outcome":"delivered","target":"@conv:release-notes","message_id":"msg-1"}"#)),
            message("m-search", "agent", call("k-search", "search_conversations", .object(["query": .string("transcript scroll")]))),
            message("m-search-result", "tool", result("k-search", "3 conversations match:\n- Transcript loses its place (active)\n- Scroll to bottom on open (closed)\n- Older messages on iOS (active)")),
            message("m-query", "agent", call("k-query", "query_database", .object([
                "sql": .string("SELECT id, title, state FROM conversations WHERE state = 'working' ORDER BY updated_at DESC"),
            ]))),
            message("m-query-result", "tool", result("k-query", "| id | title | state |\n|---|---|---|\n" + rows)),
            message("m-watched", "agent", call("k-watched", "list_watched_conversations", .object([:]))),
            message("m-watched-result", "tool", result("k-watched", #"{"watched":[]}"#)),
            message("m-reminder", "agent", call("k-reminder", "reminders", .object([
                "op": .string("add"), "text": .string("Check the TestFlight build at 9am"),
            ]))),
            message("m-reminder-result", "tool", result("k-reminder", "Reminder set for 09:00.")),
            message("m-refused", "agent", call("k-refused", "watch_conversation", .object([
                "product_conversation_id": .string("pc-missing"),
            ]))),
            message("m-refused-result", "tool", result("k-refused", "conversation unavailable: not found", error: true)),
        ]
    }
}
#endif
