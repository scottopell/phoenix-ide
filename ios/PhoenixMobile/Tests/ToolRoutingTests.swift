import XCTest

@testable import PhoenixMobile

/// Every tool the server installs reaches its renderer or a known family's card, so
/// none falls through to the card marked for tools this app does not know.
final class ToolRoutingTests: XCTestCase {
    /// The catalog of task 04007: each tool the server installs, by family.
    private let catalog: [String] = [
        "bash", "think", "patch", "read_file",
        "tmux", "tmux_run", "terminal_last_command", "terminal_command_history",
        "search", "keyword_search", "tool_search",
        "read_image", "browser_take_screenshot",
        "browser_navigate", "browser_click", "browser_type", "browser_key_press", "browser_resize",
        "browser_wait_for_selector", "browser_eval", "browser_recent_console_logs",
        "browser_clear_console_logs", "browser_snapshot",
        "browser_profile",
        "spawn_agents", "continue_subagent", "submit_result", "submit_partial", "submit_error",
        "ask_user_question", "post_user_question", "list_user_questions", "withdraw_user_question",
        "answer_conversation_question",
        "present_svg",
        "propose_task", "skill",
        "create_conversation", "read_conversation", "continue_conversation", "close_conversation",
        "rename_conversation", "send_conversation_message", "search_conversations", "watch_conversation",
        "unwatch_conversation", "list_watched_conversations", "read_event_evidence", "resolve_reference",
        "read_authority", "previous_transcripts", "query_database", "work_scope_load", "prepare_goal",
        "read_goal", "reminders", "tracking", "read_automatic_continuation", "slack_gateway_reply",
    ]

    func testEveryCataloguedToolHasItsLine() {
        for name in catalog {
            XCTAssertNotEqual(ToolRenderer(toolName: name), .generic, "\(name) is drawn as a tool this app does not know")
        }
        XCTAssertEqual(Set(catalog).count, catalog.count, "each tool once")
    }

    /// The tools the server names in its source, as `fn name(&self) -> &str { "..." }`,
    /// are each in the table: a tool added there fails this test until it has its line.
    /// Names given by a constant or a match are in the catalog above.
    func testEveryToolTheServerNamesHasItsLine() throws {
        let repo = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let crates = repo.appendingPathComponent("crates")
        let pattern = try NSRegularExpression(pattern: #"fn name\(&self\) -> &(?:'static )?str \{\s*"([a-z_]+)""#)
        var names = Set<String>()
        let files = try XCTUnwrap(FileManager.default.enumerator(at: crates, includingPropertiesForKeys: nil))
        for case let file as URL in files where file.pathExtension == "rs" && file.path.contains("/src/") {
            let text = try String(contentsOf: file, encoding: .utf8)
            for match in pattern.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
                if let range = Range(match.range(at: 1), in: text) { names.insert(String(text[range])) }
            }
        }
        XCTAssertGreaterThan(names.count, 40, "the server's source was read")
        let listed = Set(ToolRenderer.table.map(\.key))
        XCTAssertEqual(names.subtracting(listed).sorted(), [], "tools the server names without a line in ToolRenderer.table")
    }

    func testAToolThisAppDoesNotKnowIsMarked() {
        XCTAssertEqual(ToolRenderer(toolName: "github__create_issue"), .generic)
        XCTAssertEqual(ToolRenderer(toolName: "a_tool_from_a_newer_server"), .generic)
    }

    func testOnlyAWholeResultThatIsTooLongIsCut() {
        let long = String(repeating: "a", count: GenericToolResultCard.shownCharacters + 5)
        let shown = GenericToolResultCard.shown(long)
        XCTAssertEqual(shown.text.count, GenericToolResultCard.shownCharacters)
        XCTAssertEqual(shown.total, long.count)
        XCTAssertNil(GenericToolResultCard.shown("short").total)
        XCTAssertNil(GenericToolResultCard.shown(String(repeating: "b", count: GenericToolResultCard.shownCharacters)).total)
    }
}
