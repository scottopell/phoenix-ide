import XCTest

@testable import PhoenixMobile

/// The sub-agent renderers against messages a dev server sent: a spawn_agents call on
/// a real model, its result while the sub-agents ran and once they finished, and a
/// continue_subagent call and result.
final class SubAgentWireTests: XCTestCase {
    private struct Wire: Decodable {
        let spawn_call: Message
        let spawn_result_in_flight: Message
        let spawn_result_final: Message
        let continue_call: Message
        let continue_result: Message
        let invalid_spawn_result: Message
    }

    private func wire() throws -> Wire {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("Fixtures/subagents-wire.json")
        return try JSONDecoder().decode(Wire.self, from: Data(contentsOf: url))
    }

    private func toolUse(_ message: Message) throws -> JSONValue {
        try XCTUnwrap(message.content.arrayValue?.first { $0["type"]?.stringValue == "tool_use" })
    }

    private func isError(_ message: Message) -> Bool {
        message.content["is_error"]?.boolValue ?? false
    }

    func testTheCallsTasksAreRead() throws {
        let input = try toolUse(try wire().spawn_call)["input"]
        XCTAssertEqual(SubAgentTask.all(input)?.map(\.mode), ["explore", "explore"])
        XCTAssertEqual(SubAgentTask.all(input)?.first?.task, "List the files in the current directory and report their names")
    }

    func testBeforeTheSummaryEachTaskIsShownStarted() throws {
        let wire = try wire()
        let result = wire.spawn_result_in_flight
        let input = try toolUse(wire.spawn_call)["input"]
        guard case .started(let tasks) = SpawnAgentsResult(isError: isError(result), displayData: result.display_data, input: input)
        else { return XCTFail("not shown as started") }
        XCTAssertEqual(tasks.count, 2)
    }

    func testOnceTheyFinishTheirOutcomesAreShown() throws {
        let wire = try wire()
        let result = wire.spawn_result_final
        let input = try toolUse(wire.spawn_call)["input"]
        guard case .summary(let summary) = SpawnAgentsResult(isError: isError(result), displayData: result.display_data, input: input)
        else { return XCTFail("no summary") }
        XCTAssertEqual(summary.results.map(\.outcome), [
            .budgetExhausted(report: nil),
            .success("Files in the current directory:\n- a.txt\n- b.txt"),
        ])
        XCTAssertEqual(summary.results.map(\.child_id), [nil, nil], "a spawn's results name no child")
    }

    func testAContinuationsSummaryNamesItsChild() throws {
        let wire = try wire()
        let call = try toolUse(wire.continue_call)
        XCTAssertEqual(call["input"]?["additional_turns"]?.numberValue, 3)
        let summary = try XCTUnwrap(SubAgentSummary(wire.continue_result.display_data))
        XCTAssertEqual(summary.results.count, 1)
        XCTAssertEqual(summary.results.first?.child_id, "9a486081-3594-423e-a4d1-8bc33657a6b4")
        XCTAssertEqual(summary.results.first?.task, "Continue sub-agent")
        guard case .success = summary.results.first?.outcome else { return XCTFail("not a success") }
    }

    func testARejectedSpawnIsShownAsItIs() throws {
        let wire = try wire()
        let result = wire.invalid_spawn_result
        XCTAssertTrue(isError(result))
        let input = try toolUse(wire.spawn_call)["input"]
        XCTAssertEqual(SpawnAgentsResult(isError: isError(result), displayData: result.display_data, input: input), .asIs)
    }
}
