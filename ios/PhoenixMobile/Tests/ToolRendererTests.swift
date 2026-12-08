import XCTest
@testable import PhoenixMobile

final class ToolRendererTests: XCTestCase {
    func testTheTableIsSortedByNameWithEachToolOnce() {
        let names = ToolRenderer.table.map(\.key)
        XCTAssertEqual(names, names.sorted())
        XCTAssertEqual(Set(names).count, names.count, "each tool has one line")
    }

    func testEachToolReachesItsRenderer() {
        XCTAssertEqual(ToolRenderer(toolName: "bash"), .bash)
        XCTAssertEqual(ToolRenderer(toolName: "browser_take_screenshot"), .images)
        XCTAssertEqual(ToolRenderer(toolName: "patch"), .patch)
        XCTAssertEqual(ToolRenderer(toolName: "read_file"), .readFile)
        XCTAssertEqual(ToolRenderer(toolName: "read_image"), .images)
        XCTAssertEqual(ToolRenderer(toolName: "think"), .think)
        XCTAssertEqual(ToolRenderer(toolName: "github__create_issue"), .generic)
        XCTAssertEqual(ToolRenderer(toolName: nil), .generic)
    }
}
