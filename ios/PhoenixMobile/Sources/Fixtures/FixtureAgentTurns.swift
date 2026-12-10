#if DEBUG
import SwiftUI

/// Agent messages that say what they will do and call tools in the same message, as models
/// do: a turn whose calls all ended (one bash command failed), one still under way, and a
/// closing reply.
extension FixtureScenario {
    static var agentTurnsScenario: FixtureScenario {
        let messages = agentTurnMessages
        return FixtureScenario(
            id: .agentTurns,
            title: "Agent turns",
            summary: "Prose with its tool calls as chips; a chip opens its call.",
            screen: .init(
                title: "Agent turns",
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
                bannerTitle: "Agent turns fixture",
                bannerDetail: "Each call a chip under its prose.",
                accessibilityID: "fixture.footer.agentTurns"))
    }

    static var agentTurnMessages: [Message] {
        var messages: [Message] = []
        func add(_ type: String, _ content: JSONValue, origin: InputOrigin? = nil) {
            let n = messages.count + 1
            messages.append(Message(
                message_id: "m-turn-\(n)", conversation_id: "fixture-conv", sequence_id: Int64(n), message_type: type,
                content: content, display_data: nil, created_at: "2025-01-02T03:06:\(String(format: "%02d", n))Z", origin: origin))
        }
        func use(_ id: String, _ name: String, _ input: JSONValue) -> JSONValue {
            .object(["type": .string("tool_use"), "id": .string(id), "name": .string(name), "input": input])
        }
        func result(_ id: String, _ text: String) {
            add("tool", .object(["tool_use_id": .string(id), "content": .string(text), "is_error": .bool(false)]))
        }
        add("user", .object(["text": .string("Run the draft tests and fix whatever fails.")]), origin: .userApi)
        add("agent", .array([
            .object(["type": .string("text"), "text": .string("I'll find where drafts are replaced, read it, and run the draft tests.")]),
            use("c1", "bash", .object(["cmd": .string("rg -n replaceAll Sources")])),
            use("c2", "read_file", .object(["path": .string("Sources/Store/DraftStore.swift")])),
            use("c3", "bash", .object(["cmd": .string("xcodebuild test -scheme App -only-testing:AppTests/DraftStoreTests")])),
        ]))
        result("c1", #"{"status":"exited","exit_code":0,"duration_ms":48,"lines":["Sources/Sync/NightlySync.swift:44: DraftStore.replaceAll(with: drafts)","Sources/Store/DraftStore.swift:88: static func replaceAll(with drafts: [Draft]) {"]}"#)
        result("c2", "88\tstatic func replaceAll(with drafts: [Draft]) {\n89\t  deleteAll()\n90\t  for draft in drafts { save(draft) }\n91\t}")
        result("c3", #"{"status":"exited","exit_code":65,"duration_ms":41200,"lines":["Test Case 'DraftStoreTests.testOfflineEditSurvivesSync' started.","DraftStoreTests.swift:41: error: XCTAssertEqual failed: (\"server\") is not equal to (\"local\")","** TEST FAILED **"]}"#)
        add("agent", .array([
            .object(["type": .string("text"), "text": .string("The test that failed is the offline edit. I'll merge by edit time and run the tests again.")]),
            use("c4", "patch", .object(["path": .string("Sources/Store/DraftStore.swift")])),
            use("c5", "bash", .object(["cmd": .string("xcodebuild test -scheme App")])),
        ]))
        result("c4", "Applied 1 patch to Sources/Store/DraftStore.swift")
        result("c5", #"{"status":"still_running","handle":"h-5","duration_ms":12000,"lines":["Test Suite 'All tests' started.","Test Case 'DraftStoreTests.testOfflineEditSurvivesSync' passed (0.004 seconds)."]}"#)
        return messages
    }
}
#endif
