import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A table's cells are drawn without text views, by one view per row, under one view
/// that is the table's text for selection, notes, links and VoiceOver.
@MainActor
final class MarkdownTableCanvasTests: XCTestCase {
    private var window: UIWindow?
    private var pasteboard: UIPasteboard?
    private var previousPasteboard: UIPasteboard?

    override func setUp() async throws {
        previousPasteboard = Clipboard.pasteboard
        pasteboard = UIPasteboard.withUniqueName()
        Clipboard.pasteboard = try XCTUnwrap(pasteboard)
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
        if let previousPasteboard { Clipboard.pasteboard = previousPasteboard }
        if let pasteboard { UIPasteboard.remove(withName: pasteboard.name) }
    }

    private static func table(rows: Int, columns: Int) -> String {
        let header = "| " + (0..<columns).map { "col \($0)" }.joined(separator: " | ") + " |"
        let rule = "| " + Array(repeating: "---", count: columns).joined(separator: " | ") + " |"
        let body = (0..<rows).map { r in
            "| " + (0..<columns).map { c in "row \(r) value \(c)" }.joined(separator: " | ") + " |"
        }
        return ([header, rule] + body).joined(separator: "\n")
    }

    private func drawn(
        _ source: String, marks: [MarkdownAnnotationMark] = [], emphasized: Set<Int> = [],
        addNote: ((MarkdownSelection) -> Void)? = nil, opened: ((URL) -> Void)? = nil
    ) throws -> UIView {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(source)])])
        let view = AgentMessageView(messageID: "m-1", content: content)
            .environment(\.markdownAnnotationMarks, marks)
            .environment(\.markdownEmphasized, emphasized)
            .environment(\.markdownAddNote, addNote)
            .environment(\.openURL, OpenURLAction { url in
                opened?(url)
                return .handled
            })
            .environment(TranscriptRowState())
            .frame(width: 360)
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        window.rootViewController = UIHostingController(rootView: view)
        window.isHidden = false
        self.window = window
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        return window
    }

    private func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }

    private func canvases(_ root: UIView) -> [MarkdownTableCanvasView] {
        all(root).compactMap { $0 as? MarkdownTableCanvasView }
    }

    /// Zero text views at any size, one canvas per table, one drawing view per row.
    func testATableDrawsNoTextViewAtAnySize() throws {
        for (rows, columns) in [(1, 3), (99, 4)] {
            let root = try drawn(Self.table(rows: rows, columns: columns))
            let views = all(root)
            XCTAssertEqual(views.filter { $0 is UITextView }.count, 0, "\(rows + 1)x\(columns)")
            let canvas = try XCTUnwrap(canvases(root).first)
            XCTAssertEqual(canvases(root).count, 1)
            XCTAssertEqual(canvas.rowViewCount, rows + 1)
            XCTAssertEqual(all(canvas).filter { $0 is MarkdownTableRowView }.count, rows + 1)
            // Views per row are fixed: the rows, and a few the canvas and its interactions own.
            XCTAssertLessThanOrEqual(all(canvas).count, rows + 1 + 8, "\(rows + 1)x\(columns)")
            window?.isHidden = true
        }
    }

    /// One stop per cell, and one more per link in a cell; asking for them makes no text view.
    func testVoiceOverHasAStopPerCellAndPerLink() throws {
        let source = "| Name | Where |\n| --- | --- |\n| one | see [docs](https://x.y/a) here |\n| two | plain |"
        var opened: [URL] = []
        let root = try drawn(source, opened: { opened.append($0) })
        let canvas = try XCTUnwrap(canvases(root).first)
        let elements = try XCTUnwrap(canvas.accessibilityElements as? [UIAccessibilityElement])
        XCTAssertEqual(elements.count, 6 + 1, "six cells and one link")
        let link = try XCTUnwrap(elements.first { $0.accessibilityTraits.contains(.link) })
        XCTAssertEqual(link.accessibilityLabel, "docs")
        XCTAssertTrue(link.accessibilityActivate())
        XCTAssertEqual(opened, [try XCTUnwrap(URL(string: "https://x.y/a"))], "the link is followed")
        let cell = try XCTUnwrap(elements.first { ($0.accessibilityValue ?? "") == "plain" })
        XCTAssertEqual(cell.accessibilityLabel, "Where, two", "the column's and the row's header")
        XCTAssertFalse(cell.accessibilityTraits.contains(.header))

        let large = try drawn(Self.table(rows: 99, columns: 4))
        let big = try XCTUnwrap(canvases(large).first)
        XCTAssertEqual((big.accessibilityElements ?? []).count, 400)
        XCTAssertEqual(all(large).filter { $0 is UITextView }.count, 0)
    }

    /// A note on part of a cell is drawn where text views drew it: these rects were
    /// measured from them, in the window, for this table and these notes.
    func testANoteOnPartOfACellIsDrawnWhereItWas() throws {
        let source = "Intro.\n\n| Host | State |\n| --- | --- |\n| Host 1 in the west region | ready after the migration has run on staging |\n| Host 2 | waiting |"
        let wide = "ready after the migration has run on staging" as NSString
        let host = "Host 1 in the west region" as NSString
        let marks = [
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 4, range: wide.range(of: "migration has run"), number: 1, note: "a", quotation: "migration has run"),
            MarkdownAnnotationMark(messageID: "m-1", blockIndex: 3, range: host.range(of: "west"), number: 2, note: "b", quotation: "west"),
        ]
        let root = try drawn(source, marks: marks, emphasized: [2])
        let canvas = try XCTUnwrap(canvases(root).first)
        canvas.layoutIfNeeded()
        func highlights(_ text: String) throws -> [CGRect] {
            let cell = try XCTUnwrap(canvas.cells.first { $0.string == text })
            return cell.highlighted.flatMap { cell.geometry.lineRects(of: $0) }.map { canvas.convert($0, to: nil) }
        }
        func assertEqual(_ found: [CGRect], _ expected: [CGRect], _ what: String) {
            XCTAssertEqual(found.count, expected.count, what)
            for (rect, want) in zip(found, expected) {
                XCTAssertEqual(rect.minX, want.minX, accuracy: 0.5, "\(what): \(rect) vs \(want)")
                XCTAssertEqual(rect.minY, want.minY, accuracy: 0.5, "\(what): \(rect) vs \(want)")
                XCTAssertEqual(rect.width, want.width, accuracy: 0.5, "\(what): \(rect) vs \(want)")
                XCTAssertEqual(rect.height, want.height, accuracy: 0.5, "\(what): \(rect) vs \(want)")
            }
        }
        assertEqual(try highlights(host as String), [CGRect(x: 37.67, y: 327.42, width: 49.97, height: 17.75)], "west")
        XCTAssertEqual(try XCTUnwrap(canvas.cells.first { $0.string == host as String }).emphasized.count, 1)
        assertEqual(try highlights(wide as String), [
            CGRect(x: 267.80, y: 306.67, width: 84.53, height: 20.75),
            CGRect(x: 163.67, y: 327.42, width: 68.43, height: 17.75),
        ], "migration has run")
        assertEqual(canvas.badgeFrames.map { canvas.convert($0, to: nil) }.sorted { $0.minX < $1.minX }, [
            CGRect(x: 71.64, y: 328.29, width: 14.00, height: 16.00),
            CGRect(x: 216.09, y: 328.29, width: 14.00, height: 16.00),
        ], "badges")
    }

    /// A selection stays in the cell it began in; Copy copies it, and Add note is on it.
    func testASelectionStaysInItsCellAndIsCopiedAndNoted() throws {
        let source = "| Host | State |\n| --- | --- |\n| Host 1 in the west region | ready after the migration |"
        var noted: [MarkdownSelection] = []
        let root = try drawn(source, addNote: { noted.append($0) })
        let canvas = try XCTUnwrap(canvases(root).first)
        let cell = try XCTUnwrap(canvas.cells.first { $0.string == "Host 1 in the west region" })
        // From "west" to well past the cell's end.
        let start = cell.start + ("Host 1 in the " as NSString).length
        canvas.selectedTextRange = MarkdownTableTextRange(NSRange(location: start, length: 40))
        XCTAssertEqual(canvas.selectedText, "west region")
        canvas.copy(nil)
        XCTAssertEqual(Clipboard.pasteboard.string, "west region")
        let menu = try XCTUnwrap(canvas.editMenu(
            for: try XCTUnwrap(canvas.selectedTextRange), suggestedActions: []))
        let add = try XCTUnwrap(menu.children.first as? UIAction)
        XCTAssertEqual(add.title, "Add note")
        _ = add.perform(NSSelectorFromString("performWithSender:target:"), with: nil, with: nil)
        XCTAssertEqual(noted, [MarkdownSelection(
            messageID: "m-1", blockIndex: try XCTUnwrap(cell.text.blockIndex),
            range: NSRange(location: 14, length: 11), text: "west region")])
    }
}
