import XCTest

@testable import PhoenixMobile

/// The `read_file` result renderer's data: the decoded display data and the lines read.
final class ReadFileViewTests: XCTestCase {
    private func display(_ overrides: [String: JSONValue] = [:]) -> JSONValue {
        var object: [String: JSONValue] = [
            "type": .string("read_file"), "path": .string("a.swift"),
            "requested_offset": .number(1), "requested_limit": .number(40),
            "returned_start_line": .number(1), "returned_end_line": .number(3),
            "returned_line_count": .number(3), "total_line_count": .number(10),
            "remaining_line_count": .number(7), "viewer_available": .bool(false),
        ]
        for (key, value) in overrides { object[key] = value }
        return .object(object)
    }

    func testDisplayDataIsDecodedOnlyWhenItIsAReadFiles() {
        XCTAssertEqual(ReadFileDisplay(display())?.path, "a.swift")
        XCTAssertNotNil(ReadFileDisplay(display(["returned_start_line": .null, "returned_end_line": .null])), "an empty range")
        XCTAssertNil(ReadFileDisplay(nil))
        XCTAssertNil(ReadFileDisplay(display(["type": .string("image")])), "another tool's")
        XCTAssertNil(ReadFileDisplay(display(["total_line_count": .number(-1)])), "a count below zero")
        XCTAssertNil(ReadFileDisplay(display(["returned_start_line": .number(0)])), "line 0")
        XCTAssertNil(ReadFileDisplay(display(["viewer_available": .string("yes")])), "a wrong type")
        XCTAssertNil(ReadFileDisplay(.object(["type": .string("read_file"), "path": .string("a")])), "missing counts")
    }

    func testTheTextIsNumberedLinesAndNotes() {
        let text = ReadFileText("1\timport Foundation\n2\t\n3\t\tlet x = 1\n\n[7 more lines not shown (total: 10 lines)]")
        XCTAssertEqual(text.lines.map(\.number), [1, 2, 3])
        XCTAssertEqual(text.lines.map(\.text), ["import Foundation", "", "\tlet x = 1"], "a tab inside a line is kept")
        XCTAssertEqual(text.notes, ["[7 more lines not shown (total: 10 lines)]"])
        XCTAssertEqual(ReadFileText("(empty file)"), ReadFileText(""), "the empty marker is not a note")
        XCTAssertEqual(text.contents, "import Foundation\n\n\tlet x = 1", "what Copy copies: the lines, without numbers")
    }

    func testALongReadIsBounded() {
        let body = (1...(ReadFileText.lineBound + 10)).map { "\($0)\tx" }.joined(separator: "\n")
        XCTAssertEqual(ReadFileText(body).lines.count, ReadFileText.lineBound)
        XCTAssertEqual(ReadFileText(body).omitted, 10, "and what is left out is counted, to be said")
        XCTAssertEqual(ReadFileText("1\ta").omitted, 0)
    }
}
