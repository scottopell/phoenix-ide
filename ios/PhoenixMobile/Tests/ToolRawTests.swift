import XCTest

@testable import PhoenixMobile

/// What a tool sent or returned stays readable under each card of its own.
final class ToolRawTests: XCTestCase {
    func testARawCallIsItsInputAndARawResultItsOutput() {
        XCTAssertEqual(ToolRaw.call(.object(["cmd": .string("ls")])).text, "{cmd: ls}")
        XCTAssertEqual(ToolRaw.result(.object(["tool_use_id": .string("t"), "content": .string("out")])).text, "out")
        XCTAssertEqual(ToolRaw.result(.object(["tool_use_id": .string("t"), "error": .string("boom")])).text, "boom")
    }

    func testOnlyARawTextThatIsTooLongIsCut() {
        let long = ToolRaw.call(.string(String(repeating: "a", count: ToolRaw.shownCharacters + 3)))
        XCTAssertEqual(long.shown.text.count, ToolRaw.shownCharacters)
        XCTAssertEqual(long.shown.total, ToolRaw.shownCharacters + 3)
        XCTAssertNil(ToolRaw.call(.string("short")).shown.total)
    }

    private func result(_ tool: String?, _ text: String, error: Bool = false, display: JSONValue? = nil) -> ToolResultCard {
        ToolResultCard(
            content: .object(["tool_use_id": .string("t"), "content": .string(text), "is_error": .bool(error)]),
            toolUse: tool.map { ToolUseRef(name: $0, input: nil) },
            displayData: display)
    }

    func testWhichResultsAreDrawnByTheirOwnCards() {
        guard case .hidden = result("think", "Thoughts recorded") else { return XCTFail("think") }
        guard case .generic = result("think", "failed", error: true) else { return XCTFail("think error") }
        guard case .hidden = result("submit_result", "Result submitted: x") else { return XCTFail("submit") }
        guard case .generic = result("github__create_issue", "{}") else { return XCTFail("unknown tool") }
        guard case .generic = result(nil, "no call") else { return XCTFail("no call") }
        guard case .generic = result("read_file", "1\tline") else { return XCTFail("read_file without display data") }
        let display = JSONValue.object([
            "type": .string("read_file"), "path": .string("a.swift"), "requested_offset": .number(1), "requested_limit": .number(10),
            "returned_start_line": .number(1), "returned_end_line": .number(1), "returned_line_count": .number(1),
            "total_line_count": .number(1), "remaining_line_count": .number(0), "viewer_available": .bool(true),
        ])
        guard case .readFile = result("read_file", "1\tline", display: display) else { return XCTFail("read_file") }
    }
}
