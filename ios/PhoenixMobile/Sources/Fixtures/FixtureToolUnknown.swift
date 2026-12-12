#if DEBUG
import SwiftUI

/// The fallback card's fixture: tools this app does not know (an MCP tool, a newer
/// server's tool), with malformed input, an empty, a very long and a failed result, and
/// a known tool without a card of its own, which is not marked.
extension FixtureScenario {
    static var unknownToolScenario: FixtureScenario {
        FixtureScenario(
            id: .unknownTool,
            title: "Unknown tools",
            summary: "Tools without a card: an MCP tool, a newer tool, malformed input, empty, very long and failed results.",
            screen: .init(
                title: "Unknown tools",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: unknownToolMessages,
                toolIndex: unknownToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Unknown tools fixture",
                bannerDetail: "Tools this app has no card for, as the server sends them.",
                accessibilityID: "fixture.footer.unknown-tool"))
    }

    private static let unknownToolCases: [(id: String, tool: String, input: JSONValue, text: String, error: Bool)] = {
        let long = (1...600).map { "row \($0): {\"id\": \($0), \"state\": \"open\", \"title\": \"Issue number \($0)\"}" }
            .joined(separator: "\n")
        return [
            ("tool-mcp", "github__create_issue",
             .object(["repo": .string("phoenix-ide"), "title": .string("Transcript loses its place"), "labels": .array([.string("ios")])]),
             #"{"number": 1460, "url": "https://example.com/issues/1460", "state": "open"}"#, false),
            ("tool-newer", "summarize_workspace", .string("{not json"), "Summary written to notes/summary.md", false),
            ("tool-empty", "linear__list_comments", .object(["issue": .string("PHX-12")]), "", false),
            ("tool-long", "github__list_issues", .object(["repo": .string("phoenix-ide"), "state": .string("open")]), long, false),
            ("tool-failed", "sentry__get_event", .object(["id": .string("4c1f")]), "MCP server sentry is not connected", true),
            ("tool-known", "inspect_task_proposal", .object(["query": .string("TranscriptScrollBridge")]),
             "ios/PhoenixMobile/Sources/Views/Transcript/TranscriptScroll.swift:12", false),
        ]
    }()

    static var unknownToolMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-unknown-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Tools without a card:")])]
                    + unknownToolCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string(item.tool), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in unknownToolCases.enumerated() {
            messages.append(.init(
                message_id: "m-unknown-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(["tool_use_id": .string(item.id), "content": .string(item.text), "is_error": .bool(item.error)]),
                display_data: nil,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var unknownToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: unknownToolCases.map { ($0.id, ToolUseRef(name: $0.tool, input: $0.input)) })
    }
}
#endif
