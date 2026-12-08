import XCTest

@testable import PhoenixMobile

/// The sub-agent renderers' data: a spawn's summary as the server writes it, and the
/// tasks of its call.
final class SubAgentViewTests: XCTestCase {
    private func result(_ outcome: JSONValue, task: String = "Look into it") -> JSONValue {
        .object(["agent_id": .string("run-1"), "child_id": .string("child-1"), "task": .string(task), "outcome": outcome])
    }

    private func summary(_ results: [JSONValue]) -> JSONValue {
        .object(["type": .string("subagent_summary"), "results": .array(results)])
    }

    func testEachOutcomeIsDecoded() throws {
        let decoded = try XCTUnwrap(SubAgentSummary(summary([
            result(.object(["type": .string("success"), "result": .string("Done.")])),
            result(.object(["type": .string("implicit_completion"), "result": .string("Ended.")])),
            result(.object(["type": .string("budget_exhausted"), "report": .string("Half way.")])),
            result(.object(["type": .string("budget_exhausted"), "report": .null])),
            result(.object(["type": .string("failure"), "error": .string("Boom"), "error_kind": .string("network")])),
            result(.object(["type": .string("timed_out")])),
        ])))
        XCTAssertEqual(decoded.results.map(\.outcome), [
            .success("Done."), .implicitCompletion("Ended."), .budgetExhausted(report: "Half way."),
            .budgetExhausted(report: nil), .failure(error: "Boom", kind: "network"), .timedOut,
        ])
        XCTAssertEqual(decoded.results[0].child_id, "child-1")
    }

    /// An outcome this app does not know is still shown, by its name.
    func testAnUnknownOutcomeIsKeptVisible() throws {
        let decoded = try XCTUnwrap(SubAgentSummary(summary([result(.object(["type": .string("cancelled_by_user")]))])))
        XCTAssertEqual(decoded.results.first?.outcome, .unknown("cancelled_by_user"))
        XCTAssertEqual(decoded.results.first?.outcome.label, "cancelled_by_user")
    }

    func testWhatIsNotASummaryIsNotDecoded() {
        XCTAssertNil(SubAgentSummary(nil))
        XCTAssertNil(SubAgentSummary(.object(["type": .string("read_file"), "results": .array([])])))
        XCTAssertNil(SubAgentSummary(.object(["type": .string("subagent_summary")])), "no results")
        XCTAssertNil(SubAgentSummary(summary([.object(["task": .string("t")])])), "a result without its outcome")
        XCTAssertEqual(SubAgentSummary(summary([]))?.results, [], "an empty summary, as written before any finishes")
    }

    func testTheDetailIsWhatTheSubAgentSaid() {
        XCTAssertEqual(SubAgentOutcome.budgetExhausted(report: nil).detail, "No progress report was submitted.")
        XCTAssertEqual(SubAgentOutcome.failure(error: "Boom", kind: nil).detail, "Boom")
        XCTAssertEqual(SubAgentOutcome.unknown("x").detail, "")
    }

    /// What a model sent is kept when the server rejects the call, so the turns may be
    /// anything; only a whole number above zero is shown.
    func testOnlyAWholeNumberOfTurnsIsShown() {
        func turns(_ value: JSONValue) -> Int? { ContinueSubagentUseCard.turns(.object(["additional_turns": value])) }
        XCTAssertEqual(turns(.number(3)), 3)
        XCTAssertNil(turns(.number(1e20)), "too large for Int")
        XCTAssertNil(turns(.number(2.5)))
        XCTAssertNil(turns(.number(0)))
        XCTAssertNil(turns(.number(-4)))
        XCTAssertNil(turns(.string("3")))
        XCTAssertNil(ContinueSubagentUseCard.turns(nil))
    }

    func testACallsTasksAreRead() {
        let input = JSONValue.object(["tasks": .array([
            .object(["task": .string("Review the diff"), "mode": .string("explore")]),
            .object(["task": .string("Fix the test"), "mode": .string("work"), "agent_type": .string("reviewer")]),
        ])])
        XCTAssertEqual(SubAgentTask.all(input), [
            SubAgentTask(task: "Review the diff", mode: "explore", agentType: nil),
            SubAgentTask(task: "Fix the test", mode: "work", agentType: "reviewer"),
        ])
        XCTAssertNil(SubAgentTask.all(.object(["tasks": .array([])])))
        XCTAssertNil(SubAgentTask.all(nil))
    }
}
