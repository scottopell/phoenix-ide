#if DEBUG
import SwiftUI

/// The patch renderer's fixture: each kind of patch call and result.
extension FixtureScenario {
    static var patchScenario: FixtureScenario {
        FixtureScenario(
            id: .patch,
            title: "Patch",
            summary: "Patch results: a small diff, a long one, a new file, and a failed patch.",
            screen: .init(
                title: "Patch",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: patchMessages,
                toolIndex: patchToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Patch fixture",
                bannerDetail: "Each patch result as the server sends it.",
                accessibilityID: "fixture.footer.patch"))
    }

    private static let patchCases: [(id: String, input: JSONValue, diff: String?, error: String?)] = {
        let small = """
            --- a/Sources/App.swift
            +++ b/Sources/App.swift
            @@ -10,7 +10,7 @@ struct App {
                 let name: String
                 var count = 0
             
            -    func greet() -> String { "Hello" }
            +    func greet() -> String { "Hello, \\(name)" }
             
                 func reset() {
                     count = 0
            """
        let long = (["--- a/Sources/Store/Settings.swift", "+++ b/Sources/Store/Settings.swift",
                     "@@ -1,40 +1,44 @@"]
            + (1...40).flatMap { index -> [String] in
                index % 5 == 0
                    ? ["-    var option\(index) = false", "+    var option\(index) = true",
                       "+    // option \(index) is on by default, and a long comment that runs past the edge of the screen"]
                    : ["     var setting\(index) = \(index)"]
            }).joined(separator: "\n")
        let newFile = """
            --- a/Docs/NOTES.md
            +++ b/Docs/NOTES.md
            @@ -0,0 +1,4 @@
            +# Notes
            +
            +First line.
            +Second line.
            """
        func input(_ path: String, _ edits: Int) -> JSONValue {
            .object(["path": .string(path), "patches": .array(Array(repeating: .object(["operation": .string("replace")]), count: edits))])
        }
        return [
            ("tool-patch-small", input("Sources/App.swift", 1), small, nil),
            ("tool-patch-long", input("Sources/Store/Settings.swift", 8), long, nil),
            ("tool-patch-new", input("Docs/NOTES.md", 1), newFile, nil),
            ("tool-patch-failed", input("Sources/App.swift", 1), nil,
             "oldText not found in Sources/App.swift: no line matches \"func greet() -> String { \"Hi\" }\""),
        ]
    }()

    static var patchMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-patch-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Four edits:")])]
                    + patchCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string("patch"), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in patchCases.enumerated() {
            var result: [String: JSONValue] = ["tool_use_id": .string(item.id)]
            if let error = item.error {
                result["content"] = .string(error)
                result["is_error"] = .bool(true)
            } else {
                // The receipt as PatchTool writes it; the first file looks generated.
                let warning = index == 0
                    ? "\n<warning>This file appears to be auto-generated. Edits may be overwritten.</warning>" : ""
                result["content"] = .string("<patches_applied>all</patches_applied>\(warning)\n<diff>\n\(item.diff ?? "")</diff>")
            }
            messages.append(.init(
                message_id: "m-patch-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(result),
                display_data: item.diff.map { diff in
                    .object(["path": item.input["path"] ?? .null, "diff": .string(diff)])
                },
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var patchToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: patchCases.map { ($0.id, ToolUseRef(name: "patch", input: $0.input)) })
    }
}
#endif
