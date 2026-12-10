import XCTest

@testable import PhoenixMobile

/// REQ-IOS-030: runs of tool activity are one row; what is under way is drawn call by call.
final class ToolRunTests: XCTestCase {
    private func kinds(_ units: [TranscriptUnit]) -> [String] {
        units.map {
            switch $0 {
            case .message(let message): message.message_type
            case .toolRun(let run): "run\(run.calls.count)"
            }
        }
    }

    func testTheBusyTurnIsProseAndTwoRunsWithTheRunUnderWayDrawnCallByCall() {
        let units = TranscriptUnit.build(FixtureScenario.toolRunMessages, compact: true)
        XCTAssertEqual(kinds(units), ["user", "agent", "run7", "agent", "run2", "agent", "agent", "tool", "agent"])
    }

    func testARunSaysHowManyCallsOfEachToolAndHowManyFailed() throws {
        let units = TranscriptUnit.build(FixtureScenario.toolRunMessages, compact: true)
        guard case .toolRun(let run) = units[2] else { return XCTFail("a run") }
        XCTAssertEqual(run.label, "7 tool calls")
        XCTAssertEqual(run.summary, "bash 4, read_file 3 · 1 failed")
        XCTAssertEqual(run.id, "m-run-3", "its first message, which a jump scrolls to")
        XCTAssertTrue(units[2].contains("m-run-9"), "a result inside it")
    }

    func testOneCallAloneIsNotARun() {
        let messages = Array(FixtureScenario.toolRunMessages.prefix(4))
        XCTAssertEqual(kinds(TranscriptUnit.build(messages, compact: true)), ["user", "agent", "agent", "tool"])
    }

    func testThinkIsNotToolActivityToCollapse() throws {
        let think = try JSONDecoder().decode(Message.self, from: Data(#"""
            {"message_id":"t","sequence_id":99,"message_type":"agent","content":[{"type":"tool_use","id":"t1","name":"think","input":{"thoughts":"hm"}}]}
            """#.utf8))
        let messages = Array(FixtureScenario.toolRunMessages.prefix(6)) + [think] + Array(FixtureScenario.toolRunMessages[6..<10])
        XCTAssertEqual(kinds(TranscriptUnit.build(messages, compact: true)), ["user", "agent", "run2", "agent", "run2"])
    }

    func testWithTheSwitchOffEveryMessageIsItsOwnRow() {
        let messages = FixtureScenario.toolRunMessages
        XCTAssertEqual(TranscriptUnit.build(messages, compact: false).count, messages.count)
    }

    func testTheDefaultIsCompact() {
        XCTAssertTrue(CompactToolActivity.defaultOn)
    }
}
