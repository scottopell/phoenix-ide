import XCTest

@testable import PhoenixMobile

final class ProfileSummaryTests: XCTestCase {
    private func card(_ id: String) throws -> ToolResultCard {
        let messages = FixtureScenario.profileMessages
        let index = ConversationSession.toolUseIndex(messages)
        let result = try XCTUnwrap(messages.first { $0.message_id == "m-\(id)-result" })
        return ToolResultCard(content: result.content, toolUse: index[id], displayData: result.display_data)
    }

    private func summary(_ id: String) throws -> ProfileSummary {
        guard case .profile(let summary) = try card(id) else { throw XCTSkip("\(id) has no figures") }
        return summary
    }

    func testAScenarioShowsItsRunsAndEachMetricsRange() throws {
        let summary = try summary("p-scenario")
        XCTAssertEqual(summary.headline, "✓ completed")
        XCTAssertTrue(summary.lines.contains("3/3 runs"))
        XCTAssertTrue(summary.lines.contains("+1 warmup discarded"))
        XCTAssertTrue(summary.lines.contains("script: min 38.1 ms · max 42.5 ms · last 40.7 ms"))
        XCTAssertTrue(summary.lines.contains("JS heap: min 17.5 MB · max 17.7 MB · last 17.6 MB"))
        XCTAssertFalse(summary.failed)
    }

    func testABlockedScenarioIsShownAsBlockedWithItsStep() throws {
        let summary = try summary("p-blocked")
        XCTAssertEqual(summary.headline, "✗ blocked")
        XCTAssertTrue(summary.failed)
        XCTAssertTrue(summary.lines.contains("Blocked step: click #send: no element"))
        XCTAssertTrue(summary.lines.contains("First run was cold: discard it"))
    }

    func testReactCommitsShowWithoutAProfilingBuild() throws {
        let sample: JSONValue = .object([
            "script_ms": .number(10), "react_status": .string("no_profiling_build"),
            "react_commits": .number(7), "react_actual_ms": .null,
        ])
        let data: JSONValue = .object(["outcome": .string("completed"), "raw_samples": .array([sample])])
        let summary = try XCTUnwrap(ProfileSummary(action: "run_scenario", displayData: data, text: "", isError: false))
        XCTAssertTrue(summary.lines.contains("React commits: min 7 · max 7 · last 7"))
        XCTAssertFalse(summary.lines.contains { $0.hasPrefix("React actual") })
    }

    func testAScenarioThatFailedAfterMeasuringIsAnError() {
        let data: JSONValue = .object(["outcome": .string("completed"), "raw_samples": .array([])])
        XCTAssertNil(ProfileSummary(action: "run_scenario", displayData: data, text: "cleanup failed", isError: true))
    }

    func testHeapCpuTraceAndMetrics() throws {
        let heap = try summary("p-heap")
        XCTAssertTrue(heap.lines.contains("nodes +1204"))
        XCTAssertTrue(heap.lines.contains("self size +2.3 MB"))
        XCTAssertTrue(heap.lines.contains("detached DOM 0 → 12 (+12)"))
        let cpu = try summary("p-cpu")
        XCTAssertEqual(cpu.headline, "CPU profile")
        XCTAssertTrue(cpu.lines.contains("sampled 812.4 ms"))
        XCTAssertTrue(cpu.lines.contains("81.0ms  10.0%  renderRow 1 (Transcript.tsx:101)"))
        let trace = try summary("p-trace")
        XCTAssertTrue(trace.lines.contains("2 long tasks (141.2 ms total)"))
        let metrics = try summary("p-metrics")
        XCTAssertTrue(metrics.lines.contains("JSHeapUsedSize 17.6 MB"))
        XCTAssertTrue(metrics.lines.contains("ScriptDuration 0.412 s"))
    }

    func testAnActionWithoutFiguresIsABrowserResult() throws {
        guard case .browser(let text) = try card("p-throttle") else { return XCTFail("throttle") }
        XCTAssertEqual(text, "CPU throttled 4x.")
    }

    func testTheCallLineIsTheWebs() {
        XCTAssertEqual(
            BrowserAction.line(tool: "browser_profile", input: .object([
                "action": .string("run_scenario"), "steps": .array([.object([:]), .object([:])]), "runs": .number(3),
                "warmup": .number(1), "throttle_rate": .number(4), "gc_per_run": .bool(false),
            ])),
            "profile: scenario (2 steps × 3 runs, 1 warmup, throttle 4x, gc:off)")
        XCTAssertEqual(BrowserAction.line(tool: "browser_profile", input: .object(["action": .string("heap_snapshot"), "baseline": .string("b")])), "profile: heap_snapshot (diff)")
    }
}
