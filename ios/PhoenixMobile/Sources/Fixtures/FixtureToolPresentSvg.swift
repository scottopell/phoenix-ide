#if DEBUG
import SwiftUI

/// The present_svg renderer's fixture: each kind of present_svg result.
extension FixtureScenario {
    /// The server the fixture's links name; nothing is fetched from it.
    static let presentSvgServerURL = "https://phoenix.fixture.invalid"

    static var presentSvgScenario: FixtureScenario {
        FixtureScenario(
            id: .presentSvg,
            title: "Present SVG",
            summary: "present_svg results: a published SVG, one with a long title and description, a rejected SVG, and a reference the app does not accept.",
            screen: .init(
                title: "Present SVG",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: presentSvgMessages,
                toolIndex: presentSvgToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Present SVG fixture",
                bannerDetail: "Each present_svg result as the server sends it.",
                accessibilityID: "fixture.footer.present-svg"))
    }

    private static func reference(_ id: String, title: String, description: String, width: Int, height: Int) -> String {
        let value: JSONValue = .object([
            "artifact_id": .string(id), "conversation_id": .string("fixture-conv"),
            "title": .string(title), "description": .string(description),
            "width": .number(Double(width)), "height": .number(Double(height)),
            "validation": .string("accepted_static_svg"),
        ])
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        return String(decoding: (try? encoder.encode(value)) ?? Data(), as: UTF8.self)
    }

    private static let presentSvgCases: [(id: String, input: JSONValue, text: String, error: Bool)] = [
        ("tool-svg-chart",
         .object(["path": .string("/tmp/disk-usage.svg"), "title": .string("Disk usage"),
                  "description": .string("Measured directory sizes in GiB")]),
         reference("svg-disk-usage", title: "Disk usage", description: "Measured directory sizes in GiB", width: 640, height: 360),
         false),
        ("tool-svg-long",
         .object(["path": .string("/tmp/state-machine.svg"), "title": .string("Conversation state machine")]),
         reference(
             "svg-state-machine",
             title: "Conversation state machine: every state a turn passes through, from idle to tool execution and back",
             description: "Each state is a box and each transition an arrow labelled with the event that causes it. Tool execution, sub-agent waits and cancellation are drawn as their own states, and the terminal states are on the right.",
             width: 1200, height: 900),
         false),
        ("tool-svg-rejected",
         .object(["path": .string("/tmp/scripted.svg"), "title": .string("Scripted chart")]),
         "present_svg policy_rejection: Scripts, event handlers and external references are not allowed.",
         true),
        ("tool-svg-malformed",
         .object(["path": .string("/tmp/odd.svg"), "title": .string("Odd")]),
         #"{"artifact_id":"svg odd","title":"Odd"}"#,
         false),
    ]

    static var presentSvgMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-svg-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Four presentations:")])]
                    + presentSvgCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string("present_svg"), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in presentSvgCases.enumerated() {
            var result: [String: JSONValue] = ["tool_use_id": .string(item.id), "content": .string(item.text)]
            if item.error { result["is_error"] = .bool(true) }
            messages.append(.init(
                message_id: "m-svg-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(result),
                display_data: nil,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var presentSvgToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: presentSvgCases.map { ($0.id, ToolUseRef(name: "present_svg", input: $0.input)) })
    }
}
#endif
