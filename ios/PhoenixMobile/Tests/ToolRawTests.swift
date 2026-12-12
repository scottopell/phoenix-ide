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

/// Every card of its own is drawn through `ToolRawMenu`, carrying what the generic card shows.
final class ToolRawRoutingTests: XCTestCase {
    func testEveryRendererOfItsOwnCarriesTheRawCallOrResult() {
        var reached = Set<ToolRenderer>()
        for screen in FixtureScenario.all.compactMap(\.screen) {
            for message in screen.messages {
                if message.message_type == "agent" {
                    for block in message.content.arrayValue ?? [] where block["type"]?.stringValue == "tool_use" {
                        switch ToolUseBlockView.drawing(block) {
                        case .own(_, let raw):
                            XCTAssertEqual(raw.text, ToolRaw.call(block["input"]).text)
                            reached.insert(ToolRenderer(toolName: block["name"]?.stringValue))
                        case .generic:
                            if case .generic = ToolCallCard(block) {} else { XCTFail("a call of its own drawn generic") }
                        case .hidden:
                            XCTFail("a call is never hidden")
                        }
                    }
                } else if message.message_type == "tool" {
                    let toolUse = message.content["tool_use_id"]?.stringValue.flatMap { screen.toolIndex[$0] }
                    let origin = ToolResultOrigin(messageID: message.message_id, conversationID: message.conversation_id)
                    let card = ToolResultCard(
                        content: message.content, toolUse: toolUse, displayData: message.display_data, origin: origin)
                    switch ToolResultMessageView.drawing(
                        content: message.content, toolUse: toolUse, displayData: message.display_data, origin: origin
                    ) {
                    case .own(_, let raw):
                        XCTAssertEqual(raw.text, ToolRaw.result(message.content).text)
                        reached.insert(ToolRenderer(toolName: toolUse?.name))
                    case .generic:
                        if case .generic = card {} else { XCTFail("a result of its own drawn generic") }
                    case .hidden:
                        if case .hidden = card {} else { XCTFail("a shown result hidden") }
                    }
                }
            }
        }
        XCTAssertEqual(Set(ToolRenderer.allCases).subtracting([.generic, .plain]).subtracting(reached), [],
                       "each renderer of its own is reached by a fixture, through the raw menu")
    }

    /// Text in a card of its own is made selectable only through `toolTextSelectable`,
    /// whose menu keeps Copy beside the card's Show raw.
    func testCardsOfTheirOwnMakeTextSelectableOnlyThroughTheirMenu() throws {
        let views = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("Sources/Views")
        for file in ["ToolViews", "TerminalViews", "SubAgentViews", "ImageResultViews", "ReadFileViews", "PatchViews"] {
            let source = try String(contentsOf: views.appendingPathComponent("\(file).swift"), encoding: .utf8)
            XCTAssertFalse(source.contains(".textSelection("), "\(file) selects text without the card's menu")
        }
    }
}
