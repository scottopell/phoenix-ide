import XCTest

@testable import PhoenixMobile

/// REQ-IOS-030: runs of tool activity are one row; what is under way is drawn call by call.
final class ToolRunTests: XCTestCase {
    private func kinds(_ units: [TranscriptUnit]) -> [String] {
        units.map {
            switch $0 {
            case .message(let message): message.message_type
            case .toolRun(let run): "run\(run.calls.count)"
            case .agentTurn(let turn): "turn\(turn.calls.count)/\(turn.results.count)"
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

    /// A bash command that exited non-zero comes back without the error mark, as the server
    /// sends it; one still running keeps its run drawn call by call.
    func testABashExitAndARunningCommandAreReadFromTheResult() throws {
        func bashPair(_ id: String, _ text: String) throws -> [Message] {
            try [
                JSONDecoder().decode(Message.self, from: Data(#"{"message_id":"a\#(id)","sequence_id":1,"message_type":"agent","content":[{"type":"tool_use","id":"\#(id)","name":"bash","input":{"cmd":"x"}}]}"#.utf8)),
                Message(message_id: "t\(id)", conversation_id: nil, sequence_id: 2, message_type: "tool",
                        content: .object(["tool_use_id": .string(id), "content": .string(text), "is_error": .bool(false)]),
                        display_data: nil, created_at: nil),
            ]
        }
        let failedThenOK = try bashPair("b1", #"{"status":"exited","exit_code":2,"lines":[]}"#)
            + bashPair("b2", #"{"status":"exited","exit_code":0,"lines":[]}"#)
        guard case .toolRun(let run) = TranscriptUnit.build(failedThenOK, compact: true).first else { return XCTFail("a run") }
        XCTAssertEqual(run.summary, "bash 2 · 1 failed")
        let stillRunning = try bashPair("b1", #"{"status":"exited","exit_code":0,"lines":[]}"#)
            + bashPair("b2", #"{"status":"still_running","handle":"h","lines":[]}"#)
        XCTAssertEqual(kinds(TranscriptUnit.build(stillRunning, compact: true)), ["agent", "tool", "agent", "tool"], "under way")
    }

    /// A command that outlasted its wait reports still running; a later wait on its handle
    /// that saw it end closes the run, while one that saw it still running does not.
    func testALaterWaitThatSawTheCommandEndClosesTheRun() throws {
        func bashPair(_ id: String, _ input: String, _ text: String) throws -> [Message] {
            try [
                JSONDecoder().decode(Message.self, from: Data(#"{"message_id":"a\#(id)","sequence_id":1,"message_type":"agent","content":[{"type":"tool_use","id":"\#(id)","name":"bash","input":\#(input)}]}"#.utf8)),
                Message(message_id: "t\(id)", conversation_id: nil, sequence_id: 2, message_type: "tool",
                        content: .object(["tool_use_id": .string(id), "content": .string(text), "is_error": .bool(false)]),
                        display_data: nil, created_at: nil),
            ]
        }
        let started = try bashPair("w1", #"{"cmd":"make"}"#, #"{"status":"still_running","handle":"b-7","lines":[]}"#)
        let ended = try started
            + bashPair("w2", #"{"op":"wait","handle":"b-7"}"#, #"{"status":"exited","handle":"b-7","exit_code":0,"lines":[]}"#)
        guard case .toolRun(let run) = try XCTUnwrap(TranscriptUnit.build(ended, compact: true).first) else {
            return XCTFail("one run: \(kinds(TranscriptUnit.build(ended, compact: true)))")
        }
        XCTAssertEqual(run.summary, "bash 2")
        let stillGoing = try started
            + bashPair("w3", #"{"op":"wait","handle":"b-7"}"#, #"{"status":"still_running","handle":"b-7","lines":[]}"#)
        XCTAssertEqual(kinds(TranscriptUnit.build(stillGoing, compact: true)), ["agent", "tool", "agent", "tool"], "still under way")
    }

    /// The transcript groups its runs again on each redraw, as a reply streams: a bash
    /// result is read once, not on every redraw.
    func testARedrawReadsNoBashResultAgain() throws {
        let output = (0..<100).map { #""line \#($0)""# }.joined(separator: ",")
        var messages: [Message] = []
        for i in 0..<200 {
            messages += try [
                JSONDecoder().decode(Message.self, from: Data(#"{"message_id":"ra\#(i)","sequence_id":\#(2 * i),"message_type":"agent","content":[{"type":"tool_use","id":"r\#(i)","name":"bash","input":{"cmd":"x"}}]}"#.utf8)),
                Message(message_id: "rt\(i)", conversation_id: nil, sequence_id: Int64(2 * i + 1), message_type: "tool",
                        content: .object(["tool_use_id": .string("r\(i)"), "content": .string(#"{"status":"exited","exit_code":0,"lines":[\#(output)]}"#), "is_error": .bool(false)]),
                        display_data: nil, created_at: nil),
            ]
        }
        let first = TranscriptUnit.build(messages, compact: true)
        let decoded = BashOutcome.decodes
        let again = TranscriptUnit.build(messages, compact: true)
        XCTAssertEqual(BashOutcome.decodes, decoded, "nothing decoded again")
        XCTAssertEqual(first.count, 1)
        XCTAssertEqual(again.count, 1)
    }

    /// A provider may use a call's id again in a later response: the earlier call's result
    /// does not answer the later one, which stays under way until its own result comes.
    func testAReusedCallIDIsAnsweredOnlyByItsOwnResult() throws {
        func call(_ message: String, _ id: String, _ seq: Int64) throws -> Message {
            try JSONDecoder().decode(Message.self, from: Data(#"{"message_id":"\#(message)","sequence_id":\#(seq),"message_type":"agent","content":[{"type":"tool_use","id":"\#(id)","name":"read_file","input":{"path":"a"}}]}"#.utf8))
        }
        func result(_ message: String, _ id: String, _ seq: Int64) -> Message {
            Message(message_id: message, conversation_id: nil, sequence_id: seq, message_type: "tool",
                    content: .object(["tool_use_id": .string(id), "content": .string("ok"), "is_error": .bool(false)]),
                    display_data: nil, created_at: nil)
        }
        let underWay = try [call("u1", "x", 1), result("r1", "x", 2), call("u2", "x", 3)]
        XCTAssertEqual(kinds(TranscriptUnit.build(underWay, compact: true)), ["agent", "tool", "agent"], "the second call is under way")
        let done = try underWay + [result("r2", "x", 4)]
        guard case .toolRun(let run) = try XCTUnwrap(TranscriptUnit.build(done, compact: true).first) else {
            return XCTFail("one run once both are answered")
        }
        XCTAssertEqual(run.summary, "read_file 2")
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

    /// Off on the lazy-stack transcript, until closing an opened run cannot block it (42040).
    func testTheDefaultIsOffOnTheLazyStack() {
        XCTAssertFalse(CompactToolActivity.defaultOn)
    }
}
