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

    func testADurationIsShort() {
        XCTAssertEqual(terminalDuration(420), "420 ms")
        XCTAssertEqual(terminalDuration(4_200), "4.2 s")
    }
}
