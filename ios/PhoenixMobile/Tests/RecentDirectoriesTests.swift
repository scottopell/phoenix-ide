import XCTest
@testable import PhoenixMobile

/// Task 42006: New offers the server's recent working directories.
final class RecentDirectoriesTests: XCTestCase {
    /// In the server's order, each once, without blanks or the field's own, up to the limit.
    @MainActor
    func testRecentDirectoriesKeepTheServersOrderOnce() {
        let server = ["/srv/new", "/srv/typed", "  ", "/srv/new", "/srv/old", "/srv/third"]
        XCTAssertEqual(NewConversationView.recentDirectories(server, excluding: "/srv/typed"), ["/srv/new", "/srv/old", "/srv/third"])
        XCTAssertEqual(NewConversationView.recentDirectories(server, excluding: "", limit: 2), ["/srv/new", "/srv/typed"])
    }

    /// The server's answer, as `/api/recent-management-root-suggestions` sends it.
    func testTheServersSuggestionsDecode() throws {
        let json = #"{"suggestions":[{"path":"/a"},{"path":"/b"}]}"#
        XCTAssertEqual(try JSONDecoder().decode(RecentDirectorySuggestions.self, from: Data(json.utf8)).paths, ["/a", "/b"])
    }
}
