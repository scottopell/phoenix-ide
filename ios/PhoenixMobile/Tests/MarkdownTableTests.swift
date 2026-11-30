import SwiftUI
import XCTest
@testable import PhoenixMobile

@MainActor
final class MarkdownTableTests: XCTestCase {
    private let metrics = MarkdownMetrics(.large, legibility: nil)

    private func resource(_ name: String, _ type: String) throws -> Data {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: name, withExtension: type))
        return try Data(contentsOf: url)
    }

    private func table(_ source: String) throws -> MarkdownTable {
        let rows = MarkdownMessage.contents([(0, source)])[0].rows
        for row in rows { if case .table(let table) = row.kind { return table } }
        throw NSError(domain: "no table in \(source)", code: 1)
    }

    private func layout(
        _ table: MarkdownTable, _ available: CGFloat, size: DynamicTypeSize = .large
    ) -> MarkdownTableLayout {
        .make(
            table, MarkdownMetrics(size, legibility: nil), available: available,
            viewport: available + 44)
    }

    private let wide = """
        | Component | State | Evidence | Notes |
        |---|---|---|---|
        | transcript-row | streaming | sequence-000184 | Long descriptive value that should \
        remain available by scrolling horizontally |
        | markdown-renderer | finalized | viewport-375-touch | Additional content across all columns |
        """

    // MARK: - Columns

    private struct Vector: Decodable {
        let values: [String]
        let kind: MarkdownColumnKind
    }

    func testColumnKindsMatchTheWeb() throws {
        let vectors = try JSONDecoder().decode(
            [Vector].self, from: try resource("table_columns", "json"))
        XCTAssertGreaterThan(vectors.count, 30)
        for vector in vectors {
            XCTAssertEqual(
                MarkdownColumnKind.classify(vector.values), vector.kind, "\(vector.values)")
        }
    }

    func testCodeTokenKindsMatchTheWeb() {
        for (code, short) in [
            ("a", true), ("prod.log", true), ("123456789012", true), ("1234567890123", false),
            ("a b", false), ("", false), (" a ", true), ("/Users/scottopell", false),
        ] {
            XCTAssertEqual(MarkdownTextCache.isShortAtomic(code), short, code)
        }
    }

    func testLimitsAreTheWebs() {
        // A 16pt body makes a rem 16 points.
        let rem = metrics.rem(16)
        let narrow = MarkdownColumnKind.prose.limits(viewport: 390, metrics)
        XCTAssertEqual(narrow.min, min(10 * rem, 0.44 * 390), accuracy: 0.01)
        XCTAssertEqual(narrow.max, min(30 * rem, 0.76 * 390), accuracy: 0.01)
        let compact = MarkdownColumnKind.compact.limits(viewport: 1024, metrics)
        XCTAssertEqual(compact.min, 5.5 * rem, accuracy: 0.01)
        XCTAssertEqual(compact.max, 11 * rem, accuracy: 0.01)
        let label = MarkdownColumnKind.label.limits(viewport: 320, metrics)
        XCTAssertEqual(label.min, 0.24 * 320, accuracy: 0.01)
        XCTAssertEqual(label.max, 0.48 * 320, accuracy: 0.01)
    }

    func testWidthIsSharedAsTheWebDoes() {
        func columns(_ values: [(CGFloat, CGFloat, Bool)]) -> [MarkdownTableLayout.Column] {
            values.map { .init(least: $0.0, most: $0.1, stretches: $0.2) }
        }
        let share = MarkdownTableLayout.share
        XCTAssertEqual(share(100, columns([(80, 100, true), (60, 90, true)])), [80, 60], "scrolls")
        XCTAssertEqual(share(200, columns([(100, 200, true), (50, 50, false)])), [150, 50], "shrinks")
        XCTAssertEqual(
            share(400, columns([(100, 100, false), (100, 100, true)])), [100, 300], "stretches")
        XCTAssertEqual(
            share(300, columns([(50, 50, false), (150, 150, false)])), [100, 200], "nothing stretches")
        XCTAssertEqual(
            share(400, columns([(50, 50, true), (150, 150, true)])), [100, 300], "by preferred width")
    }

    // MARK: - Layout

    func testTablesFillTheWidthOrScrollInsideIt() throws {
        let small = try table("| A | B |\n|---|---|\n| 1 |\n| 2 | 3 |")
        let wide = try table(wide)
        for width in [276, 346, 980] as [CGFloat] {
            XCTAssertEqual(layout(small, width).width, width, accuracy: 0.5)
            XCTAssertGreaterThanOrEqual(layout(wide, width).width, width - 0.5)
        }
        XCTAssertGreaterThan(layout(wide, 276).width, 400)
        XCTAssertEqual(layout(wide, 980).width, 980, accuracy: 0.5)
    }

    func testNumericAndAtomicCellsNeverWrap() throws {
        let table = try table(wide)
        for size in [DynamicTypeSize.large, .accessibility5] {
            let metrics = MarkdownMetrics(size, legibility: nil)
            let layout = layout(table, 276, size: size)
            XCTAssertEqual(layout.kinds, [.atomic, .atomic, .atomic, .prose])
            for (row, cells) in table.rows.enumerated() {
                for column in 0..<3 {
                    let role = MarkdownTableLayout.role(row: row)
                    let width = layout.widths[column] - 2 * MarkdownTableLayout.padding(metrics).width
                    let one = MarkdownTextCache.size(cells[column], role, metrics, width: 1_000_000)
                    let used = MarkdownTextCache.size(cells[column], role, metrics, width: width)
                    XCTAssertEqual(used.height, one.height, accuracy: 0.5, cells[column].string)
                }
            }
        }
    }

    func testTheHeaderOfAnAtomicColumnNeverWraps() throws {
        let layout = layout(try table("| Two words | Three words here |\n|---|---|\n| x | 1 |"), 60)
        XCTAssertEqual(layout.kinds, [.atomic, .numeric])
        let line = MarkdownTextCache.size(
            MarkdownText(string: "x"), MarkdownRole(kind: .headerCell), metrics, width: 1_000).height
        XCTAssertEqual(
            layout.heights[0], line + 2 * MarkdownTableLayout.padding(metrics).height, accuracy: 1)
    }

    func testWordsAreNeverBrokenInWrappingColumns() throws {
        let table = try table("| Short | Notes |\n|---|---|\n| extraordinarily long words | internationalization matters here to all of the readers |")
        let layout = layout(table, 200)
        let padding = MarkdownTableLayout.padding(metrics).width
        for column in 0..<2 {
            let word = MarkdownTextCache.widestWord(
                table.rows[1][column], MarkdownRole(kind: .cell), metrics)
            XCTAssertGreaterThanOrEqual(layout.widths[column] - 2 * padding, word)
        }
    }

    func testARowIsAsTallAsItsTallestCell() throws {
        let table = try table(wide)
        let layout = layout(table, 276)
        let padding = MarkdownTableLayout.padding(metrics)
        for (row, cells) in table.rows.enumerated() {
            let tallest = cells.enumerated().map { column, cell in
                MarkdownTextCache.size(
                    cell, MarkdownTableLayout.role(row: row), metrics,
                    width: layout.widths[column] - 2 * padding.width).height
            }.max() ?? 0
            XCTAssertEqual(layout.heights[row], tallest + 2 * padding.height, accuracy: 1)
        }
    }

    func testEmptyCellsKeepTheirRowsHeight() throws {
        let layout = layout(try table("| a |\n|---|\n|  |"), 300)
        XCTAssertEqual(layout.heights[0], layout.heights[1], accuracy: 4)
    }

    // MARK: - Text

    func testCopyIsTheTableAsMarkdown() throws {
        let table = try table("| a | b | c |\n|:--|:-:|--:|\n| **x** | `y` | p \\| q |\n| 1 |")
        XCTAssertEqual(
            table.plainText,
            "| a | b | c |\n| :--- | :---: | ---: |\n| x | y | p \\| q |\n| 1 |  |  |")
        XCTAssertEqual(try self.table(table.plainText).rows.map { $0.map(\.string) },
                       table.rows.map { $0.map(\.string) })
        XCTAssertEqual(try self.table("| h |\n|---|").plainText, "| h |\n| --- |")
    }

    func testVoiceOverHearsColumnAndRowHeaders() throws {
        let table = try table("| Path | Right |\n|---|---|\n| /a | Read |\n|  | Write |")
        XCTAssertNil(table.label(row: 0, column: 1))
        XCTAssertEqual(table.label(row: 1, column: 0), "Path")
        XCTAssertEqual(table.label(row: 1, column: 1), "Right, /a")
        XCTAssertEqual(table.label(row: 2, column: 1), "Right")
        let views = host(MarkdownTableView(table: table, metrics: metrics, label: nil), width: 320)
        let read = try XCTUnwrap(views.first { ($0 as? UITextView)?.text == "Read" })
        XCTAssertEqual(read.accessibilityLabel, "Right, /a")
        let header = try XCTUnwrap(views.first { ($0 as? UITextView)?.text == "Right" })
        XCTAssertTrue(header.accessibilityTraits.contains(.header))
    }

    // MARK: - View

    private var windows: [UIWindow] = []

    private func host(_ view: some View, width: CGFloat, size: DynamicTypeSize = .large) -> [UIView] {
        let controller = UIHostingController(rootView: view
            .frame(width: width)
            .fixedSize(horizontal: false, vertical: true)
            .environment(\.dynamicTypeSize, size)
            .environment(\.markdownViewport, width))
        controller.safeAreaRegions = []
        let height = controller.sizeThatFits(in: CGSize(width: width, height: 1_000_000)).height
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: width, height: height))
        window.windowScene = UIApplication.shared.connectedScenes.lazy
            .compactMap { $0 as? UIWindowScene }.first
        window.rootViewController = controller
        window.isHidden = false
        controller.view.frame = window.bounds
        windows.append(window)
        for _ in 0..<4 {
            controller.view.layoutIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        }
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return all(controller.view)
    }

    func testOnlyTheTableScrollsAndEveryCellIsShown() throws {
        let content = MarkdownMessage.contents([(0, wide)])[0]
        for width in [320, 390, 1024] as [CGFloat] {
            for size in [DynamicTypeSize.large, .accessibility5] {
                let views = host(MarkdownView(content: content), width: width, size: size)
                let texts = views.compactMap { $0 as? MarkdownTextView }
                XCTAssertEqual(texts.map(\.text).filter { $0 == "transcript-row" }.count, 1)
                XCTAssertEqual(texts.count, 12)
                let scroll = try XCTUnwrap(
                    views.compactMap { $0 as? UIScrollView }.first { !($0 is UITextView) })
                XCTAssertEqual(scroll.bounds.width, width, accuracy: 0.5)
                XCTAssertEqual(scroll.contentSize.height, scroll.bounds.height, accuracy: 1)
                if width < 400 || size == .accessibility5 {
                    XCTAssertGreaterThan(scroll.contentSize.width, width + 20)
                } else {
                    XCTAssertEqual(scroll.contentSize.width, width, accuracy: 1)
                }
                for text in texts {
                    text.layoutManager.ensureLayout(for: text.textContainer)
                    let used = text.layoutManager.usedRect(for: text.textContainer)
                    XCTAssertEqual(text.bounds.height, used.height, accuracy: 1, text.text)
                    let frame = text.convert(text.bounds, to: scroll)
                    XCTAssertLessThanOrEqual(frame.maxX, scroll.contentSize.width + 0.5)
                }
            }
        }
    }

    func testAWarmTableIsNeitherLaidOutNorMeasured() throws {
        let content = MarkdownMessage.contents([(0, wide)])[0]
        _ = host(MarkdownView(content: content), width: 390)
        let before = (MarkdownTableCache.layoutCount, MarkdownTextCache.measureCount)
        _ = host(MarkdownView(content: content), width: 390)
        XCTAssertEqual(MarkdownTableCache.layoutCount, before.0)
        XCTAssertEqual(MarkdownTextCache.measureCount, before.1)
        _ = host(MarkdownView(content: content), width: 320)
        XCTAssertGreaterThan(MarkdownTableCache.layoutCount, before.0)
    }

    func testAlignment() throws {
        let content = MarkdownMessage.contents([
            (0, "| L | C | R | N |\n|:--|:-:|--:|---|\n| l | c | r | n |"),
        ])[0]
        let views = host(MarkdownView(content: content), width: 390)
        let shown = views.compactMap { $0 as? UITextView }.suffix(4).map { view -> NSTextAlignment in
            let style = view.attributedText.attribute(
                .paragraphStyle, at: 0, effectiveRange: nil) as? NSParagraphStyle
            return style?.alignment ?? .justified
        }
        XCTAssertEqual(shown, [.left, .center, .right, .natural])
    }

    // MARK: - Streaming

    /// The web's own cut points, from `StreamingMessage.tables.test.tsx`.
    func testTheACLReplyAtEveryPartialToken() throws {
        let reply = try XCTUnwrap(String(data: try resource("acl-reply", "md"), encoding: .utf8))
        let markers = [
            "| Path | Required",
            "|---|--",
            "|---|---|---|",
            "| `",
            "| `/Users/scott",
            "| `/Users/scottopell` | Traverse/",
            "| `/Users/scottopell` | Traverse/search | **Blocked** by your home’s `750` permissions |",
            "| `.phoenix-ide` | Traverse/search | Already allowed by `755` |",
            "| `prod.log` | Read | Already allowed by `644` |",
            "So the missing permission is **walking through your home directory**, not reading the log itself.",
        ]
        var previous = reply.startIndex
        for (index, marker) in markers.enumerated() {
            let range = try XCTUnwrap(reply.range(of: marker), marker)
            XCTAssertGreaterThan(range.upperBound, previous)
            previous = range.upperBound
            let tables = self.tables(in: String(reply[..<range.upperBound]))
            XCTAssertEqual(tables.count, index < 2 ? 0 : 1, marker)
            for table in tables {
                XCTAssertEqual(table.alignments.count, 3, marker)
                XCTAssertTrue(table.rows.allSatisfy { $0.count == 3 }, marker)
            }
        }
        let table = try XCTUnwrap(tables(in: reply).first)
        XCTAssertEqual(table.rows.map { $0.map(\.string) }, [
            ["Path", "Required right", "Current situation"],
            ["/Users/scottopell", "Traverse/search", "Blocked by your home’s 750 permissions"],
            [".phoenix-ide", "Traverse/search", "Already allowed by 755"],
            ["prod.log", "Read", "Already allowed by 644"],
        ])
        XCTAssertEqual(layout(table, 346).kinds, [.atomic, .atomic, .label])
        XCTAssertTrue(table.rows[1][2].spans.contains { $0.style == .strong })
    }

    private func tables(in source: String) -> [MarkdownTable] {
        MarkdownMessage.contents([(0, source)])[0].rows.compactMap { row in
            if case .table(let table) = row.kind { table } else { nil }
        }
    }
}
