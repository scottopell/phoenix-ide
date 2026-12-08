#if DEBUG
import SwiftUI

/// The read_file renderer's fixture: each kind of read_file result.
extension FixtureScenario {
    static var readFileScenario: FixtureScenario {
        FixtureScenario(
            id: .readFile,
            title: "Read file",
            summary: "read_file results: part of a long file, a whole short one, an empty file, an empty range, and a missing file.",
            screen: .init(
                title: "Read file",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: readFileMessages,
                toolIndex: readFileToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Read file fixture",
                bannerDetail: "Each read_file result as the server sends it.",
                accessibilityID: "fixture.footer.read-file"))
    }

    private static let readFileCases: [(id: String, input: JSONValue, text: String, display: JSONValue?, error: Bool)] = {
        func display(_ path: String, offset: Int, limit: Int, start: Int?, end: Int?, total: Int) -> JSONValue {
            let returned = start.flatMap { first in end.map { $0 - first + 1 } } ?? 0
            return .object([
                "type": .string("read_file"), "path": .string(path),
                "requested_offset": .number(Double(offset)), "requested_limit": .number(Double(limit)),
                "returned_start_line": start.map { .number(Double($0)) } ?? .null,
                "returned_end_line": end.map { .number(Double($0)) } ?? .null,
                "returned_line_count": .number(Double(returned)), "total_line_count": .number(Double(total)),
                "remaining_line_count": .number(Double(max(0, total - (end ?? total)))), "viewer_available": .bool(true),
            ])
        }
        let long = (1...40).map { "\($0)\t    let setting\($0) = loadSetting(\"key-\($0)\", fallback: defaultValue)" }
            .joined(separator: "\n") + "\n\n[80 more lines not shown (total: 120 lines)]"
        let short = ["import Foundation", "", "struct Config {", "    var name = \"phoenix\"", "    var port = 8031", "}"]
            .enumerated().map { "\($0.offset + 1)\t\($0.element)" }.joined(separator: "\n")
        return [
            ("tool-read-long", .object(["path": .string("Sources/Settings.swift"), "limit": .number(40)]), long,
             display("Sources/Settings.swift", offset: 1, limit: 40, start: 1, end: 40, total: 120), false),
            ("tool-read-short", .object(["path": .string("Sources/Config.swift")]), short,
             display("Sources/Config.swift", offset: 1, limit: 2000, start: 1, end: 6, total: 6), false),
            ("tool-read-empty", .object(["path": .string("Docs/EMPTY.md")]), "(empty file)",
             display("Docs/EMPTY.md", offset: 1, limit: 2000, start: nil, end: nil, total: 0), false),
            ("tool-read-range", .object(["path": .string("Sources/Config.swift"), "offset": .number(500)]), "(empty file)",
             display("Sources/Config.swift", offset: 500, limit: 2000, start: nil, end: nil, total: 6), false),
            ("tool-read-missing", .object(["path": .string("Sources/Gone.swift")]),
             "Failed to read 'Sources/Gone.swift': No such file or directory (os error 2)", nil, true),
        ]
    }()

    static var readFileMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-read-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Five reads:")])]
                    + readFileCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string("read_file"), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in readFileCases.enumerated() {
            var result: [String: JSONValue] = ["tool_use_id": .string(item.id), "content": .string(item.text)]
            if item.error { result["is_error"] = .bool(true) }
            messages.append(.init(
                message_id: "m-read-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(result),
                display_data: item.display,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var readFileToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: readFileCases.map { ($0.id, ToolUseRef(name: "read_file", input: $0.input)) })
    }
}
#endif
