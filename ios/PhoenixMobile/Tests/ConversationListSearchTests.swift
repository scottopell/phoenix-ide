import XCTest
@testable import PhoenixMobile

/// Task 42006: the list shows its active or its archived conversations, narrowed by a
/// search of their titles and slugs.
final class ConversationListSearchTests: XCTestCase {
    private func row(_ id: String, title: String, slug: String, archived: Bool) throws -> Conversation {
        try JSONDecoder().decode(Conversation.self, from: JSONSerialization.data(withJSONObject: [
            "id": id, "title": title, "slug": slug, "archived": archived,
        ]))
    }

    @MainActor
    func testScopeAndSearch() throws {
        let rows = try [
            row("a", title: "Fix login flow", slug: "fix-login", archived: false),
            row("b", title: "Release notes", slug: "release-notes", archived: true),
            row("c", title: "Login page copy", slug: "copy-pass", archived: true),
            row("d", title: "Ember", slug: "ember", archived: false),
        ]
        func shown(_ scope: ConversationListView.ListScope, _ query: String) -> [String] {
            ConversationListView.shownRows(rows, coordinatorConversationId: "d", scope: scope, query: query).map(\.id)
        }
        XCTAssertEqual(shown(.active, ""), ["a"], "open rows, without the coordinator")
        XCTAssertEqual(shown(.archived, ""), ["b", "c"], "closed rows, in the list's order")
        XCTAssertEqual(shown(.archived, "login"), ["c"], "by title, ignoring case")
        XCTAssertEqual(shown(.active, "FIX-LOG"), ["a"], "by slug")
        XCTAssertEqual(shown(.archived, "page login"), ["c"], "every word, in any order")
        XCTAssertEqual(shown(.archived, "login notes"), [], "a row must hold every word")
        XCTAssertEqual(shown(.active, "  "), ["a"], "blank is no query")
    }
}
