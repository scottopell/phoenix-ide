import XCTest

@testable import PhoenixMobile

/// The `patch` result renderer's data: what is decoded from `display_data`, and the
/// lines of the diff that are drawn.
final class PatchViewTests: XCTestCase {
    private let small = """
        --- a/Sources/App.swift
        +++ b/Sources/App.swift
        @@ -10,4 +10,4 @@ struct App {
             let name: String
        -    var count = 0
        +    var count = 1
             var total = 0
        \\ No newline at end of file
        """

    func testTheDiffIsItsHunksWithoutTheFileHeaders() {
        let diff = PatchDiff(small)
        XCTAssertEqual(diff.lines.map(\.kind), [.hunk, .context, .removed, .added, .context, .note])
        XCTAssertEqual(diff.added, 1)
        XCTAssertEqual(diff.removed, 1)
        XCTAssertFalse(diff.isNewFile)
        XCTAssertEqual(diff.omitted, 0)
        XCTAssertFalse(diff.lines.contains { $0.text.hasPrefix("---") || $0.text.hasPrefix("+++") })
    }

    func testANewFileIsOneHunkFromNothing() {
        let diff = PatchDiff("--- a/N.md\n+++ b/N.md\n@@ -0,0 +1,2 @@\n+# N\n+line\n")
        XCTAssertTrue(diff.isNewFile)
        XCTAssertEqual(diff.added, 2)
        XCTAssertEqual(diff.removed, 0)
    }

    /// A removed line that itself starts with `--`, or an added one with `++`, is a
    /// change, not a file header, once the hunks have begun.
    func testLinesThatLookLikeHeadersInsideAHunkAreChanges() {
        let diff = PatchDiff("--- a/x\n+++ b/x\n@@ -1 +1 @@\n--- old rule\n+++ new rule\n")
        XCTAssertEqual(diff.lines.map(\.kind), [.hunk, .removed, .added])
    }

    func testALongDiffIsBoundedAndCountsWhatIsLeftOut() {
        let body = (0..<(PatchDiff.lineBound + 50)).map { "+line \($0)" }.joined(separator: "\n")
        let diff = PatchDiff("--- a/x\n+++ b/x\n@@ -0,0 +1,1050 @@\n" + body)
        XCTAssertEqual(diff.lines.count, PatchDiff.lineBound)
        XCTAssertEqual(diff.omitted, 51)
        XCTAssertEqual(diff.added, PatchDiff.lineBound + 50, "every change is counted")
    }

    /// A CRLF file's diff keeps its line endings: each is still its own line.
    func testACRLFDiffIsSplitIntoItsLines() {
        let diff = PatchDiff("--- a/x\r\n+++ b/x\r\n@@ -1 +1 @@\r\n-old\r\n+new\r\n")
        XCTAssertEqual(diff.lines.map(\.kind), [.hunk, .removed, .added])
        XCTAssertEqual(diff.lines.map(\.text), ["@@ -1 +1 @@", "-old", "+new"])
        XCTAssertEqual(diff.added, 1)
        XCTAssertEqual(diff.removed, 1)
    }

    /// What the receipt says besides the diff, as for a file that looks generated, and
    /// nothing from inside the diff itself.
    func testTheReceiptsWarningsAndNextStepsAreRead() {
        let text = """
            <patches_applied>all</patches_applied>
            <warning>This file appears to be auto-generated. Edits may be overwritten.</warning>
            <diff>
            +<warning>not one</warning>
            </diff>
            <next_step>Call propose_task with task_file="t.md".</next_step>
            """
        let notes = PatchNotes(text)
        XCTAssertEqual(notes.warnings, ["This file appears to be auto-generated. Edits may be overwritten."])
        XCTAssertEqual(notes.nextSteps, [#"Call propose_task with task_file="t.md"."#])
        XCTAssertEqual(PatchNotes("<patches_applied>all</patches_applied>\n<diff>\n</diff>"), PatchNotes(""))
    }

    /// Copy puts the whole diff on the pasteboard.
    @MainActor
    func testCopyPutsTheDiffOnThePasteboard() {
        withOwnPasteboard { pasteboard in
            ToolCopyButton.copy(small)
            XCTAssertEqual(pasteboard.string, small)
        }
    }

    func testDisplayDataIsDecodedOnlyWhenItIsAPatchs() {
        let valid = JSONValue.object(["path": .string("a.swift"), "diff": .string(small)])
        XCTAssertEqual(PatchDisplay(valid), PatchDisplay(path: "a.swift", diff: small))
        XCTAssertNil(PatchDisplay(nil))
        XCTAssertNil(PatchDisplay(.object(["path": .string("a.swift")])), "no diff")
        XCTAssertNil(PatchDisplay(.object(["path": .number(1), "diff": .string("")])), "not a path")
        XCTAssertNil(PatchDisplay(.string("diff")))
    }
}
