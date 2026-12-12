import XCTest

@testable import PhoenixMobile

/// The search tools' results, read as the web reads them.
final class SearchResultTests: XCTestCase {
    private func card(_ tool: String, _ text: String, error: Bool = false) -> ToolResultCard {
        ToolResultCard(
            content: .object(["tool_use_id": .string("t"), "content": .string(text), "is_error": .bool(error)]),
            toolUse: ToolUseRef(name: tool, input: nil),
            displayData: nil)
    }

    func testSearchHitsAreGroupedByFileWithTheToolsNotes() throws {
        let text = "a/b.swift:3: let x = 1\na/b.swift:9:let y = 2\nc:d.rs:12: weird: path\n\n[Results limited to 3 matches. Use a more specific pattern or path to narrow results.]"
        let result = try XCTUnwrap(SearchResult(.search, text: text))
        guard case .matches(let groups, let notes) = result else { return XCTFail("matches") }
        XCTAssertEqual(groups.map(\.path), ["a/b.swift", "c:d.rs"])
        XCTAssertEqual(groups[0].hits.map(\.line), [3, 9])
        XCTAssertEqual(groups[0].hits.map(\.content), ["let x = 1", "let y = 2"])
        XCTAssertEqual(groups[1].hits.map(\.content), ["weird: path"])
        XCTAssertEqual(notes, ["Results limited to 3 matches. Use a more specific pattern or path to narrow results."])
        XCTAssertEqual(result.summary, "3 matches in 2 files")
    }

    func testABracketedPathIsAHitNotANote() throws {
        let text = "[draft].py:3: values = [1, 2]\n\n[Results limited to 1 matches. Use a more specific pattern or path to narrow results.]"
        guard case .matches(let groups, let notes) = try XCTUnwrap(SearchResult(.search, text: text)) else {
            return XCTFail("matches")
        }
        XCTAssertEqual(groups.map(\.path), ["[draft].py"])
        XCTAssertEqual(groups.first?.hits.map(\.content), ["values = [1, 2]"])
        XCTAssertEqual(notes.count, 1)
    }

    /// Many files: grouping is linear, and order and grouping are kept.
    func testManyFilesAreGroupedInOrder() throws {
        let text = (0..<40_000).map { "f\($0 % 20_000).swift:\($0): x" }.joined(separator: "\n")
        guard case .matches(let groups, _) = try XCTUnwrap(SearchResult(.search, text: text)) else { return XCTFail("matches") }
        XCTAssertEqual(groups.count, 20_000)
        XCTAssertEqual(groups.first?.path, "f0.swift")
        XCTAssertEqual(groups.first?.hits.map(\.line), [0, 20_000])
    }

    func testSearchWithoutMatches() throws {
        XCTAssertEqual(SearchResult(.search, text: "No matches found."), SearchResult.none(notes: []))
        XCTAssertEqual(
            SearchResult(.search, text: "\n\n[Walk truncated at 50000 entries. Narrow `path` or `include`.]"),
            SearchResult.none(notes: ["Walk truncated at 50000 entries. Narrow `path` or `include`."]))
        XCTAssertEqual(SearchResult.none(notes: []).summary, "no matches")
    }

    func testOutputNotShapedAsTheToolsIsShownAsItIs() {
        XCTAssertNil(SearchResult(.search, text: "something else entirely"))
        XCTAssertNil(SearchResult(.search, text: "path/only.swift:12"))
        XCTAssertNil(SearchResult(.search, text: ""))
        XCTAssertNil(SearchResult(.keywordSearch, text: "no colon here\nnor here"))
        XCTAssertNil(SearchResult(.toolSearch, text: "{\"tools\":[1]}"))
        XCTAssertNil(SearchResult(.toolSearch, text: "not json"))
        guard case .generic = card("search", "Invalid regex pattern: x", error: true) else { return XCTFail("error") }
        guard case .generic = card("search", "something else") else { return XCTFail("unshaped") }
        guard case .search = card("search", "No matches found.") else { return XCTFail("none") }
    }

    func testKeywordSearchFilesAndNotes() throws {
        // A line that starts with a space is not a file, as on the web.
        let text = "Sources/A.swift: Defines the store.\nSources/B.swift:   Calls it nightly.\n  indented: not a file\n\n[note: 1 search term(s) skipped as too broad — narrow them to include their matches.]"
        let result = try XCTUnwrap(SearchResult(.keywordSearch, text: text))
        guard case .files(let files, let notes) = result else { return XCTFail("files") }
        XCTAssertEqual(files.map(\.path), ["Sources/A.swift", "Sources/B.swift"])
        XCTAssertEqual(files.map(\.why), ["Defines the store.", "Calls it nightly."])
        XCTAssertEqual(notes, ["note: 1 search term(s) skipped as too broad — narrow them to include their matches."])
        XCTAssertEqual(result.summary, "2 relevant files")
    }

    func testKeywordSearchWithoutMatchesKeepsItsNotes() {
        XCTAssertEqual(
            SearchResult(.keywordSearch, text: "No matches found for the given search terms.\n\n[results truncated: search scope is large — use more specific search terms for complete results.]"),
            SearchResult.none(notes: ["results truncated: search scope is large — use more specific search terms for complete results."]))
        XCTAssertEqual(SearchResult(.keywordSearch, text: "No relevant files found for that."), SearchResult.none(notes: []))
    }

    func testShortRawKeywordOutputIsNotReadAsFiles() throws {
        let text = "a.swift-1-let x: Int = 1\na.swift:2:print(x)"
        guard case .raw(let raw, _) = try XCTUnwrap(SearchResult(.keywordSearch, text: text)) else { return XCTFail("raw") }
        XCTAssertEqual(raw, text)
        let bracketed = "[draft].py:3: values = [1, 2]"
        guard case .raw = try XCTUnwrap(SearchResult(.keywordSearch, text: bracketed)) else { return XCTFail("a hit, not a note") }
    }

    func testCRLFOutputIsOneRowPerLine() throws {
        let text = (1...12).map { "a.swift:\($0):let x\($0) = 1" }.joined(separator: "\r\n")
        let result = try XCTUnwrap(SearchResult(.keywordSearch, text: text))
        XCTAssertEqual(result.rows.filter { if case .heading = $0 { false } else { true } }.count, 12)
        XCTAssertFalse(result.rows.contains { if case .code(let line) = $0 { line.contains("\r") } else { false } })
    }

    func testALongLineIsCutWhereItIsDrawnButCopiedWhole() {
        let megabyte = String(repeating: "x", count: 1_000_000)
        XCTAssertEqual(SearchResultCard.shown(megabyte).count, SearchResultCard.shownCharacters + 1)
        XCTAssertTrue(SearchResultCard.shown(megabyte).hasSuffix("…"))
        XCTAssertEqual(SearchResultCard.shown("short"), "short")
        XCTAssertEqual(SearchResultCard.plain([.line(number: 1, text: megabyte)]).count, 1_000_003, "copied whole")
        XCTAssertLessThan(SearchResultCard.plain([.line(number: 1, text: megabyte)], cut: true).count, 400)
    }

    func testACardDrawsNoMoreThanItsTotal() {
        let rows = (1...100).map { SearchRow.line(number: $0, text: String(repeating: "y", count: 1_000)) }
        let kept = SearchResultCard.budgeted(rows)
        XCTAssertEqual(
            kept.count,
            SearchResultCard.cardCharacters / (SearchResultCard.rowOverhead + SearchResultCard.shownCharacters + 1))
        let empty = [SearchRow.heading("a")] + (1...100_000).map { SearchRow.line(number: $0, text: "") }
        XCTAssertLessThanOrEqual(
            SearchResultCard.budgeted(empty).count, SearchResultCard.cardCharacters / SearchResultCard.rowOverhead,
            "empty lines still cost their row")
        XCTAssertEqual(SearchResultCard.budgeted([.line(number: 1, text: "a")]).count, 1)
    }

    func testKeywordSearchRawRipgrepFallback() throws {
        let text = "a.swift:4:  call()\nb.swift-5-  context\n--\nc.swift:9:def\nd.swift: Some reason."
        guard case .raw(let raw, let notes) = try XCTUnwrap(SearchResult(.keywordSearch, text: text)) else {
            return XCTFail("raw")
        }
        XCTAssertEqual(raw, text)
        XCTAssertEqual(notes, [])
    }

    func testToolSearch() throws {
        XCTAssertEqual(
            SearchResult(.toolSearch, text: #"{"tools":["github__create_issue","github__list_issues"]}"#),
            SearchResult.tools(["github__create_issue", "github__list_issues"]))
        XCTAssertEqual(SearchResult(.toolSearch, text: #"{"tools":[]}"#), SearchResult.none(notes: []))
        XCTAssertEqual(SearchResult.tools(["a"]).summary, "1 tool")
    }

    func testACollapsedListDoesNotEndOnAHeading() {
        let rows: [SearchRow] = [.heading("a")] + (1...6).map { .line(number: $0, text: "") } + [.heading("b"), .line(number: 1, text: "")]
        XCTAssertEqual(SearchResultCard.collapsed(rows), Array(rows.prefix(7)))
        XCTAssertEqual(SearchResultCard.collapsed(Array(rows.prefix(8))), Array(rows.prefix(8)))
    }

    func testACallShowsWhatItAskedFor() {
        XCTAssertEqual(
            SearchTool.query(.search, input: .object(["pattern": .string("fn x"), "path": .string("src"), "include": .string("*.rs")])),
            "\"fn x\" in src (*.rs)")
        XCTAssertEqual(
            SearchTool.query(.keywordSearch, input: .object([
                "query": .string("where"), "search_terms": .array(["a", "b", "c", "d"].map(JSONValue.string)),
            ])),
            "\"where\" [a, b, c...]")
        XCTAssertEqual(SearchTool.query(.toolSearch, input: .object(["query": .string("issues")])), "\"issues\"")
    }
}
