#if DEBUG
import SwiftUI

/// The browser actions' fixture: each action, with its result as the server returns it.
extension FixtureScenario {
    static var browserScenario: FixtureScenario {
        FixtureScenario(
            id: .browser,
            title: "Browser",
            summary: "Browser actions: navigate, click, type, key press, resize, wait, eval, console logs, snapshot and a failure.",
            screen: .init(
                title: "Browser",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: browserMessages,
                toolIndex: ConversationSession.toolUseIndex(browserMessages),
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Browser fixture",
                bannerDetail: "Each browser action as the server records it.",
                accessibilityID: "fixture.footer.browser"))
    }

    static var browserMessages: [Message] {
        var sequence: Int64 = 0
        func message(_ id: String, _ type: String, _ content: JSONValue) -> Message {
            sequence += 1
            return Message(
                message_id: id, conversation_id: "fixture-conv", sequence_id: sequence, message_type: type,
                content: content, display_data: nil, created_at: "2025-01-02T03:04:15Z")
        }
        let snapshot = (1...30).map { "  - button \"Item \($0)\" [ref=e\($0)]" }.joined(separator: "\n")
        let cases: [(String, String, JSONValue, String, Bool)] = [
            ("b-nav", "browser_navigate", .object(["url": .string("http://localhost:8033/c/release-notes")]), "done", false),
            ("b-click", "browser_click", .object(["selector": .string("button[data-test=send]")]), "Clicked element 'button[data-test=send]'", false),
            ("b-type", "browser_type", .object(["selector": .string("textarea"), "text": .string("Ship the iOS build")]), "done", false),
            ("b-key", "browser_key_press", .object(["key": .string("Enter"), "modifiers": .array([.string("Meta")])]), "Pressed Meta+Enter [cdp]", false),
            ("b-resize", "browser_resize", .object(["width": .number(390), "height": .number(844)]), "done", false),
            ("b-wait", "browser_wait_for_selector", .object(["selector": .string(".transcript"), "visible": .bool(true)]), "done", false),
            ("b-eval", "browser_eval", .object(["expression": .string("document.querySelectorAll('.message').length")]), "<javascript_result>42</javascript_result>", false),
            ("b-logs", "browser_recent_console_logs", .object(["limit": .number(20)]), "[log] app started\n[warn] slow frame: 48ms\n[error] fetch failed: 503\n[log] retrying", false),
            ("b-snapshot", "browser_snapshot", .object([:]), "- main\n" + snapshot, false),
            ("b-clear", "browser_clear_console_logs", .object([:]), "Cleared 4 console log entries.", false),
            ("b-fail", "browser_click", .object(["selector": .string("#missing")]), "No element matches '#missing'", true),
        ]
        var messages: [Message] = []
        for (id, name, input, text, error) in cases {
            messages.append(message("m-\(id)", "agent", .array([
                .object(["type": .string("tool_use"), "id": .string(id), "name": .string(name), "input": input]),
            ])))
            var result: [String: JSONValue] = ["tool_use_id": .string(id), "content": .string(text)]
            if error { result["is_error"] = .bool(true) }
            messages.append(message("m-\(id)-result", "tool", .object(result)))
        }
        return messages
    }
}
#endif
