import XCTest

@testable import PhoenixMobile

/// The terminal family's payloads, as the tools write them.
final class TerminalViewTests: XCTestCase {
    private let tmuxJSON = #"{"status":"ok","exit_code":0,"duration_ms":42,"stdout":"0: main* (1 panes)","stderr":"","truncated":false}"#

    private func json(_ text: String) -> JSONValue {
        try! JSONDecoder().decode(JSONValue.self, from: Data(text.utf8))
    }

    func testATmuxResultIsReadFromItsDisplayDataOrItsText() {
        let expected = TmuxResult(status: "ok", exit_code: 0, duration_ms: 42, stdout: "0: main* (1 panes)", stderr: "", truncated: false)
        XCTAssertEqual(TmuxResult.decode(displayData: json(tmuxJSON), text: ""), expected)
        XCTAssertEqual(TmuxResult.decode(displayData: nil, text: tmuxJSON), expected)
        XCTAssertEqual(
            TmuxResult.decode(displayData: json(#"{"status":"timed_out","exit_code":null,"duration_ms":5000,"stdout":"","stderr":"","truncated":false}"#), text: "")?.exit_code,
            nil)
        XCTAssertNil(TmuxResult.decode(displayData: nil, text: "plain text"))
    }

    func testATmuxRunResultIsRead() {
        let text = #"{"status":"ready","window_name":"dev","window_id":"@3","cwd":"/repo","command":"./dev.py up","exit_code":null,"captured_output":{"stdout":"listening on 8042","stderr":"","truncated":true}}"#
        let result = TmuxRunResult.decode(displayData: json(text), text: text)
        XCTAssertEqual(result?.status, "ready")
        XCTAssertEqual(result?.window_id, "@3")
        XCTAssertEqual(result?.captured_output.truncated, true)
        XCTAssertNil(TmuxRunResult.decode(displayData: json(tmuxJSON), text: tmuxJSON), "a tmux result is not a tmux_run one")
    }

    func testAnErrorEnvelopeIsRead() {
        let text = #"{"error":"tmux_server_unavailable","message":"no server running"}"#
        XCTAssertEqual(TerminalError.decode(displayData: json(text), text: text), TerminalError(error: "tmux_server_unavailable", message: "no server running"))
        XCTAssertNil(TerminalError.decode(displayData: json(tmuxJSON), text: tmuxJSON))
    }

    func testTerminalCommandsAreOneOrMany() {
        let one = #"{"command":"ls","output":"a\nb","exit_code":0,"duration_ms":12,"started_at":1700000000}"#
        XCTAssertEqual(TerminalCommandRecord.all(one)?.map(\.command), ["ls"])
        let many = "[\(one),{\"command\":\"false\",\"output\":\"\",\"exit_code\":1,\"duration_ms\":3,\"started_at\":1700000001}]"
        XCTAssertEqual(TerminalCommandRecord.all(many)?.map(\.exit_code), [0, 1])
        XCTAssertNil(TerminalCommandRecord.all("no terminal is open for this work scope"))
        XCTAssertNil(TerminalCommandRecord.all("[]"))
    }

    func testTheTerminalsCommandsAreShownAndItsErrorsAsTheyAre() {
        let one = #"{"command":"ls","output":"a","exit_code":0,"duration_ms":12,"started_at":1700000000}"#
        guard case .commands(let records) = TerminalResult(renderer: .terminalCommands, isError: false, displayData: nil, text: one)
        else { return XCTFail("not commands") }
        XCTAssertEqual(records.map(\.command), ["ls"])
        XCTAssertEqual(
            TerminalResult(renderer: .terminalCommands, isError: true, displayData: nil, text: "no terminal is open for this work scope"),
            .asIs)
    }

    /// An error envelope is shown as one whether or not the result is marked an error.
    func testATmuxErrorEnvelopeIsShownAsAnError() {
        let text = #"{"error":"tmux_server_unavailable","message":"no server running"}"#
        for isError in [true, false] {
            XCTAssertEqual(
                TerminalResult(renderer: .tmux, isError: isError, displayData: json(text), text: text),
                .error(TerminalError(error: "tmux_server_unavailable", message: "no server running")))
        }
        XCTAssertEqual(TerminalResult(renderer: .tmux, isError: false, displayData: nil, text: "plain"), .asIs)
    }

    func testTrailingBlankLinesAreNotOutput() {
        XCTAssertEqual(terminalOutput("a\nb\n\n\n  \n"), "a\nb")
        XCTAssertEqual(terminalOutput("\n\n\n"), "")
        XCTAssertEqual(terminalOutput("  indented"), "  indented", "leading space is kept")
    }

    /// A run that is ready, or not ready in time, can have exited too: its code is shown.
    func testARunsExitCodeIsShownWithItsStage() {
        func run(_ status: String, _ exit: Int?) -> TmuxRunResult {
            TmuxRunResult(status: status, window_name: "w", window_id: "@1", cwd: "/repo", command: "x", exit_code: exit,
                          captured_output: .init(stdout: "", stderr: "", truncated: false))
        }
        XCTAssertEqual(run("ready", 7).outcomeLabel, "ready · exited 7")
        XCTAssertTrue(run("ready", 7).outcomeFailed)
        XCTAssertEqual(run("ready", nil).outcomeLabel, "ready")
        XCTAssertFalse(run("ready", nil).outcomeFailed)
        XCTAssertEqual(run("readiness_timed_out", 0).outcomeLabel, "not ready in time · exited 0")
        XCTAssertFalse(run("readiness_timed_out", 0).outcomeFailed)
        XCTAssertEqual(run("exited", 101).outcomeLabel, "exited 101")
        XCTAssertTrue(run("start_failed", nil).outcomeFailed)
        XCTAssertEqual(run("started", nil).outcomeLabel, "started")
    }

    /// ok means the wait ended: no exit code is not exit code 0.
    func testAMissingExitCodeIsNotASuccess() {
        let tmux = TmuxResult(status: "ok", exit_code: nil, duration_ms: 5, stdout: "", stderr: "", truncated: false)
        XCTAssertEqual(tmux.outcomeLabel, "ended without an exit code")
        XCTAssertEqual(TmuxResult(status: "ok", exit_code: 0, duration_ms: 5, stdout: "", stderr: "", truncated: false).outcomeLabel, "exited 0")
        let run = TmuxRunResult(status: "exited", window_name: "w", window_id: "@1", cwd: "/repo", command: "x", exit_code: nil,
                                captured_output: .init(stdout: "", stderr: "", truncated: false))
        XCTAssertEqual(run.outcomeLabel, "ended without an exit code")
    }

    /// CRLF output is as many lines as LF output: Swift keeps "\r\n" as one character.
    func testCRLFOutputIsCountedInLines() {
        let crlf = (1...30).map { "line \($0)" }.joined(separator: "\r\n")
        XCTAssertEqual(TerminalOutputBlock.lines(crlf).count, 30)
        XCTAssertEqual(TerminalOutputBlock.lines("a\n\nb").count, 3, "blank lines are kept")
    }

    func testACommandsStartIsSecondsSince1970() {
        let record = TerminalCommandRecord(command: "ls", output: "", exit_code: 0, duration_ms: 1, started_at: 1_796_775_591)
        XCTAssertEqual(record.startedAt.timeIntervalSince1970, 1_796_775_591)
    }

    func testADurationIsShort() {
        XCTAssertEqual(terminalDuration(420), "420 ms")
        XCTAssertEqual(terminalDuration(4_200), "4.2 s")
    }
}
