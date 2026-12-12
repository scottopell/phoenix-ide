#if DEBUG
import SwiftUI

/// The search renderers' fixture: each kind of search, keyword_search and tool_search result.
extension FixtureScenario {
    static var searchScenario: FixtureScenario {
        FixtureScenario(
            id: .search,
            title: "Search",
            summary: "search, keyword_search and tool_search results: matches, none, notes, an error and a raw fallback.",
            screen: .init(
                title: "Search",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: searchMessages,
                toolIndex: searchToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Search fixture",
                bannerDetail: "Each search result as the server sends it.",
                accessibilityID: "fixture.footer.search"))
    }

    private static let searchCases: [(id: String, tool: String, input: JSONValue, text: String, error: Bool)] = {
        let matches = (1...6).map { "Sources/Store/DraftStore.swift:\(10 * $0): func replace\($0)(with drafts: [Draft])" }
            + (1...4).map { "Tests/DraftStoreTests.swift:\(20 + $0): XCTAssertEqual(store.replace\($0)(with: []), [])" }
        return [
            ("tool-search-many", "search",
             .object(["pattern": .string("func replace"), "path": .string("Sources"), "include": .string("*.swift")]),
             matches.joined(separator: "\n"), false),
            ("tool-search-capped", "search", .object(["pattern": .string("TODO")]),
             "README.md:3: TODO: document setup\n\n[Results limited to 1 matches. Use a more specific pattern or path to narrow results.]",
             false),
            ("tool-search-none", "search", .object(["pattern": .string("nightlySyncV2")]), "No matches found.", false),
            ("tool-search-error", "search", .object(["pattern": .string("(unclosed")]),
             "Invalid regex pattern: regex parse error: unclosed group", true),
            ("tool-keyword-files", "keyword_search",
             .object(["query": .string("Where are drafts replaced during sync?"),
                      "search_terms": .array([.string("replaceAll"), .string("DraftStore"), .string("sync"), .string("drafts")])]),
             "Sources/Store/DraftStore.swift: Defines replaceAll, which deletes every stored draft before writing the server's.\nSources/Sync/NightlySync.swift: Calls replaceAll with the drafts fetched each night.\n\n[note: 1 search term(s) skipped as too broad — narrow them to include their matches.]",
             false),
            ("tool-keyword-none", "keyword_search",
             .object(["query": .string("Where is the billing webhook?"), "search_terms": .array([.string("webhook")])]),
             "No matches found for the given search terms.", false),
            ("tool-keyword-raw", "keyword_search",
             .object(["query": .string("Who calls replaceAll?"), "search_terms": .array([.string("replaceAll")])]),
             "Sources/Sync/NightlySync.swift:44:  DraftStore.replaceAll(with: drafts)\nSources/Store/DraftStore.swift:88:static func replaceAll(with drafts: [Draft]) {\n--\nTests/DraftStoreTests.swift:12:func testReplaceAllWithAnEmptyStore() {",
             false),
            ("tool-tools-found", "tool_search", .object(["query": .string("github issues")]),
             #"{"tools":["github__create_issue","github__list_issues"]}"#, false),
            ("tool-tools-none", "tool_search", .object(["query": .string("calendar")]), #"{"tools":[]}"#, false),
        ]
    }()

    static var searchMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-search-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Nine searches:")])]
                    + searchCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string(item.tool), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in searchCases.enumerated() {
            var result: [String: JSONValue] = ["tool_use_id": .string(item.id), "content": .string(item.text)]
            if item.error { result["is_error"] = .bool(true) }
            messages.append(.init(
                message_id: "m-search-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(result),
                display_data: nil,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var searchToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: searchCases.map { ($0.id, ToolUseRef(name: $0.tool, input: $0.input)) })
    }
}
#endif
