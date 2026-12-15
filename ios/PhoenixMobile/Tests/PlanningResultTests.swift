import XCTest

@testable import PhoenixMobile

final class PlanningResultTests: XCTestCase {
    func testATaskmdFileNameSaysItsTask() {
        XCTAssertEqual(
            TaskFileName("tasks/71003-p2-ready--ios-transcript-older-messages.md"),
            TaskFileName("71003-p2-ready--ios-transcript-older-messages.md"))
        let task = TaskFileName("tasks/1-p0-in-progress--fix-it.md")
        XCTAssertEqual(task?.id, "1")
        XCTAssertEqual(task?.priority, "p0")
        XCTAssertEqual(task?.status, "in-progress")
        XCTAssertEqual(task?.slug, "fix-it")
        for path in ["docs/plan.md", "tasks/71003-p9-ready--x.md", "tasks/a1-p2-ready--x.md",
                     "tasks/1-p2-someday--x.md", "tasks/1-p2-ready--.md", "tasks/1-p2-ready--x.txt"] {
            XCTAssertNil(TaskFileName(path), path)
        }
    }

    func testPlanningResults() {
        XCTAssertEqual(PlanningResult(toolName: "propose_task", text: "Plan submitted for review"), .submitted)
        XCTAssertNil(PlanningResult(toolName: "propose_task", text: "something else"))
        XCTAssertEqual(PlanningResult(toolName: "external_skill", text: "x"), .skill(text: "x", external: true))
        XCTAssertNil(PlanningResult(toolName: "skill", text: ""))
    }

    func testRefusalsKeepTheGenericCard() {
        let index = ConversationSession.toolUseIndex(FixtureScenario.planningMessages)
        for message in FixtureScenario.planningMessages where message.message_type == "tool" {
            let toolUse = message.content["tool_use_id"]?.stringValue.flatMap { index[$0] }
            let card = ToolResultCard(content: message.content, toolUse: toolUse, displayData: nil)
            let refused = message.content["is_error"]?.boolValue == true
            switch card {
            case .generic: XCTAssertTrue(refused, message.message_id)
            case .planning: XCTAssertFalse(refused, message.message_id)
            default: XCTFail(message.message_id)
            }
        }
    }

    func testALoadedSkillIsOneLineWithItsTitle() {
        XCTAssertEqual(PlanningResultCard.headline("# Release\n\n1. Step one"), "Loaded 3 lines · Release")
        XCTAssertEqual(PlanningResultCard.headline("Base directory for this skill: /x"), "Loaded 1 line")
    }
}
