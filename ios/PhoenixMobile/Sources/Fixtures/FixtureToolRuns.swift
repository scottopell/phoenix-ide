#if DEBUG
import SwiftUI

/// A busy turn as an agent works: prose, a long run of tool calls with one that failed,
/// prose, a short run, and a run still under way, whose last call has no result yet.
extension FixtureScenario {
    static var toolRunsScenario: FixtureScenario {
        let messages = toolRunMessages
        return FixtureScenario(
            id: .toolRuns,
            title: "Tool runs",
            summary: "Runs of tool calls as one row each; a run under way drawn call by call.",
            screen: .init(
                title: "Tool runs",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: messages,
                toolIndex: Self.toolIndex(messages),
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Tool runs fixture",
                bannerDetail: "Seven calls, two calls, and a run still under way.",
                accessibilityID: "fixture.footer.toolRuns"))
    }

    static func toolIndex(_ messages: [Message]) -> [String: ToolUseRef] {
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

    static var toolRunMessages: [Message] {
        var messages: [Message] = []
        func add(_ type: String, _ content: JSONValue, origin: InputOrigin? = nil) {
            let n = messages.count + 1
            messages.append(Message(
                message_id: "m-run-\(n)", conversation_id: "fixture-conv", sequence_id: Int64(n), message_type: type,
                content: content, display_data: nil, created_at: "2025-01-02T03:05:\(String(format: "%02d", n % 60))Z",
                origin: origin))
        }
        func prose(_ text: String) { add("agent", .array([.object(["type": .string("text"), "text": .string(text)])])) }
        func call(_ id: String, _ name: String, _ input: JSONValue, result: String?, error: Bool = false) {
            add("agent", .array([.object(["type": .string("tool_use"), "id": .string(id), "name": .string(name), "input": input])]))
            if let result {
                add("tool", .object(["tool_use_id": .string(id), "content": .string(result), "is_error": .bool(error)]))
            }
        }
        add("user", .object(["text": .string("Why does the nightly sync drop drafts? Find it and fix it.")]), origin: .userApi)
        prose("I'll read the sync code first, then the draft store.")
        call("r1", "bash", .object(["cmd": .string("rg -n replaceAll Sources")]), result: "Sources/Sync/NightlySync.swift:44: DraftStore.replaceAll(with: drafts)")
        call("r2", "read_file", .object(["path": .string("Sources/Sync/NightlySync.swift")]), result: "40\tfunc run() async throws {\n41\t  let drafts = try await api.drafts()\n44\t  DraftStore.replaceAll(with: drafts)")
        call("r3", "read_file", .object(["path": .string("Sources/Store/DraftStore.swift")]), result: "88\tstatic func replaceAll(with drafts: [Draft]) {\n89\t  deleteAll()")
        call("r4", "bash", .object(["cmd": .string("rg -n updated_at Sources/Store")]), result: "Sources/Store/DraftStore.swift:97: if remote.updated_at > lastSync {")
        call("r5", "bash", .object(["cmd": .string("swift test --filter DraftStoreTests")]), result: #"{"status":"exited","exit_code":1,"duration_ms":2300,"lines":["error: no such module 'XCTest'"]}"#)
        call("r6", "bash", .object(["cmd": .string("xcodebuild test -scheme App -only-testing:AppTests/DraftStoreTests")]), result: #"{"status":"exited","exit_code":0,"duration_ms":61200,"lines":["** TEST SUCCEEDED **"]}"#)
        call("r7", "read_file", .object(["path": .string("Tests/DraftStoreTests.swift")]), result: "12\tfunc testReplaceAllWithAnEmptyStore() {")
        prose("Found it: `replaceAll` deletes every local draft before writing the server's copies, so a draft edited offline is lost. I'll merge by edit time instead.")
        call("r8", "patch", .object(["path": .string("Sources/Store/DraftStore.swift")]), result: "Applied 1 patch to Sources/Store/DraftStore.swift")
        call("r9", "bash", .object(["cmd": .string("xcodebuild test -scheme App -only-testing:AppTests/DraftStoreTests")]), result: "** TEST SUCCEEDED **")
        prose("The merge keeps the later edit. Now the tests for the cases that were missing.")
        call("r10", "patch", .object(["path": .string("Tests/DraftStoreTests.swift")]), result: "Applied 1 patch to Tests/DraftStoreTests.swift")
        call("r11", "bash", .object(["cmd": .string("xcodebuild test -scheme App")]), result: nil)
        return messages
    }
}
#endif
