#if DEBUG
import SwiftUI

/// The browser_profile fixture: each action with figures, one without, and a blocked run.
extension FixtureScenario {
    static var profileScenario: FixtureScenario {
        FixtureScenario(
            id: .profile,
            title: "Profile",
            summary: "browser_profile: a scenario, a heap diff, a CPU profile, a trace, metrics, a throttle and a blocked scenario.",
            screen: .init(
                title: "Profile",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: profileMessages,
                toolIndex: ConversationSession.toolUseIndex(profileMessages),
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Profile fixture",
                bannerDetail: "Each browser_profile action as the server records it.",
                accessibilityID: "fixture.footer.profile"))
    }

    static var profileMessages: [Message] {
        func sample(_ run: Int, script: Double, wall: Double, heap: Double) -> JSONValue {
            .object([
                "run_index": .number(Double(run)), "script_ms": .number(script), "long_tasks": .number(Double(run % 2)),
                "wall_ms": .number(wall), "dom_nodes": .number(1_840), "gc_ran": .bool(true),
                "js_heap_used": .number(heap), "react_status": .string("measured"),
                "react_commits": .number(3), "react_actual_ms": .number(script / 3),
            ])
        }
        let scenario: JSONValue = .object([
            "outcome": .string("completed"), "requested_runs": .number(3), "warmup": .number(1),
            "raw_samples": .array([sample(0, script: 42.5, wall: 120, heap: 18_400_000),
                                   sample(1, script: 38.1, wall: 112, heap: 18_600_000),
                                   sample(2, script: 40.7, wall: 118, heap: 18_500_000)]),
            "methodology_warnings": .array([]), "samples_path": .string("/tmp/profile/samples.json"),
        ])
        let heap: JSONValue = .object([
            "baseline": .string("/tmp/profile/base.heapsnapshot"), "post": .string("/tmp/profile/post.heapsnapshot"),
            "node_count_delta": .number(1_204), "self_size_delta_bytes": .number(2_400_000),
            "detached_dom_nodes": .object(["baseline": .number(0), "post": .number(12)]),
        ])
        let cpu: JSONValue = .object(["cpu_summary": .object([
            "total": .number(812.4), "path": .string("/tmp/profile/cpu.cpuprofile"), "hitcount_fallback": .bool(false),
            "top_by_self": .array((1...8).map { .object(["label": .string("renderRow \($0) (Transcript.tsx:\(100 + $0))"), "value": .number(Double(90 - $0 * 9)), "percent": .number(Double(11 - $0))]) }),
            "top_by_total": .array([.object(["label": .string("commitRoot (react-dom.js:1)"), "value": .number(402), "percent": .number(49.5)])]),
        ])])
        let trace: JSONValue = .object(["trace": .object([
            "event_count": .number(48_211), "long_task_count": .number(2), "long_task_total_ms": .number(141.2),
            "path": .string("/tmp/profile/trace.json"),
            "long_tasks": .array([.object(["name": .string("RunTask"), "ms": .number(88.0)]), .object(["name": .string("FunctionCall"), "ms": .number(53.2)])]),
        ])])
        let metrics: JSONValue = .object(["metrics": .object([
            "JSHeapUsedSize": .number(18_500_000), "Nodes": .number(1_840), "ScriptDuration": .number(0.412), "LayoutCount": .number(31),
        ])])
        let blocked: JSONValue = .object([
            "outcome": .string("blocked"), "blocked_step": .string("click #send: no element"), "raw_samples": .array([]),
            "methodology_warnings": .array([.string("First run was cold: discard it")]),
        ])
        let cases: [(String, JSONValue, String, JSONValue?, Bool)] = [
            ("p-scenario", .object(["action": .string("run_scenario"), "steps": .array([.object([:]), .object([:])]), "runs": .number(3), "warmup": .number(1)]), "Scenario complete.", scenario, false),
            ("p-heap", .object(["action": .string("heap_snapshot"), "baseline": .string("/tmp/profile/base.heapsnapshot")]), "Heap diff written.", heap, false),
            ("p-cpu", .object(["action": .string("cpu_stop")]), "CPU profile written.", cpu, false),
            ("p-trace", .object(["action": .string("trace_stop")]), "Trace written.", trace, false),
            ("p-metrics", .object(["action": .string("metrics")]), "Metrics read.", metrics, false),
            ("p-throttle", .object(["action": .string("throttle"), "rate": .number(4)]), "CPU throttled 4x.", nil, false),
            ("p-blocked", .object(["action": .string("run_scenario"), "steps": .array([.object([:])])]), "Scenario blocked at step 1.", blocked, true),
        ]
        var sequence: Int64 = 0
        var messages: [Message] = []
        for (id, input, text, display, error) in cases {
            sequence += 1
            messages.append(Message(
                message_id: "m-\(id)", conversation_id: "fixture-conv", sequence_id: sequence, message_type: "agent",
                content: .array([.object(["type": .string("tool_use"), "id": .string(id), "name": .string("browser_profile"), "input": input])]),
                display_data: nil, created_at: "2025-01-02T03:04:15Z"))
            sequence += 1
            var result: [String: JSONValue] = ["tool_use_id": .string(id), "content": .string(text)]
            if error { result["is_error"] = .bool(true) }
            messages.append(Message(
                message_id: "m-\(id)-result", conversation_id: "fixture-conv", sequence_id: sequence, message_type: "tool",
                content: .object(result), display_data: display, created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }
}
#endif
