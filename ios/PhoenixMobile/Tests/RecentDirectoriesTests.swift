import XCTest
@testable import PhoenixMobile

/// Task 42006: New offers the working directories of the listed conversations.
final class RecentDirectoriesTests: XCTestCase {
    private func conversation(_ id: String, cwd: String?, updated: String) throws -> Conversation {
        var fields: [String: Any] = ["id": id, "updated_at": updated]
        if let cwd { fields["cwd"] = cwd }
        return try JSONDecoder().decode(Conversation.self, from: JSONSerialization.data(withJSONObject: fields))
    }

    /// Most recently updated first, each once, without blanks or the field's own.
    @MainActor
    func testRecentDirectoriesAreNewestFirstAndDistinct() throws {
        let list = try [
            conversation("a", cwd: "/srv/old", updated: "2025-01-01T00:00:00Z"),
            conversation("b", cwd: "/srv/new", updated: "2025-03-01T00:00:00Z"),
            conversation("c", cwd: "/srv/new", updated: "2025-02-01T00:00:00Z"),
            conversation("d", cwd: "  ", updated: "2025-04-01T00:00:00Z"),
            conversation("e", cwd: nil, updated: "2025-05-01T00:00:00Z"),
            conversation("f", cwd: "/srv/typed", updated: "2025-06-01T00:00:00Z"),
        ]
        XCTAssertEqual(NewConversationView.recentDirectories(list, excluding: "/srv/typed"), ["/srv/new", "/srv/old"])
        XCTAssertEqual(NewConversationView.recentDirectories(list, excluding: "", limit: 2), ["/srv/typed", "/srv/new"])
    }
}
