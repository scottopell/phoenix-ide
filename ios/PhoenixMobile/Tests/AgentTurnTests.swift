import XCTest

@testable import PhoenixMobile

/// REQ-IOS-030: an agent message with prose and tool calls keeps its prose and draws its calls
/// as chips, each with how it ended; a bash chip keeps the command, the status, the duration
/// and the last lines of output.
final class AgentTurnTests: XCTestCase {
    private var turns: [AgentTurn] {
        TranscriptUnit.build(FixtureScenario.agentTurnMessages, compact: true).compactMap {
            if case .agentTurn(let turn) = $0 { return turn } else { return nil }
        }
    }

    func testEachMessageWithProseAndCallsIsOneTurnWithItsResults() {
        let units = TranscriptUnit.build(FixtureScenario.agentTurnMessages, compact: true)
        XCTAssertEqual(units.count, 3, "the prompt and two turns")
        XCTAssertEqual(turns.map { $0.calls.map(\.id) }, [["c1", "c2", "c3"], ["c4", "c5"]])
        XCTAssertEqual(turns.map { $0.results.count }, [3, 2])
        XCTAssertTrue(units[1].contains("m-turn-4"), "a result inside the turn")
    }

    func testHowEachCallEnded() {
        XCTAssertEqual(turns[0].outcome("c1"), .done)
        XCTAssertEqual(turns[0].outcome("c2"), .done)
        XCTAssertEqual(turns[0].outcome("c3"), .failed, "exit 65, without the error mark")
        XCTAssertEqual(turns[1].outcome("c5"), .underWay, "still running")
    }

    func testABashChipKeepsCommandStatusDurationAndTail() {
        let call = turns[0].calls[2]
        let chip = BashChip(block: call.block, result: turns[0].results["c3"], outcome: .failed, open: false) {}
        XCTAssertEqual(chip.status, "exited 65")
        XCTAssertEqual(chip.duration, "41.2 s")
        XCTAssertEqual(chip.tail.count, BashChip.tailLines)
        XCTAssertEqual(chip.tail.last.map(String.init), "** TEST FAILED **")
        let running = BashChip(block: turns[1].calls[1].block, result: turns[1].results["c5"], outcome: .underWay, open: false) {}
        XCTAssertEqual(running.status, "running")
    }

    func testAChipNamesWhatTheCallWasGiven() {
        XCTAssertEqual(ToolChip.summary(.object(["path": .string("Sources/Store/DraftStore.swift")])), "Sources/Store/DraftStore.swift")
        XCTAssertEqual(ToolChip.summary(.object(["b": .string("second"), "a": .string("first")])), "first")
        XCTAssertEqual(ToolChip.summary(nil), "")
    }

    func testProseWithoutCallsAndThinkAloneAreNotTurns() throws {
        let think = try JSONDecoder().decode(Message.self, from: Data(#"""
            {"message_id":"t","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Hm."},{"type":"tool_use","id":"t1","name":"think","input":{"thoughts":"x"}}]}
            """#.utf8))
        XCTAssertNil(AgentTurn(think))
        XCTAssertNil(AgentTurn(FixtureScenario.toolRunMessages[1]), "prose alone")
    }

    func testWithTheSwitchOffTheCallsAreCards() {
        XCTAssertTrue(TranscriptUnit.build(FixtureScenario.agentTurnMessages, compact: false).allSatisfy {
            if case .message = $0 { return true } else { return false }
        })
    }
}
