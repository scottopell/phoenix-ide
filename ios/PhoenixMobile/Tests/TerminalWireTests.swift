import XCTest

@testable import PhoenixMobile

/// The terminal renderers against messages a dev server sent for tmux and tmux_run
/// calls a real model made.
final class TerminalWireTests: XCTestCase {
    private struct Wire: Decodable {
        let tmux_new_session_result: Message
        let tmux_list_sessions_result: Message
        let tmux_unknown_command_result: Message
        let tmux_run_started_call: Message
        let tmux_run_started_result: Message
    }

    private func wire() throws -> Wire {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("Fixtures/terminal-wire.json")
        return try JSONDecoder().decode(Wire.self, from: Data(contentsOf: url))
    }

    private func result(_ message: Message, _ renderer: ToolRenderer) -> TerminalResult {
        TerminalResult(
            renderer: renderer,
            isError: message.content["is_error"]?.boolValue ?? false,
            displayData: message.display_data,
            text: message.content["content"]?.stringValue ?? "")
    }

    func testATmuxResultIsReadWithItsOutput() throws {
        let wire = try wire()
        guard case .tmux(let listed) = result(wire.tmux_list_sessions_result, .tmux) else { return XCTFail("not a tmux result") }
        XCTAssertEqual(listed.status, "ok")
        XCTAssertEqual(listed.exit_code, 0)
        XCTAssertTrue(listed.stdout.hasPrefix("main: 1 windows"))
        guard case .tmux(let created) = result(wire.tmux_new_session_result, .tmux) else { return XCTFail("not a tmux result") }
        XCTAssertEqual(terminalOutput(created.stdout), "", "no output")
    }

    /// The display data's duration is the one shown; the text's is measured apart.
    func testTheDisplayDataIsReadFirst() throws {
        let message = try wire().tmux_new_session_result
        guard case .tmux(let shown) = result(message, .tmux) else { return XCTFail("not a tmux result") }
        XCTAssertEqual(shown.duration_ms, message.display_data?["duration_ms"]?.numberValue.map { Int($0) })
    }

    func testAFailedTmuxCommandKeepsItsExitCodeAndError() throws {
        guard case .tmux(let failed) = result(try wire().tmux_unknown_command_result, .tmux) else { return XCTFail("not a tmux result") }
        XCTAssertEqual(failed.exit_code, 1)
        XCTAssertEqual(terminalOutput(failed.stderr), "unknown command: no-such-command")
    }

    /// A pane captured as soon as its command started is blank lines: nothing to show.
    func testAStartedRunsBlankPaneIsNoOutput() throws {
        let wire = try wire()
        guard case .tmuxRun(let run) = result(wire.tmux_run_started_result, .tmuxRun) else { return XCTFail("not a tmux_run result") }
        XCTAssertEqual(run.status, "started")
        XCTAssertEqual(run.command, "ls")
        XCTAssertEqual(run.window_name, "lister")
        XCTAssertFalse(run.captured_output.stdout.isEmpty)
        XCTAssertEqual(terminalOutput(run.captured_output.stdout), "")
        let input = try XCTUnwrap(wire.tmux_run_started_call.content.arrayValue?.first?["input"])
        XCTAssertEqual(input["cmd"]?.stringValue, "ls")
    }

    func testOneToolsResultIsNotReadAsTheOthers() throws {
        let wire = try wire()
        XCTAssertEqual(result(wire.tmux_run_started_result, .tmux), .asIs)
        XCTAssertEqual(result(wire.tmux_list_sessions_result, .tmuxRun), .asIs)
    }
}
