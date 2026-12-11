import XCTest

@testable import PhoenixMobile

/// How a tool without its own renderer is named.
final class UnknownToolViewTests: XCTestCase {
    func testAnMCPToolIsNamedByItsServer() {
        let identity = ToolIdentity("github__create_issue")
        XCTAssertEqual(identity.mcp?.server, "github")
        XCTAssertEqual(identity.mcp?.tool, "create_issue")
        XCTAssertEqual(identity.badge, "MCP · github")
        XCTAssertEqual(ToolIdentity("linear__issues__search").mcp?.tool, "issues__search", "split at the first separator")
    }

    func testAnyOtherToolIsNotSpeciallyRendered() {
        for name in ["future_tool", "__leading", "trailing__", "plain"] {
            let identity = ToolIdentity(name)
            XCTAssertNil(identity.mcp, name)
            XCTAssertEqual(identity.badge, "not specially rendered", name)
        }
    }
}
