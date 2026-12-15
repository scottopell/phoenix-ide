import XCTest
@testable import PhoenixMobile

final class ToolRendererTests: XCTestCase {
    func testTheTableIsSortedByNameWithEachToolOnce() {
        let names = ToolRenderer.table.map(\.key)
        XCTAssertEqual(names, names.sorted())
        XCTAssertEqual(Set(names).count, names.count, "each tool has one line")
    }

    func testEachToolReachesItsRenderer() {
        XCTAssertEqual(ToolRenderer(toolName: "bash"), .bash)
        XCTAssertEqual(ToolRenderer(toolName: "browser_take_screenshot"), .images)
        XCTAssertEqual(ToolRenderer(toolName: "patch"), .patch)
        XCTAssertEqual(ToolRenderer(toolName: "present_svg"), .presentSvg)
        XCTAssertEqual(ToolRenderer(toolName: "read_file"), .readFile)
        XCTAssertEqual(ToolRenderer(toolName: "ask_user_question"), .askUserQuestion)
        XCTAssertEqual(ToolRenderer(toolName: "post_user_question"), .postUserQuestion)
        XCTAssertEqual(ToolRenderer(toolName: "list_user_questions"), .questionTool)
        XCTAssertEqual(ToolRenderer(toolName: "withdraw_user_question"), .questionTool)
        XCTAssertEqual(ToolRenderer(toolName: "answer_conversation_question"), .answerConversationQuestion)
        XCTAssertEqual(ToolRenderer(toolName: "browser_navigate"), .browser)
        XCTAssertEqual(ToolRenderer(toolName: "browser_snapshot"), .browser)
        XCTAssertEqual(ToolRenderer(toolName: "browser_profile"), .browserProfile)
        XCTAssertEqual(ToolRenderer(toolName: "search"), .search)
        XCTAssertEqual(ToolRenderer(toolName: "keyword_search"), .keywordSearch)
        XCTAssertEqual(ToolRenderer(toolName: "tool_search"), .toolSearch)
        XCTAssertEqual(ToolRenderer(toolName: "send_conversation_message"), .coordinator)
        XCTAssertEqual(ToolRenderer(toolName: "query_database"), .coordinator)
        XCTAssertEqual(ToolRenderer(toolName: "propose_task"), .proposeTask)
        XCTAssertEqual(ToolRenderer(toolName: "skill"), .skill)
        XCTAssertEqual(ToolRenderer(toolName: "external_skill"), .skill)
        XCTAssertEqual(ToolRenderer(toolName: "read_image"), .images)
        XCTAssertEqual(ToolRenderer(toolName: "spawn_agents"), .spawnAgents)
        XCTAssertEqual(ToolRenderer(toolName: "continue_subagent"), .continueSubagent)
        XCTAssertEqual(ToolRenderer(toolName: "submit_result"), .submit)
        XCTAssertEqual(ToolRenderer(toolName: "submit_partial"), .submit)
        XCTAssertEqual(ToolRenderer(toolName: "submit_error"), .submit)
        XCTAssertEqual(ToolRenderer(toolName: "terminal_command_history"), .terminalCommands)
        XCTAssertEqual(ToolRenderer(toolName: "terminal_last_command"), .terminalCommands)
        XCTAssertEqual(ToolRenderer(toolName: "think"), .think)
        XCTAssertEqual(ToolRenderer(toolName: "tmux"), .tmux)
        XCTAssertEqual(ToolRenderer(toolName: "tmux_run"), .tmuxRun)
        XCTAssertEqual(ToolRenderer(toolName: "github__create_issue"), .generic)
        XCTAssertEqual(ToolRenderer(toolName: nil), .generic)
    }
}
