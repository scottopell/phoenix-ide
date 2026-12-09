import XCTest

@testable import PhoenixMobile

final class SubAgentActivityTests: XCTestCase {
    private static let retryJSON =
        #"{"attempt":2,"max_attempts":3,"reason":"server_error","retry_at":"2026-01-01T00:10:03Z"}"#

    private func activityJSON(
        _ agent: String, at stateUpdatedAt: String, retry: String = "null",
        state: String = "llm_requesting", tool: String = "null"
    ) -> String {
        #"{"agent_id":"\#(agent)","child_id":"child-\#(agent)","state":"\#(state)","tool":\#(tool),"state_updated_at":"\#(stateUpdatedAt)","retry":\#(retry)}"#
    }

    private func activity(
        _ agent: String, at stateUpdatedAt: String, retry: String = "null",
        state: String = "llm_requesting", tool: String = "null"
    ) throws -> SubAgentActivity {
        try JSONDecoder().decode(
            SubAgentActivity.self,
            from: Data(activityJSON(agent, at: stateUpdatedAt, retry: retry, state: state, tool: tool).utf8))
    }

    private func date(_ value: String) throws -> Date {
        try XCTUnwrap(ServerTimestamp.parse(value))
    }

    private func initFrame(activity: String?, pendingEvents: [String] = [], tip: Int64 = 5) -> SSEFrame {
        let field = activity.map { #","sub_agent_activity":\#($0)"# } ?? ""
        let json = #"""
        {"conversation":{"id":"c1","slug":"c1","state":{"type":"awaiting_sub_agents","pending":[],"completed_results":[]}},
         "messages":[],"agent_working":true,"presentation_mode":"working",
         "last_sequence_id":\#(tip),"pending_anchor_sequence_id":5,
         "pending_events":[\#(pendingEvents.joined(separator: ","))],"pending_truncated":false\#(field)}
        """#
        return SSEFrame(event: "init", data: json)
    }

    private func liveFrame(seq: Int64, _ activity: String) -> SSEFrame {
        SSEFrame(
            event: "sub_agent_activity",
            data: #"{"type":"sub_agent_activity","sequence_id":\#(seq),"activity":\#(activity)}"#)
    }

    @MainActor
    private func makeSession() -> ConversationSession {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-sub-agent-activity-tests-\(UUID().uuidString)")
        return ConversationSession(
            conversationId: "c1",
            api: PhoenixAPI(
                baseURL: URL(string: "https://phoenix.invalid")!,
                password: nil,
                allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
    }

    // MARK: - Decoding

    func testEventDecodesActivityWithRetry() throws {
        let frame = liveFrame(
            seq: 123,
            activityJSON("a1", at: "2026-01-01T00:09:00.250Z", retry: Self.retryJSON))
        guard case .subAgentActivity(let seq, let activity) = PhoenixEvent.decode(frame: frame)
        else { return XCTFail("expected a decoded sub_agent_activity event") }

        XCTAssertEqual(seq, 123)
        XCTAssertEqual(activity.agentId, "a1")
        XCTAssertEqual(activity.childId, "child-a1")
        XCTAssertEqual(activity.state, "llm_requesting")
        XCTAssertNil(activity.tool)
        XCTAssertEqual(activity.stateUpdatedAt, try date("2026-01-01T00:09:00.250Z"))
        XCTAssertEqual(
            activity.retry,
            SubAgentActivity.Retry(
                attempt: 2, maxAttempts: 3, reason: .serverError,
                retryAt: try date("2026-01-01T00:10:03Z")))
    }

    func testEventWithoutRetryAndReplayEntryDecode() throws {
        let entry = try JSONDecoder().decode(
            JSONValue.self,
            from: Data(liveFrame(seq: 7, activityJSON("a2", at: "2026-01-01T00:09:00Z")).data.utf8))
        guard case .subAgentActivity(let seq, let activity) = PhoenixEvent.decode(pendingEntry: entry)
        else { return XCTFail("expected a decoded replayed sub_agent_activity") }

        XCTAssertEqual(seq, 7)
        XCTAssertEqual(activity.agentId, "a2")
        XCTAssertNil(activity.retry)
    }

    func testEventDecodesTheRunningTool() throws {
        let decoded = try activity(
            "a1", at: "2026-01-01T00:09:00Z", state: "tool_executing", tool: #""bash""#)
        XCTAssertEqual(decoded.state, "tool_executing")
        XCTAssertEqual(decoded.tool, "bash")
    }

    func testActivityWithoutIdentityIsRejected() {
        XCTAssertThrowsError(try JSONDecoder().decode(
            SubAgentActivity.self,
            from: Data(#"{"agent_id":"a1","state":"idle","tool":null}"#.utf8)))
        XCTAssertNil(PhoenixEvent.decode(frame: SSEFrame(
            event: "sub_agent_activity",
            data: #"{"type":"sub_agent_activity","sequence_id":3,"activity":{}}"#)))
    }

    func testUnknownRetryReasonIsWordedGenerically() throws {
        let retry = #"{"attempt":1,"max_attempts":3,"reason":"brand_new","retry_at":"2026-01-01T00:10:03Z"}"#
        let decoded = try activity("a1", at: "2026-01-01T00:09:00Z", retry: retry)
        XCTAssertEqual(decoded.retry?.reason, .unrecognized("brand_new"))
        XCTAssertEqual(decoded.retry?.reason.text, "error")
    }

    func testInitDecodesActivitySnapshot() throws {
        let frame = initFrame(activity: "[\(activityJSON("a1", at: "2026-01-01T00:09:00Z")),{\"bad\":true}]")
        guard case .initSnapshot(let snapshot) = PhoenixEvent.decode(frame: frame)
        else { return XCTFail("expected a decoded init snapshot") }
        XCTAssertEqual(snapshot.subAgentActivity.map(\.agentId), ["a1"], "an unreadable entry is dropped")
    }

    func testInitFromAnOlderServerHasNoActivity() {
        guard case .initSnapshot(let snapshot) = PhoenixEvent.decode(frame: initFrame(activity: nil))
        else { return XCTFail("expected a decoded init snapshot") }
        XCTAssertTrue(snapshot.subAgentActivity.isEmpty)
    }

    func testReasonWordsMatchTheWeb() {
        XCTAssertEqual(SubAgentActivity.Reason(wire: "rate_limit").text, "rate limit")
        XCTAssertEqual(SubAgentActivity.Reason(wire: "server_error").text, "server error")
        XCTAssertEqual(SubAgentActivity.Reason(wire: "server_overloaded").text, "model overloaded")
        XCTAssertEqual(SubAgentActivity.Reason(wire: "network").text, "network error")
        XCTAssertEqual(SubAgentActivity.Reason(wire: "timed_out").text, "request timeout")
    }

    // MARK: - Session

    @MainActor
    func testInitReplacesReplayAndLiveEventsUpsertAndAgentDoneClears() throws {
        let session = makeSession()
        func receive(_ frame: SSEFrame) throws {
            session.receive(try XCTUnwrap(PhoenixEvent.decode(frame: frame)))
        }
        let older = #"{"type":"sub_agent_activity","sequence_id":6,"activity":\#(activityJSON("a1", at: "2026-01-01T00:08:00Z"))}"#
        let other = #"{"type":"sub_agent_activity","sequence_id":7,"activity":\#(activityJSON("a2", at: "2026-01-01T00:09:30Z"))}"#
        try receive(initFrame(
            activity: "[\(activityJSON("a1", at: "2026-01-01T00:09:00Z"))]",
            pendingEvents: [older, other],
            tip: 7))

        XCTAssertEqual(Set(session.subAgentActivity.keys), ["a1", "a2"])
        XCTAssertEqual(
            session.subAgentActivity["a1"]?.stateUpdatedAt, try date("2026-01-01T00:09:00Z"),
            "a replayed entry older than the snapshot does not replace it")

        try receive(liveFrame(
            seq: 8, activityJSON("a1", at: "2026-01-01T00:09:40Z", retry: Self.retryJSON)))
        XCTAssertEqual(session.subAgentActivity["a1"]?.retry?.attempt, 2)
        XCTAssertEqual(session.subAgentActivity.count, 2)

        try receive(liveFrame(seq: 8, activityJSON("a3", at: "2026-01-01T00:09:50Z")))
        XCTAssertNil(session.subAgentActivity["a3"], "an already applied sequence is ignored")

        try receive(initFrame(activity: nil, tip: 9))
        XCTAssertTrue(session.subAgentActivity.isEmpty, "init replaces, even with nothing")

        try receive(liveFrame(seq: 10, activityJSON("a1", at: "2026-01-01T00:10:00Z")))
        XCTAssertEqual(Set(session.subAgentActivity.keys), ["a1"])
        session.receive(.agentDone(seq: 11))
        XCTAssertTrue(session.subAgentActivity.isEmpty)
    }

    // MARK: - Status text

    func testBackoffCountsDownToRetry() throws {
        let now = try date("2026-01-01T00:10:00Z")
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:09:00Z", retry: Self.retryJSON), now: now),
            "retry 2/3 server error in 3s")
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:09:00Z", retry: Self.retryJSON),
                now: try date("2026-01-01T00:10:00.500Z")),
            "retry 2/3 server error in 3s", "a part second rounds up")
    }

    func testRetryInFlightCountsUpFromRetryTime() throws {
        let retry = #"{"attempt":2,"max_attempts":3,"reason":"server_error","retry_at":"2026-01-01T00:05:50Z"}"#
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:05:50Z", retry: retry),
                now: try date("2026-01-01T00:10:00Z")),
            "attempt 2/3 (server error) · 4m 10s")
    }

    func testOtherwiseTheChildStateLineAndTimeInIt() throws {
        let now = try date("2026-01-01T00:10:00Z")
        XCTAssertEqual(
            SubAgentStatusText.line(try activity("a1", at: "2026-01-01T00:09:18Z"), now: now),
            "Thinking… · 42s")
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:09:48Z", state: "tool_executing", tool: #""bash""#),
                now: now),
            "Running bash · 12s")
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:09:48Z", state: "tool_executing"), now: now),
            "Running tool · 12s")
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:09:48Z", state: "awaiting_sub_agents"), now: now),
            "Running sub-agents · 12s")
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:09:48Z", state: "brand_new_kind"), now: now),
            "Working… · 12s")
        XCTAssertEqual(
            SubAgentStatusText.line(try activity("a1", at: "not a time"), now: now),
            "Thinking…")
        XCTAssertEqual(
            SubAgentStatusText.line(
                try activity("a1", at: "2026-01-01T00:09:00Z", state: "error"),
                now: now),
            "Agent error · 1m")
    }

    func testElapsed() {
        XCTAssertEqual(SubAgentStatusText.elapsed(seconds: 0), "0s")
        XCTAssertEqual(SubAgentStatusText.elapsed(seconds: 42), "42s")
        XCTAssertEqual(SubAgentStatusText.elapsed(seconds: 60), "1m")
        XCTAssertEqual(SubAgentStatusText.elapsed(seconds: 250), "4m 10s")
        XCTAssertEqual(SubAgentStatusText.elapsed(seconds: 3600), "1h 00m")
        XCTAssertEqual(SubAgentStatusText.elapsed(seconds: 3720), "1h 02m")
        XCTAssertEqual(SubAgentStatusText.elapsed(seconds: 40_000), "11h 06m")
    }

    // MARK: - State detail

    func testAwaitingSubAgentsListsPendingChildrenWithActivityInOrder() throws {
        let payload = try JSONDecoder().decode(JSONValue.self, from: Data(#"""
        {"type":"awaiting_sub_agents","completed_results":[],
         "pending":[{"agent_id":"a2","task":"Fix login\nwith details","mode":"work"},
                    {"agent_id":"a1","task":"","mode":"explore"},
                    {"agent_id":"a3","task":"No activity yet","mode":"work"}]}
        """#.utf8))
        let a1 = try activity("a1", at: "2026-01-01T00:09:18Z")
        let a2 = try activity("a2", at: "2026-01-01T00:09:00Z", retry: Self.retryJSON)
        let gone = try activity("gone", at: "2026-01-01T00:09:00Z")
        let state = ConversationState.parse(payload)

        let detail = StateDetail.resolve(
            state: state, presentationMode: "working", agentWorking: true, payload: payload,
            subAgentActivity: ["a1": a1, "a2": a2, "gone": gone])

        let line = StateDetail.Line.subAgents(
            summary: "Sub-agents: 0 done, 3 running",
            children: [
                StateDetail.SubAgentLine(task: "Fix login", activity: a2),
                StateDetail.SubAgentLine(task: "", activity: a1),
            ])
        XCTAssertEqual(detail, .working(line, completed: nil))
        XCTAssertEqual(
            line.text(now: try date("2026-01-01T00:10:00Z")),
            "Sub-agents: 0 done, 3 running\nretry 2/3 server error in 3s — Fix login\nThinking… · 42s")

        XCTAssertEqual(
            StateDetail.resolve(
                state: state, presentationMode: "working", agentWorking: true, payload: payload),
            .working(.status("Sub-agents: 0 done, 3 running"), completed: nil),
            "without activity the counts stand alone")
    }
}
