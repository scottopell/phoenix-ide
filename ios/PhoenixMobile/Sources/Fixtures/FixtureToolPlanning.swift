#if DEBUG
import SwiftUI

/// The planning tools' fixture: proposals and skills, as the server records them.
extension FixtureScenario {
    static var planningScenario: FixtureScenario {
        FixtureScenario(
            id: .planning,
            title: "Planning",
            summary: "propose_task submitted and refused, a plain brief, and skill and external_skill results.",
            screen: .init(
                title: "Planning",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: planningMessages,
                toolIndex: ConversationSession.toolUseIndex(planningMessages),
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Planning fixture",
                bannerDetail: "Each planning call as the server records it.",
                accessibilityID: "fixture.footer.planning"))
    }

    static var planningMessages: [Message] {
        var sequence: Int64 = 0
        func message(_ id: String, _ type: String, _ content: JSONValue) -> Message {
            sequence += 1
            return Message(
                message_id: id, conversation_id: "fixture-conv", sequence_id: sequence, message_type: type,
                content: content, display_data: nil, created_at: "2025-01-02T03:04:15Z")
        }
        func call(_ id: String, _ name: String, _ input: JSONValue) -> JSONValue {
            .array([.object(["type": .string("tool_use"), "id": .string(id), "name": .string(name), "input": input])])
        }
        func result(_ id: String, _ text: String, error: Bool = false) -> JSONValue {
            var value: [String: JSONValue] = ["tool_use_id": .string(id), "content": .string(text)]
            if error { value["is_error"] = .bool(true) }
            return .object(value)
        }
        let skillBody = (1...14).map { "\($0). Step \($0) of the release checklist: verify, then record the result." }
            .joined(separator: "\n")
        return [
            message("m-skill", "agent", call("p-skill", "skill", .object([
                "skill_name": .string("phoenix-release"), "args": .string("v0.42.0"),
            ]))),
            message("m-skill-result", "tool", result("p-skill", "# Release\n\n" + skillBody)),
            message("m-external", "agent", call("p-external", "external_skill", .object(["skill_name": .string("team-style")]))),
            message("m-external-result", "tool", result("p-external", "Write commit subjects in the imperative.\nKeep PR bodies under 300 words.")),
            message("m-skill-missing", "agent", call("p-missing", "skill", .object(["skill_name": .string("deploy-everything")]))),
            message("m-skill-missing-result", "tool", result("p-missing", "Skill 'deploy-everything' not found.", error: true)),
            message("m-propose-refused", "agent", call("p-refused", "propose_task", .object([
                "task_file": .string("notes/plan.txt"),
            ]))),
            message("m-propose-refused-result", "tool", result("p-refused", "task_file must be a markdown (.md) file.", error: true)),
            message("m-propose-brief", "agent", call("p-brief", "propose_task", .object(["task_file": .string("docs/plan.md")]))),
            message("m-propose-brief-result", "tool", result("p-brief", "Plan submitted for review")),
            message("m-propose", "agent", call("p-task", "propose_task", .object([
                "task_file": .string("tasks/71003-p2-ready--ios-transcript-older-messages.md"),
            ]))),
            message("m-propose-result", "tool", result("p-task", "Plan submitted for review")),
        ]
    }
}
#endif
