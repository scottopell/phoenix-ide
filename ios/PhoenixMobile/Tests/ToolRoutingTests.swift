import XCTest

@testable import PhoenixMobile

/// Every tool the server installs reaches its renderer or a known family's card, so
/// none falls through to the card marked for tools this app does not know.
final class ToolRoutingTests: XCTestCase {
    /// The tools the server installs, read from its Rust sources: every string a tool's
    /// `fn name(&self)` can return, as a literal, a `match` arm or a constant.
    private func serverToolNames() throws -> Set<String> {
        let repo = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let crates = repo.appendingPathComponent("crates")
        let constant = try NSRegularExpression(pattern: #"const\s+([A-Z_]+)\s*:\s*&(?:'static\s+)?str\s*=\s*"([a-z_]+)""#)
        let name = try NSRegularExpression(pattern: #"fn name\(&self\) -> &(?:'static )?str \{"#)
        let literal = try NSRegularExpression(pattern: #""([a-z_]+)""#)
        let identifier = try NSRegularExpression(pattern: #"\b([A-Z][A-Z_]+)\b"#)
        var constants: [String: String] = [:]
        var bodies: [String] = []
        let files = try XCTUnwrap(FileManager.default.enumerator(at: crates, includingPropertiesForKeys: nil))
        for case let file as URL in files where file.pathExtension == "rs" && file.path.contains("/src/") {
            let text = try String(contentsOf: file, encoding: .utf8) as NSString
            for match in constant.matches(in: text as String, range: NSRange(location: 0, length: text.length)) {
                constants[text.substring(with: match.range(at: 1))] = text.substring(with: match.range(at: 2))
            }
            for match in name.matches(in: text as String, range: NSRange(location: 0, length: text.length)) {
                // The body, to its closing brace.
                var depth = 1, end = NSMaxRange(match.range)
                while depth > 0, end < text.length {
                    let unit = text.character(at: end)
                    if unit == 0x7B { depth += 1 } else if unit == 0x7D { depth -= 1 }
                    end += 1
                }
                bodies.append(text.substring(with: NSRange(location: NSMaxRange(match.range), length: end - NSMaxRange(match.range))))
            }
        }
        var names = Set<String>()
        for body in bodies {
            let range = NSRange(location: 0, length: (body as NSString).length)
            for match in literal.matches(in: body, range: range) { names.insert((body as NSString).substring(with: match.range(at: 1))) }
            for match in identifier.matches(in: body, range: range) {
                if let value = constants[(body as NSString).substring(with: match.range(at: 1))] { names.insert(value) }
            }
        }
        return names
    }

    /// The table is the server's tools, no more and no less: a tool the server adds, renames
    /// or drops fails this test until the table follows. An MCP tool's name is its server's
    /// and is not in the source; it is drawn as a tool this app does not know.
    func testTheTableIsTheServersTools() throws {
        let names = try serverToolNames()
        XCTAssertGreaterThan(names.count, 50, "the server's source was read")
        let listed = Set(ToolRenderer.table.map(\.key))
        XCTAssertEqual(names.subtracting(listed).sorted(), [], "tools the server installs without a line in ToolRenderer.table")
        XCTAssertEqual(listed.subtracting(names).sorted(), [], "lines in ToolRenderer.table for tools the server does not install")
        for tool in names {
            XCTAssertNotEqual(ToolRenderer(toolName: tool), .generic, "\(tool) is drawn as a tool this app does not know")
        }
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
