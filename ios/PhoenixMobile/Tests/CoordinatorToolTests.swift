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
        XCTAssertEqual(
            CoordinatorTool.summary(tool: "create_conversation", input: .object(["request": .object([
                "op": .string("create"), "request_id": .string("u"), "cwd": .string("/repo"),
                "objective": .string("Fix the scroll"), "start": .string("submit_objective"),
            ])])),
            "create: Fix the scroll")
        XCTAssertEqual(
            CoordinatorTool.summary(tool: "rename_conversation", input: .object(["request": .object([
                "op": .string("rename"), "operation_id": .string("u"), "product_conversation_id": .string("pc"),
                "expected_root_transcript_id": .string("r"), "expected_name_revision": .number(0), "title": .string("New name"),
            ])])),
            "rename: New name")
        XCTAssertEqual(
            CoordinatorTool.summary(tool: "rename_conversation", input: .object(["request": .object(["op": .string("read"), "operation_id": .string("u")])])),
            "read")
        XCTAssertEqual(
            CoordinatorTool.summary(tool: "prepare_goal", input: .object([
                "target": .string("pc-7"), "action": .object(["state": .string("paused"), "reason": .string("waiting on CI")]),
            ])),
            "pc-7")
        XCTAssertEqual(
            CoordinatorTool.summary(tool: "read_goal", input: .object(["minimum_version": .number(9.223372036854775807e18)])),
            "9.223372036854776e+18", "no trap on a number beyond Int64")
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

    func testALongResultSaysItIsCut() {
        XCTAssertNil(CoordinatorResultCard.truncationNotice(String(repeating: "x", count: 8_000)))
        let notice = CoordinatorResultCard.truncationNotice(String(repeating: "x", count: 65_536))
        XCTAssertEqual(notice, "Showing the first \(8_000.formatted()) of \(65_536.formatted()) characters. Copy takes the whole result.")
    }
}
