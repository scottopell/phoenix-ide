import XCTest

@testable import PhoenixMobile

/// Every tool the server installs reaches its renderer or a known family's card, so
/// none falls through to the card marked for tools this app does not know.
final class ToolRoutingTests: XCTestCase {
    /// The tools the server installs, read from its Rust sources: every string a tool's
    /// `fn name(&self)` can return, as a literal, a `match` arm or a constant. A constant is
    /// the one its file defines or imports with `use`: crates define constants of the same
    /// name, so it is never looked up by name alone unless only one crate defines it.
    /// `scripts/ios_tool_table.py` applies the same rules in the dev.py lane, which a server
    /// change runs; change both together.
    private func serverToolNames() throws -> Set<String> {
        let repo = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let crates = repo.appendingPathComponent("crates")
        let constant = try NSRegularExpression(pattern: #"const\s+([A-Z_]+)\s*:\s*&(?:'static\s+)?str\s*=\s*"([a-z_]+)""#)
        let name = try NSRegularExpression(pattern: #"fn name\(&self\) -> &(?:'static )?str \{"#)
        let literal = try NSRegularExpression(pattern: #""([a-z_]+)""#)
        let identifier = try NSRegularExpression(pattern: #"\b([A-Z][A-Z_]+)\b"#)
        let imports = try NSRegularExpression(pattern: #"use\s+([a-z_][a-z_0-9:]*)::(?:\{([^}]*)\}|([A-Z_]+))"#)
        func matches(_ pattern: NSRegularExpression, _ text: NSString) -> [NSTextCheckingResult] {
            pattern.matches(in: text as String, range: NSRange(location: 0, length: text.length))
        }
        var texts: [String: NSString] = [:]
        let files = try XCTUnwrap(FileManager.default.enumerator(at: crates, includingPropertiesForKeys: nil))
        for case let file as URL in files where file.pathExtension == "rs" && file.path.contains("/src/") {
            texts[file.standardizedFileURL.path] = try String(contentsOf: file, encoding: .utf8) as NSString
        }
        var constants: [String: [String: String]] = [:]
        for (path, text) in texts {
            for match in matches(constant, text) {
                constants[path, default: [:]][text.substring(with: match.range(at: 1))] = text.substring(with: match.range(at: 2))
            }
        }
        /// The file a module path names, as `phoenix_core::domain::tool_discovery`.
        func file(_ module: String, from path: String) -> String? {
            var parts = module.split(separator: ":").filter { !$0.isEmpty }.map(String.init)
            guard let first = parts.first else { return nil }
            let source: String
            if first == "crate" {
                guard let range = path.range(of: "/src/") else { return nil }
                source = String(path[..<range.upperBound])
            } else if first.hasPrefix("phoenix_") {
                source = crates.appendingPathComponent(first.replacingOccurrences(of: "_", with: "-")).path + "/src/"
            } else {
                return nil
            }
            parts.removeFirst()
            return parts.isEmpty ? source + "lib.rs" : source + parts.joined(separator: "/") + ".rs"
        }
        func resolve(_ id: String, in path: String) -> String? {
            if let own = constants[path]?[id] { return own }
            let text = texts[path] ?? ""
            for match in matches(imports, text) {
                let module = text.substring(with: match.range(at: 1))
                let listed = match.range(at: 2).location != NSNotFound ? text.substring(with: match.range(at: 2)) : text.substring(with: match.range(at: 3))
                let names = listed.split(whereSeparator: { ", \n".contains($0) }).map(String.init)
                if names.contains(id), let source = file(module, from: path), let value = constants[source]?[id] { return value }
            }
            let everywhere = Set(constants.values.compactMap { $0[id] })
            if everywhere.count > 1 { XCTFail("\(id) in \(path) is defined more than once, and its import was not found") }
            return everywhere.count == 1 ? everywhere.first : nil
        }
        var names = Set<String>()
        for (path, text) in texts {
            for match in matches(name, text) {
                // The body, to its closing brace.
                var depth = 1, end = NSMaxRange(match.range)
                while depth > 0, end < text.length {
                    let unit = text.character(at: end)
                    if unit == 0x7B { depth += 1 } else if unit == 0x7D { depth -= 1 }
                    end += 1
                }
                let body = text.substring(with: NSRange(location: NSMaxRange(match.range), length: end - NSMaxRange(match.range))) as NSString
                for found in matches(literal, body) { names.insert(body.substring(with: found.range(at: 1))) }
                for found in matches(identifier, body) {
                    if let value = resolve(body.substring(with: found.range(at: 1)), in: path) { names.insert(value) }
                }
            }
        }
        return names
    }

    func testAConstantIsTheOneItsFileImports() throws {
        XCTAssertTrue(try serverToolNames().contains("tool_search"))
        XCTAssertFalse(try serverToolNames().contains("tool_search_tool_regex"), "another crate's constant of the same name")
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
