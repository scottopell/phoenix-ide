#if DEBUG
import SwiftUI

/// The sub-agent renderers' fixture: spawns that all succeed, end in each other way,
/// were started with no summary yet and cannot be read, a continuation, and a sub-agent's own calls.
extension FixtureScenario {
    static var subAgentsScenario: FixtureScenario {
        FixtureScenario(
            id: .subAgents,
            title: "Sub-agents",
            summary: "spawn_agents results: all succeed, fail or time out, started, unreadable; continue_subagent; submit_*.",
            screen: .init(
                title: "Sub-agents",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: subAgentMessages,
                toolIndex: subAgentToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Sub-agents fixture",
                bannerDetail: "Each sub-agent call and result as the server sends it.",
                accessibilityID: "fixture.footer.subagents"))
    }

    private static let subAgentCases: [(id: String, tool: String, input: JSONValue, text: String, display: JSONValue?)] = {
        func tasks(_ items: [(String, String)]) -> JSONValue {
            .object(["tasks": .array(items.map { .object(["task": .string($0.0), "mode": .string($0.1)]) })])
        }
        // As the server writes it: a spawn's results name no child; a continuation's
        // single result names its child, under the task "Continue sub-agent".
        func summary(_ results: [(String, JSONValue)], child: String? = nil) -> JSONValue {
            .object([
                "type": .string("subagent_summary"),
                "results": .array(results.enumerated().map { index, item in
                    .object([
                        "agent_id": .string("run-\(index)"), "child_id": child.map { .string($0) } ?? .null,
                        "task": .string(item.0), "outcome": item.1,
                    ])
                }),
            ])
        }
        let success = { (text: String) in JSONValue.object(["type": .string("success"), "result": .string(text)]) }
        return [
            ("tool-spawn-done", "spawn_agents",
             tasks([("Read the sync code and list what it caches", "explore"), ("Run the iOS unit tests", "work")]),
             "Sub-agent results (2 completed):\n\nTask: \"Read the sync code and list what it caches\"\nChild: run-0\nRun: run-0\nCompleted: It caches conversation rows, drafts and the outbox.",
             summary([
                ("Read the sync code and list what it caches", success("It caches conversation rows, drafts and the outbox; nothing else is kept between launches.")),
                ("Run the iOS unit tests", .object(["type": .string("implicit_completion"), "result": .string("All 682 tests passed.")])),
             ])),
            ("tool-spawn-mixed", "spawn_agents",
             tasks([("Profile the transcript scroll", "work"), ("Search the logs for the crash", "explore"), ("Draft the migration", "work")]),
             "Sub-agent results (3 completed):\n\nTask: \"Profile the transcript scroll\"\nChild: run-0\nRun: run-0\nFailed: The simulator could not be booted.",
             summary([
                ("Profile the transcript scroll", .object([
                    "type": .string("failure"), "error": .string("The simulator could not be booted: no runtime for iOS 26.5."),
                    "error_kind": .string("unknown"),
                ])),
                ("Search the logs for the crash", .object(["type": .string("timed_out")])),
                ("Draft the migration", .object(["type": .string("budget_exhausted"), "report": .string("The schema change is written; the backfill is not.")])),
             ])),
            ("tool-spawn-started", "spawn_agents",
             tasks([
                ("Review the patch for races: read each change to the transcript's scroll bridge and the conversation view, list every place two tasks touch the same state, and say for each whether the main actor or a lock protects it", "explore"),
                ("Write the missing test", "work"),
             ]),
             "Spawning 2 sub-agent(s): run-0, run-1", nil),
            ("tool-spawn-unreadable", "spawn_agents",
             tasks([("Check the build", "explore")]),
             "Sub-agent results (1 completed):\n\nTask: \"Check the build\"\nChild: run-0\nRun: run-0\nCompleted: The build passes.",
             .object(["type": .string("subagent_summary"), "results": .array([.object(["task": .string("Check the build")])])])),
            ("tool-continue", "continue_subagent",
             .object([
                "child_id": .string("run-2"), "after_run_id": .string("run-2"), "additional_turns": .number(10),
                "instruction": .string("Finish the backfill and run the migration tests."),
             ]),
             "Child: run-2\nRun: continued-run:run-2\nCompleted: The backfill is written and the migration tests pass.",
             summary([("Continue sub-agent", success("The backfill is written and the migration tests pass."))], child: "run-2")),
            ("tool-submit-result", "submit_result",
             .object(["result": .string("The flaky test waits on a timer; it now waits on the event instead.")]),
             "Result submitted: The flaky test waits on a timer; it now waits on the event instead.", nil),
            ("tool-submit-error", "submit_error",
             .object(["error": .string("The repository has no iOS target to test.")]),
             "Error submitted: The repository has no iOS target to test.", nil),
        ]
    }()

    static var subAgentMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-subagents-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Sub-agents:")])]
                    + subAgentCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string(item.tool), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in subAgentCases.enumerated() {
            messages.append(.init(
                message_id: "m-subagents-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(["tool_use_id": .string(item.id), "content": .string(item.text)]),
                display_data: item.display,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var subAgentToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: subAgentCases.map { ($0.id, ToolUseRef(name: $0.tool, input: $0.input)) })
    }
}
#endif
