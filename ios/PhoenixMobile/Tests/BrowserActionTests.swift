import XCTest

@testable import PhoenixMobile

final class BrowserActionTests: XCTestCase {
    func testEachActionIsWrittenAsTheWebWritesIt() {
        XCTAssertEqual(BrowserAction.line(tool: "browser_navigate", input: .object(["url": .string("http://x/y")])), "→ http://x/y")
        XCTAssertEqual(BrowserAction.line(tool: "browser_click", input: .object(["selector": .string("#a")])), "click \"#a\"")
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_type", input: .object(["selector": .string("#a"), "text": .string("hi"), "clear": .bool(true)])),
            "replace \"#a\" = \"hi\"")
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_key_press", input: .object(["key": .string("Enter"), "modifiers": .array([.string("Meta")])])),
            "key: Meta+Enter")
        XCTAssertEqual(BrowserAction.line(tool: "browser_resize", input: .object(["width": .number(390), "height": .number(844)])), "resize 390x844")
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_wait_for_selector", input: .object(["selector": .string(".t"), "visible": .bool(true)])),
            "wait \".t\" (visible)")
        XCTAssertEqual(BrowserAction.line(tool: "browser_recent_console_logs", input: .object(["limit": .number(20)])), "console logs (20)")
        XCTAssertEqual(BrowserAction.line(tool: "browser_clear_console_logs", input: .object([:])), "clear console")
        XCTAssertEqual(BrowserAction.line(tool: "browser_eval", input: .object(["expression": .string("1 +\n 1")])), "eval: 1 + 1")
    }

    func testAHugeNumberDoesNotTrap() {
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_recent_console_logs", input: .object(["limit": .number(9.223372036854775808e18)])),
            "console logs (9.223372036854776e+18)")
        XCTAssertEqual(BrowserAction.number(20), "20")
    }

    func testAnEvaluationsValueLosesItsTags() {
        XCTAssertEqual(BrowserAction.resultText("<javascript_result>42</javascript_result>"), "42")
        XCTAssertEqual(BrowserAction.resultText("done"), "done")
    }

    func testFailuresKeepTheGenericCard() {
        let index = ConversationSession.toolUseIndex(FixtureScenario.browserMessages)
        for message in FixtureScenario.browserMessages where message.message_type == "tool" {
            let toolUse = message.content["tool_use_id"]?.stringValue.flatMap { index[$0] }
            switch ToolResultCard(content: message.content, toolUse: toolUse, displayData: nil) {
            case .generic: XCTAssertEqual(message.content["is_error"]?.boolValue, true, message.message_id)
            case .browser: XCTAssertNil(message.content["is_error"], message.message_id)
            default: XCTFail(message.message_id)
            }
        }
    }

    func testALongResultSaysItIsCut() {
        XCTAssertNil(BrowserResultCard.truncationNotice(String(repeating: "x", count: 8_000)))
        XCTAssertEqual(
            BrowserResultCard.truncationNotice(String(repeating: "x", count: 20_000)),
            "Showing the first \(8_000.formatted()) of \(20_000.formatted()) characters. Copy takes the whole result.")
    }

    func testAReferenceStandsForAMissingSelector() {
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_click", input: .object(["ref": .string("e12")])), "click ref e12")
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_type", input: .object(["ref": .string("e3"), "text": .string("hi")])),
            "type ref e3 = \"hi\"")
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_click", input: .object(["selector": .string("#go")])), "click \"#go\"")
    }

    func testAShortResultKeepsItsSpaces() {
        let shown = BrowserAction.resultText("<javascript_result>\"a  b\"</javascript_result>")
        XCTAssertEqual(BrowserResultCard.headline(shown), "\"a  b\"")
    }
}
