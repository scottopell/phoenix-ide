#if DEBUG
import SwiftUI

/// The terminal renderers' fixture: tmux and tmux_run results of each kind, an error
/// envelope, the in-app terminal's commands, and results that are shown as they are.
extension FixtureScenario {
    static var terminalScenario: FixtureScenario {
        FixtureScenario(
            id: .terminal,
            title: "Terminal",
            summary: "tmux, tmux_run and the in-app terminal's commands: each outcome, an error, and unreadable results.",
            screen: .init(
                title: "Terminal",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: terminalMessages,
                toolIndex: terminalToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Terminal fixture",
                bannerDetail: "Each terminal call and result as the server sends it.",
                accessibilityID: "fixture.footer.terminal"))
    }

    /// As the server writes them: tmux and tmux_run put one JSON object in the display
    /// data and another, measured apart, in the text.
    private static let terminalCases: [(id: String, tool: String, input: JSONValue, text: String, display: JSONValue?, error: Bool)] = {
        func object(_ text: String) -> JSONValue? { try? JSONDecoder().decode(JSONValue.self, from: Data(text.utf8)) }
        func tmux(_ status: String, _ exit: Int?, _ ms: Int, _ out: String, _ err: String = "", truncated: Bool = false) -> String {
            let exitText = exit.map(String.init) ?? "null"
            return #"{"status":"\#(status)","exit_code":\#(exitText),"duration_ms":\#(ms),"stdout":\#(quoted(out)),"stderr":\#(quoted(err)),"truncated":\#(truncated)}"#
        }
        func run(_ status: String, _ name: String, _ id: String, _ command: String, _ exit: Int?, _ out: String, _ err: String = "") -> String {
            let exitText = exit.map(String.init) ?? "null"
            return #"{"status":"\#(status)","window_name":"\#(name)","window_id":"\#(id)","cwd":"/repo","command":\#(quoted(command)),"exit_code":\#(exitText),"captured_output":{"stdout":\#(quoted(out)),"stderr":\#(quoted(err)),"truncated":false}}"#
        }
        let sessions = "main: 1 windows (created Tue Dec  8 17:21:47 2026)\nprobe: 1 windows (created Tue Dec  8 17:21:47 2026)\n"
        let serverLog = (1...30).map { "[server] request \($0) served in \($0 * 3) ms" }.joined(separator: "\n")
        let blank = String(repeating: "\n", count: 24)
        let one = #"{"command":"cargo test -p phoenix-tools","output":"test result: ok. 412 passed; 0 failed","exit_code":0,"duration_ms":48210,"started_at":1796775591}"#
        let history = #"[{"command":"cd ios/PhoenixMobile && xcodebuild test -scheme PhoenixMobile -destination 'platform=iOS Simulator,name=iPhone 17 Pro' -only-testing:PhoenixMobileTests/TerminalViewTests -resultBundlePath /tmp/terminal.xcresult","output":"** TEST SUCCEEDED **","exit_code":0,"duration_ms":61200,"started_at":1796775480},{"command":"git status --short","output":" M src/lib.rs","exit_code":0,"duration_ms":31,"started_at":1796775500},{"command":"cargo build","output":"error[E0425]: cannot find value `x` in this scope","exit_code":101,"duration_ms":9120,"started_at":1796775520}]"#
        let listed = tmux("ok", 0, 6, sessions)
        let failed = tmux("ok", 1, 5, "", "unknown command: no-such-command\n")
        let timedOut = tmux("timed_out", nil, 30000, "", "")
        let signalled = tmux("ok", nil, 12, "", "")
        let unavailable = #"{"error":"tmux_server_unavailable","message":"no tmux server is running for this conversation"}"#
        let ready = run("ready", "dev", "@3", "./dev.py up", nil, serverLog)
        let started = run("started", "lister", "@2", "ls", nil, blank)
        let exited = run("exited", "check", "@4", "cargo check", 101, "", "error: could not compile `phoenix-tools`")
        return [
            ("tool-tmux-list", "tmux", .object(["args": .array([.string("list-sessions")]), "wait_seconds": .number(30)]),
             listed, object(tmux("ok", 0, 18, sessions)), false),
            ("tool-tmux-failed", "tmux", .object(["args": .array([.string("no-such-command")])]),
             failed, object(failed), false),
            ("tool-tmux-timeout", "tmux", .object(["args": .array([.string("wait-for"), .string("build")]), "wait_seconds": .number(30)]),
             timedOut, object(timedOut), false),
            ("tool-tmux-send", "tmux", .object(["args": .array([
                .string("send-keys"), .string("-t"), .string("dev"),
                .string("cd ios/PhoenixMobile && xcodebuild test -scheme PhoenixMobile -destination 'platform=iOS Simulator,name=iPhone 17 Pro' -only-testing:PhoenixMobileTests/TerminalViewTests"),
                .string("Enter"),
            ])]), signalled, object(signalled), false),
            ("tool-tmux-error", "tmux", .object(["args": .array([.string("list-windows")])]),
             unavailable, object(unavailable), true),
            ("tool-run-ready", "tmux_run", .object(["cmd": .string("./dev.py up"), "name": .string("dev"), "readiness": .object(["mode": .string("text"), "text": .string("listening")])]),
             ready, object(ready), false),
            ("tool-run-started", "tmux_run", .object(["cmd": .string("ls"), "name": .string("lister"), "keep_open_on_exit": .bool(true)]),
             started, object(started), false),
            ("tool-run-exited", "tmux_run", .object(["cmd": .string("cargo check"), "name": .string("check")]),
             exited, object(exited), false),
            ("tool-terminal-last", "terminal_last_command", .object([:]), one, nil, false),
            ("tool-terminal-history", "terminal_command_history", .object(["limit": .number(2)]), history, nil, false),
            ("tool-terminal-closed", "terminal_last_command", .object([:]), "no terminal is open for this work scope", nil, true),
            ("tool-tmux-unreadable", "tmux", .object(["args": .array([.string("info")])]), "tmux: server exited unexpectedly", nil, false),
        ]
    }()

    private static func quoted(_ text: String) -> String {
        String(decoding: (try? JSONEncoder().encode(text)) ?? Data("\"\"".utf8), as: UTF8.self)
    }

    static var terminalMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-terminal-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Terminal:")])]
                    + terminalCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string(item.tool), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in terminalCases.enumerated() {
            let result: [String: JSONValue] = ["tool_use_id": .string(item.id), "content": .string(item.text), "is_error": .bool(item.error)]
            messages.append(.init(
                message_id: "m-terminal-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(result),
                display_data: item.display,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var terminalToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: terminalCases.map { ($0.id, ToolUseRef(name: $0.tool, input: $0.input)) })
    }
}
#endif
