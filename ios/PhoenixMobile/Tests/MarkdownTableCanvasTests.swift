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
        controller = nil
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
        addNote: ((MarkdownSelection) -> Void)? = nil, notes: ((MarkdownNoteRequest) -> Void)? = nil,
        opened: ((URL) -> Void)? = nil
    ) throws -> UIView {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(source)])])
        let view = AgentMessageView(messageID: "m-1", content: content)
            .environment(\.markdownAnnotationMarks, marks)
            .environment(\.markdownEmphasized, emphasized)
            .environment(\.markdownNotes, notes ?? addNote.map { add in { if case .add(let selection) = $0 { add(selection) } } })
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

    /// REQ-IOS-025: the dock follows a selection in a cell and hears when it goes away.
    func testASelectionInACellIsReportedAndItsClearing() throws {
        let source = "| Host | State |\n| --- | --- |\n| Host 1 in the west region | ready after the migration |"
        var requests: [MarkdownNoteRequest] = []
        let root = try drawn(source, notes: { requests.append($0) })
        let canvas = try XCTUnwrap(canvases(root).first)
        let cell = try XCTUnwrap(canvas.cells.first { $0.string == "Host 1 in the west region" })
        let start = cell.start + ("Host 1 in the " as NSString).length
        canvas.selectedTextRange = MarkdownTableTextRange(NSRange(location: start, length: 4))
        guard case .follow(let selection) = requests.last else { return XCTFail("\(requests)") }
        XCTAssertEqual(selection.text, "west")
        let from = ("Host 1 in the " as NSString).length
        XCTAssertEqual([selection.start.offset, selection.end.offset], [from, from + 4])
        canvas.selectedTextRange = MarkdownTableTextRange(NSRange(location: start, length: 11))
        guard case .follow(let moved) = requests.last else { return XCTFail("\(requests)") }
        XCTAssertEqual(moved.text, "west region", "a handle drag moves it")
        canvas.selectedTextRange = nil
        XCTAssertEqual(requests.last, .cleared(messageID: "m-1", blockIndex: UInt32(selection.start.block)))
        let count = requests.count
        canvas.selectedTextRange = nil
        XCTAssertEqual(requests.count, count, "nothing more when there was no selection")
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
        // A handle dragged past the cell's end keeps the selection in its cell.
        canvas.selectedTextRange = MarkdownTableTextRange(NSRange(location: start, length: 60))
        XCTAssertEqual(canvas.selectedText, "west region", "a handle drag stays in its cell")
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

    // MARK: - Settings and updates

    private var controller: UIHostingController<AnyView>?

    /// A table whose source and settings can change in the same hosting controller.
    private var openedInHost: [URL] = []

    private func hosted(
        _ source: String, size: DynamicTypeSize = .large, weight: LegibilityWeight = .regular,
        marks: [MarkdownAnnotationMark] = []
    ) throws -> MarkdownTableCanvasView {
        let content = JSONValue.array([.object(["type": .string("text"), "text": .string(source)])])
        let view = AnyView(AgentMessageView(messageID: "m-1", content: content)
            .environment(\.dynamicTypeSize, size)
            .environment(\.legibilityWeight, weight)
            .environment(\.markdownAnnotationMarks, marks)
            .environment(\.openURL, OpenURLAction { [weak self] url in
                self?.openedInHost.append(url)
                return .handled
            })
            .environment(TranscriptRowState())
            .frame(width: 360))
        if let controller {
            controller.rootView = view
        } else {
            let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
            let window = UIWindow(windowScene: scene)
            window.frame = CGRect(x: 0, y: 0, width: 390, height: 800)
            let controller = UIHostingController(rootView: view)
            window.rootViewController = controller
            window.isHidden = false
            self.window = window
            self.controller = controller
        }
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        return try XCTUnwrap(window.flatMap { canvases($0).first })
    }

    private func display(_ canvas: MarkdownTableCanvasView) -> [Int] {
        // A trait change reaches a view in a layout pass.
        window?.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        canvas.layoutIfNeeded()
        for row in canvas.rowViewsForTesting { row.layer.displayIfNeeded() }
        return canvas.rowViewsForTesting.map(\.draws)
    }

    private static let small = "| Host | State |\n| --- | --- |\n| one | ready after the migration |"

    private func font(_ canvas: MarkdownTableCanvasView, _ text: String) throws -> UIFont {
        let cell = try XCTUnwrap(canvas.cells.first { $0.string == text })
        return try XCTUnwrap(cell.geometry.storage.attribute(.font, at: 0, effectiveRange: nil) as? UIFont)
    }

    func testALargerTextSizeLaysTheTableOutAgainAndRedrawsIt() throws {
        let canvas = try hosted(Self.small)
        let before = display(canvas)
        let height = try XCTUnwrap(canvas.cells.last).frame.height
        let size = try font(canvas, "one").pointSize
        XCTAssertTrue(try hosted(Self.small, size: .accessibility3) === canvas, "the same view")
        XCTAssertGreaterThan(try font(canvas, "one").pointSize, size)
        XCTAssertGreaterThan(try XCTUnwrap(canvas.cells.last).frame.height, height)
        XCTAssertTrue(zip(display(canvas), before).allSatisfy { $0 > $1 }, "every row is drawn again")
    }

    func testBoldTextLaysTheTableOutAgainAndRedrawsIt() throws {
        let canvas = try hosted(Self.small)
        let before = display(canvas)
        XCTAssertFalse(try font(canvas, "one").fontDescriptor.symbolicTraits.contains(.traitBold))
        _ = try hosted(Self.small, weight: .bold)
        XCTAssertTrue(try font(canvas, "one").fontDescriptor.symbolicTraits.contains(.traitBold))
        XCTAssertTrue(zip(display(canvas), before).allSatisfy { $0 > $1 }, "every row is drawn again")
    }

    func testIncreasedContrastAndDarkModeRedrawTheRows() throws {
        let canvas = try hosted(Self.small)
        let window = try XCTUnwrap(self.window)
        var before = display(canvas)
        window.traitOverrides.accessibilityContrast = .high
        XCTAssertTrue(zip(display(canvas), before).allSatisfy { $0 > $1 }, "drawn again for contrast")
        before = display(canvas)
        window.traitOverrides.userInterfaceStyle = .dark
        XCTAssertTrue(zip(display(canvas), before).allSatisfy { $0 > $1 }, "drawn again for dark mode")
    }

    /// A selection in a cell whose text stays survives the table growing, as each cell's
    /// text view kept its own; one in a table that is replaced does not.
    func testASelectionSurvivesTheTableGrowingButNotAnotherTable() throws {
        let canvas = try hosted(Self.small)
        let cell = try XCTUnwrap(canvas.cells.last)
        canvas.selectedTextRange = MarkdownTableTextRange(NSRange(location: cell.start, length: 5))
        XCTAssertEqual(canvas.selectedText, "ready")
        let grown = Self.small + "\n| two | waiting |"
        XCTAssertTrue(try hosted(grown) === canvas)
        XCTAssertEqual(canvas.selectedText, "ready", "a row arriving below keeps the selection")

        let next = try XCTUnwrap(canvas.cells.last)
        canvas.selectedTextRange = MarkdownTableTextRange(NSRange(location: next.start, length: 7))
        XCTAssertEqual(canvas.selectedText, "waiting")
        XCTAssertTrue(try hosted("| Other | Table |\n| --- | --- |\n| x | waiting too |") === canvas)
        XCTAssertEqual(canvas.selectedText, "", "another table in the same view")
    }

    /// VoiceOver holds a cell's elements, which hold their cell weakly: a cell whose text
    /// stays keeps its object and its elements while the table grows, a column widens, or
    /// its notes change; a cell whose text changed gets new ones.
    func testACellKeepsItsHostAndElementsWhileTheTableChanges() throws {
        let source = "| Name | Where |\n| --- | --- |\n| one | see [docs](https://x.y/a) |"
        let canvas = try hosted(source)
        let hosts = canvas.cells
        let elements = hosts.map(\.spokenElements)
        let link = try XCTUnwrap(elements.joined().first { $0.accessibilityTraits.contains(.link) })

        // A row arrives whose text is wider: the columns widen, every frame moves.
        _ = try hosted(source + "\n| a much longer name here | waiting for the deployment |")
        let grown = canvas.cells
        XCTAssertEqual(grown.count, hosts.count + 2)
        for (index, host) in hosts.enumerated() {
            XCTAssertTrue(grown[index] === host, "cell \(index) keeps its host")
            XCTAssertTrue(zip(grown[index].spokenElements, elements[index]).allSatisfy { $0 === $1 }, "cell \(index) keeps its elements")
        }
        XCTAssertNotEqual(link.accessibilityFrame, .zero, "a kept element still has its frame")
        openedInHost = []
        XCTAssertTrue(link.accessibilityActivate())
        XCTAssertEqual(openedInHost, [try XCTUnwrap(URL(string: "https://x.y/a"))], "a kept element still follows its link")

        // Notes change: hosts stay, even where the note's number makes room in the line.
        let one = try XCTUnwrap(canvas.cells.first { $0.string == "one" })
        let block = Int(try XCTUnwrap(one.text.blockIndex))
        let marks = [MarkdownAnnotationMark(
            messageID: "m-1", blockIndex: block, range: NSRange(location: 0, length: 3), number: 1, note: "n", quotation: "one")]
        _ = try hosted(source + "\n| a much longer name here | waiting for the deployment |", marks: marks)
        XCTAssertTrue(canvas.cells.first { $0.string == "one" } === one, "a note keeps the cell's host")
        XCTAssertFalse(one.highlighted.isEmpty, "and is drawn")

        // A cell whose text changed gets a new host.
        _ = try hosted("| Name | Where |\n| --- | --- |\n| uno | see [docs](https://x.y/a) |\n| a much longer name here | waiting for the deployment |", marks: marks)
        XCTAssertFalse(canvas.cells.contains { $0 === one }, "a changed cell's host is new")
        XCTAssertTrue(canvas.cells[1] === hosts[1], "an unchanged header keeps its host")
    }

    /// Select All is not offered: it would cross cells. Look Up and Translate read the
    /// selection through the text input, which gives the selected text.
    func testSelectAllIsNotOfferedAndTheSelectionIsTheTextLookedUp() throws {
        let canvas = try hosted(Self.small)
        let cell = try XCTUnwrap(canvas.cells.last)
        canvas.selectedTextRange = MarkdownTableTextRange(NSRange(location: cell.start + 6, length: 5))
        XCTAssertFalse(canvas.canPerformAction(#selector(UIResponderStandardEditActions.selectAll(_:)), withSender: nil))
        XCTAssertTrue(canvas.canPerformAction(#selector(UIResponderStandardEditActions.copy(_:)), withSender: nil))
        let range = try XCTUnwrap(canvas.selectedTextRange)
        XCTAssertEqual(canvas.text(in: range), "after")
        XCTAssertEqual(canvas.firstRect(for: range).width, try XCTUnwrap(cell.geometry.lineRects(
            of: NSRange(location: 6, length: 5)).first).width, accuracy: 0.01)
    }

    /// A selection never splits a composed character, such as an emoji, so Copy and Add
    /// note get the text that is drawn; an insertion point is never inside one.
    func testASelectionHoldsWholeComposedCharacters() throws {
        let canvas = try hosted("| A |\n| --- |\n| x😀y👩‍👩‍👧z |")
        let cell = try XCTUnwrap(canvas.cells.last)
        let text = cell.string as NSString
        let emoji = text.rangeOfComposedCharacterSequence(at: 1)
        let family = text.rangeOfComposedCharacterSequence(at: NSMaxRange(emoji) + 1)
        XCTAssertGreaterThan(emoji.length, 1)
        XCTAssertGreaterThan(family.length, 1)
        // From inside the first emoji to inside the family: widened to both, whole.
        canvas.selectedTextRange = MarkdownTableTextRange(
            NSRange(location: cell.start + emoji.location + 1, length: family.location + 1 - emoji.location))
        XCTAssertEqual(canvas.selectedText, text.substring(with: NSUnionRange(emoji, family)))
        // The end of the text is a place of its own.
        XCTAssertEqual(cell.geometry.composed(NSRange(location: text.length, length: 0)).location, text.length)
        // Wherever a point falls, its position is between composed characters.
        let boundaries = Set((0...text.length).filter { index in
            index == text.length || text.rangeOfComposedCharacterSequence(at: index).location == index
        })
        for x in stride(from: cell.frame.minX - 4, through: cell.frame.maxX + 4, by: 1) {
            let position = try XCTUnwrap(
                canvas.closestPosition(to: CGPoint(x: x, y: cell.frame.midY)) as? MarkdownTableTextPosition)
            XCTAssertTrue(boundaries.contains(position.offset - cell.start), "x \(x): \(position.offset - cell.start)")
        }
    }

    /// A right-to-left cell's carets follow its direction: its start is on the right of
    /// its text, its end on the left.
    func testCaretsInARightToLeftCellFollowItsDirection() throws {
        let canvas = try hosted("| A |\n| --- |\n| שלום עולם |")
        let cell = try XCTUnwrap(canvas.cells.last)
        let drawn = cell.geometry.rect(of: NSRange(location: 0, length: cell.length))
        let start = canvas.caretRect(for: MarkdownTableTextPosition(cell.start))
        let end = canvas.caretRect(for: MarkdownTableTextPosition(cell.start + cell.length))
        XCTAssertEqual(start.minX, drawn.maxX, accuracy: 2, "the start, on the right")
        XCTAssertEqual(end.minX, drawn.minX, accuracy: 2, "the end, on the left")

        let latin = try hosted("| A |\n| --- |\n| hello world |")
        let left = try XCTUnwrap(latin.cells.last)
        let ink = left.geometry.rect(of: NSRange(location: 0, length: left.length))
        XCTAssertEqual(latin.caretRect(for: MarkdownTableTextPosition(left.start)).minX, ink.minX, accuracy: 2)
        XCTAssertEqual(latin.caretRect(for: MarkdownTableTextPosition(left.start + left.length)).minX, ink.maxX, accuracy: 2)
    }

    /// An arrow key moves the way the cell's text runs: in a right-to-left cell, left is
    /// forward; in a left-to-right one, backward.
    func testArrowKeysFollowTheCellsDirection() throws {
        func moved(_ canvas: MarkdownTableCanvasView, from offset: Int, _ direction: UITextLayoutDirection) -> Int? {
            (canvas.position(from: MarkdownTableTextPosition(offset), in: direction, offset: 1) as? MarkdownTableTextPosition)?.offset
        }
        let hebrew = try hosted("| A |\n| --- |\n| שלום עולם |")
        let rtl = try XCTUnwrap(hebrew.cells.last)
        XCTAssertEqual(moved(hebrew, from: rtl.start + 2, .left), rtl.start + 3, "left is forward")
        XCTAssertEqual(moved(hebrew, from: rtl.start + 2, .right), rtl.start + 1, "right is backward")
        XCTAssertEqual(moved(hebrew, from: rtl.start + rtl.length, .right), rtl.start + rtl.length - 1, "from the end, by the last character")

        let latin = try hosted("| A |\n| --- |\n| hello world |")
        let ltr = try XCTUnwrap(latin.cells.last)
        XCTAssertEqual(moved(latin, from: ltr.start + 2, .left), ltr.start + 1)
        XCTAssertEqual(moved(latin, from: ltr.start + 2, .right), ltr.start + 3)
        XCTAssertNil(moved(latin, from: ltr.start + 2, .up))

        // Mixed directions: the cell's base direction decides, so repeated presses walk
        // the cell one way, every step forward, no place twice.
        for (source, key) in [("abc שלום def", UITextLayoutDirection.right), ("שלום abc עולם", .left)] {
            let canvas = try hosted("| A |\n| --- |\n| \(source) |")
            let cell = try XCTUnwrap(canvas.cells.last)
            var at = cell.start
            var seen: Set<Int> = [at]
            while at < cell.start + cell.length {
                let next = try XCTUnwrap(moved(canvas, from: at, key), "\(source) from \(at)")
                XCTAssertEqual(next, at + 1, "\(source): forward by one")
                XCTAssertTrue(seen.insert(next).inserted, "\(source): \(next) twice")
                at = next
            }
        }

        // Cells of opposite directions side by side: a move stops at the cell's edge and
        // does not cross into the next cell and back.
        let pair = try hosted("| A |\n| --- |\n| שלום |")
        let header = try XCTUnwrap(pair.cells.first)
        let hebrewCell = try XCTUnwrap(pair.cells.last)
        // Checked while this table is shown: hosting the next one replaces it.
        XCTAssertEqual(moved(pair, from: header.start + header.length, .right), header.start + header.length, "the header's end stays")
        XCTAssertEqual(moved(pair, from: hebrewCell.start, .right), hebrewCell.start, "the Hebrew cell's start stays")
        let wide = try hosted("| Ahead | שלום עולם |\n| --- | --- |\n| x | y |")
        for cell in [try XCTUnwrap(wide.cells.first), try XCTUnwrap(wide.cells.dropFirst().first)] {
            let edges = cell.start...(cell.start + cell.length)
            for key in [UITextLayoutDirection.left, .right] {
                var at = cell.start + cell.length / 2
                var last = at
                for _ in 0...(cell.length + 3) {
                    let next = try XCTUnwrap(moved(wide, from: at, key))
                    XCTAssertTrue(edges.contains(next), "\(cell.string) \(key.rawValue): \(next) outside the cell")
                    last = at
                    at = next
                }
                XCTAssertTrue(at == edges.lowerBound || at == edges.upperBound, "\(cell.string): at an edge, \(at)")
                XCTAssertEqual(at, last, "\(cell.string): and stays there")
            }
        }
    }
}
