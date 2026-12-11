#if DEBUG
import Foundation

/// The dev server's seeded 484-message conversation (`dev.py`
/// `_ensure_heavy_prod_shape_fixture`), built the same way: 18 user turns, 233 agent
/// messages with prose, a table and a code block, and their tool calls and results.
extension FixtureScenario {
    static func heavyMessages() -> [Message] {
        let words = ["phoenix", "runtime", "state", "message", "stream", "context", "render", "profile",
                     "deterministic", "fixture", "markdown", "token", "conversation", "agent", "tool",
                     "result", "baseline", "sample"]
        func text(_ count: Int) -> String { (0..<count).map { words[$0 % words.count] }.joined(separator: " ") }
        func table(_ rows: Int) -> String {
            (["| metric | value | note |", "| --- | ---: | --- |"]
                + (0..<rows).map { "| sample-\($0) | \($0 * 17) | deterministic fixture row |" }).joined(separator: "\n")
        }
        func toolCount(_ agent: Int) -> Int {
            if [5, 17, 41, 68, 93, 119, 151, 188, 229].contains(agent) { return 0 }
            if [12, 37, 74, 106, 143, 177, 214].contains(agent) { return 2 }
            if agent == 201 { return 3 }
            return 1
        }
        var messages: [Message] = []
        func add(_ type: String, _ content: JSONValue, _ display: JSONValue? = nil) {
            let seq = messages.count
            messages.append(Message(
                message_id: "heavy-\(seq)", conversation_id: "fixture-heavy", sequence_id: Int64(seq),
                message_type: type, content: content, display_data: display, created_at: "2025-01-02T03:04:05Z",
                origin: type == "user" ? .unknownHistorical : nil))
        }
        var agent = 0
        var tool = 0
        for turn in 0..<18 {
            let userWords = turn == 0 ? 12_000 : turn == 8 ? 6_000 : turn == 15 ? 2_500 : 420
            add("user", .object(["text": .string("Heavy fixture user turn \(turn + 1).\n\n\(text(userWords))")]))
            for _ in 0..<(turn < 17 ? 13 : 12) {
                let count = toolCount(agent)
                let uses: [JSONValue] = (0..<count).map { local in
                    .object([
                        "type": .string("tool_use"), "id": .string("heavy-tool-\(agent)-\(local)"),
                        "name": .string((agent + local) % 3 != 0 ? "bash" : "read_file"),
                        "input": .object([
                            "cmd": .string("echo heavy-fixture-\(agent)-\(local)"),
                            "path": .string("/tmp/heavy-fixture-\(agent)-\(local).txt"),
                        ]),
                    ])
                }
                let words = [22, 88, 166, 220].contains(agent) ? 620 : 64
                let prose = "Heavy fixture agent step \(agent).\n\n\(text(words))\n\n\(table(agent % 11 == 0 ? 4 : 1))\n\n"
                    + "```ts\nexport function heavyFixture(value: string): string {\n  return value.trim().toUpperCase();\n}\n```"
                add("agent", .array([.object(["type": .string("text"), "text": .string(prose)])] + uses))
                for local in 0..<count {
                    let resultWords = [7, 101, 180].contains(tool) ? 3_200 : tool % 17 == 0 ? 900 : 90
                    add("tool", .object([
                        "tool_use_id": .string("heavy-tool-\(agent)-\(local)"),
                        "content": .string("Sanitized heavy fixture tool result \(tool).\n\(text(resultWords))"),
                        "is_error": .bool(false),
                    ]), .object(["duration_ms": .number(Double(125 + tool % 5_000))]))
                    tool += 1
                }
                agent += 1
            }
        }
        return messages
    }

    static func heavyToolIndex(_ messages: [Message]) -> [String: ToolUseRef] {
        var index: [String: ToolUseRef] = [:]
        for message in messages where message.message_type == "agent" {
            for block in message.content.arrayValue ?? [] where block["type"]?.stringValue == "tool_use" {
                if let id = block["id"]?.stringValue {
                    index[id] = ToolUseRef(name: block["name"]?.stringValue ?? "", input: block["input"])
                }
            }
        }
        return index
    }
}
#endif
