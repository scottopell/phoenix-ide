import SwiftUI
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

    private func message(_ json: String) throws -> Message {
        try JSONDecoder().decode(Message.self, from: Data(json.utf8))
    }

    /// A `think` call's result arriving before another call's does not close the turn: the
    /// later result still reaches its chip, and the thought stays with the turn.
    func testAThinkResultKeepsItsTurnOpen() throws {
        let messages = [
            try message(#"{"message_id":"a","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Reading it."},{"type":"tool_use","id":"t1","name":"think","input":{"thoughts":"x"}},{"type":"tool_use","id":"r1","name":"read_file","input":{"path":"a.swift"}}]}"#),
            try message(#"{"message_id":"tr","sequence_id":2,"message_type":"tool","content":{"tool_use_id":"t1","content":"ok"}}"#),
            try message(#"{"message_id":"rr","sequence_id":3,"message_type":"tool","content":{"tool_use_id":"r1","content":"let a = 1"}}"#),
        ]
        let units = TranscriptUnit.build(messages, compact: true)
        XCTAssertEqual(units.count, 1, "one turn, with both results")
        guard case .agentTurn(let turn) = units.first else { return XCTFail("a turn") }
        XCTAssertEqual(turn.outcome("r1"), .done, "the read's result reached its chip")
        XCTAssertEqual(turn.asides.map(\.message_id), ["tr"])
        XCTAssertTrue(units[0].contains("tr") && units[0].contains("rr"))
        XCTAssertEqual(units[0].messages.map(\.message_id), ["a", "tr", "rr"])
    }

    /// Two turns that reuse a call id keep apart what the reader opened in each: every part
    /// of a turn is scoped by its message, as a message row's are.
    @MainActor
    func testTwoTurnsReusingACallIDKeepTheirOwnDisclosure() throws {
        func turn(_ id: String) throws -> AgentTurn {
            try XCTUnwrap(AgentTurn(try message(#"{"message_id":"\#(id)","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Run it."},{"type":"tool_use","id":"x","name":"read_file","input":{"path":"a.swift"}}]}"#)))
        }
        var first = try turn("turn-a"), second = try turn("turn-b")
        let result = try message(#"{"message_id":"rx","sequence_id":2,"message_type":"tool","content":{"tool_use_id":"x","content":"let a = 1"}}"#)
        first.results["x"] = result
        second.results["x"] = result
        for turn in [first, second] where ToolChipSelection.shared.selected(in: turn.agent.message_id) != "x" {
            ToolChipSelection.shared.toggle("x", in: turn.agent.message_id)
        }
        let state = TranscriptRowState()
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 1200)
        window.rootViewController = UIHostingController(rootView: VStack {
            AgentTurnRow(turn: first, toolIndex: [:])
            AgentTurnRow(turn: second, toolIndex: [:])
        }.environment(state).frame(width: 360))
        window.isHidden = false
        defer { window.isHidden = true }
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        let byName = Dictionary(grouping: state.keysForTesting, by: \.name)
        XCTAssertFalse(byName.isEmpty, "the opened calls read their disclosure state")
        for (name, keys) in byName {
            XCTAssertEqual(Set(keys.compactMap(\.scope.parts.first)), ["turn-a", "turn-b"], "\(name) is kept per turn")
        }
    }
}
