import XCTest

@testable import PhoenixMobile

final class CoordinatorToolTests: XCTestCase {
    func testEachCallNamesItsTarget() {
        XCTAssertEqual(
            CoordinatorTool.summary(tool: "send_conversation_message", input: .object([
                "target": .string("@conv:x"), "message": .string("Hello there"), "message_id": .string("m"),
            ])),
            "@conv:x: Hello there")
        XCTAssertEqual(CoordinatorTool.summary(tool: "search_conversations", input: .object(["query": .string("scroll")])), "scroll")
        XCTAssertEqual(CoordinatorTool.summary(tool: "read_goal", input: .object(["minimum_version": .number(3), "timeout_seconds": .number(5)])), "3")
        XCTAssertEqual(CoordinatorTool.summary(tool: "close_conversation", input: .object(["request": .object(["product_conversation_id": .string("pc-1")])])), "pc-1")
        XCTAssertEqual(CoordinatorTool.summary(tool: "list_watched_conversations", input: .object([:])), "")
        XCTAssertEqual(CoordinatorTool.summary(tool: "query_database", input: .object(["sql": .string(String(repeating: "a", count: 500))])).count, 120)
    }

    func testEveryCoordinationToolHasItsTargetFieldsAndIsDrawnByTheCard() {
        for name in CoordinatorTool.targetFields.keys {
            XCTAssertEqual(ToolRenderer(toolName: name), .coordinator, name)
        }
        XCTAssertEqual(CoordinatorTool.targetFields.count, 22)
    }

    func testAResultIsSummedUpByItsStatusOrFirstLine() {
        XCTAssertEqual(CoordinatorTool.resultSummary(#"{"outcome":"queued_as_steering"}"#), "queued as steering")
        XCTAssertEqual(CoordinatorTool.resultSummary(#"{"status":"answered"}"#), "answered")
        XCTAssertEqual(CoordinatorTool.resultSummary("\n3 conversations match:\n- a"), "3 conversations match:")
    }

    func testRefusalsAndEmptyResultsKeepTheGenericCard() {
        let index = ConversationSession.toolUseIndex(FixtureScenario.coordinatorMessages)
        for message in FixtureScenario.coordinatorMessages where message.message_type == "tool" {
            let toolUse = message.content["tool_use_id"]?.stringValue.flatMap { index[$0] }
            let card = ToolResultCard(content: message.content, toolUse: toolUse, displayData: nil)
            switch card {
            case .generic: XCTAssertEqual(message.content["is_error"]?.boolValue, true, message.message_id)
            case .coordinator: XCTAssertNil(message.content["is_error"], message.message_id)
            default: XCTFail(message.message_id)
            }
        }
    }
}
