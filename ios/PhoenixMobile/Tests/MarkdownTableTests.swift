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

    func testColumnKindsDoNotFoldOrTrimUnlikeJavaScript() {
        XCTAssertEqual(MarkdownColumnKind.classify(["5 m\u{17F}"]), .compact)
        XCTAssertEqual(MarkdownColumnKind.classify(["5 \u{212A}iB"]), .compact)
        XCTAssertEqual(MarkdownColumnKind.classify(["5\u{B}MS"]), .numeric)
        XCTAssertEqual(MarkdownColumnKind.classify(["5\u{FEFF}kib"]), .numeric)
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

    /// Chromium 156's own widths for tables styled by the rules of `index.css`,
    /// without padding or borders, in a container of the first number. A column is
    /// its kind, the width of a word and the number of words; spaces are 0 wide.
    private let browserWidths = """
        200|n40x1,p60x20|40,160
        200|c50x3,p60x20|88,160
        200|c50x3,l50x4|88,112
        200|c50x2,c50x3|100,100
        200|n40x1,n90x1|75,125
        200|a100x1,c50x3|106,94
        200|l50x3,l60x5|94.47,105.53
        200|p70x30,p60x4|160,160
        200|n40x1,c50x3,c60x2|40,88,88
        200|l50x2|200
        200|n30x1,a150x1,c60x3|30,150,88
        300|c50x3,p60x20|88,212
        300|c50x3,l50x4|88,212
        300|c50x2,c50x3|150,150
        300|n40x1,n90x1|125,175
        300|c50x3,c30x2,l50x3,p60x20|88,88,88,160
        300|l50x3,l60x5|121.42,178.58
        300|l50x3,p60x20|96.44,203.56
        300|n40x1,c50x3,c60x2|68,116,116
        300|c50x2|300
        300|n40x1,l50x3,l50x4|40,117.93,142.07
        300|n30x1,a150x1,c60x3|40.66,160.66,98.67
        300|p20x2,l20x2|193.55,106.45
        360|c50x3,l50x4|88,272
        360|a100x1,c50x3|186,174
        360|l50x3,p60x20|106.17,253.83
        360|p70x30,p60x4|192,168
        360|n40x1,c50x3,c60x2|88,136,136
        360|n40x1,l50x3,l50x4|40,139.3,180.7
        500|c50x3,c30x2,l50x3,p60x20|88,88,100.33,223.67
        500|p70x30,p60x4|304,196
        500|c50x3,p60x20|88,412
        700|c50x3,c30x2,l50x3,p60x20|88,88,132.79,391.21
        700|l50x3,l60x5|258.62,441.38
        700|n40x1,c50x3,c60x2|201.33,249.33,249.34
        700|p20x2,l20x2|451.61,248.39
        1000|c50x3,c30x2,l50x3,p60x20|88,88,196.19,627.81
        1000|l50x3,p60x20|238.09,761.91
        1000|n40x1,l50x3,l50x4|40,411.42,548.58
        1000|n30x1,a150x1,c60x3|274,394,332
        1600|c50x3,p60x20|88,1512
        1600|p70x30,p60x4|1066.66,533.34
        1600|c50x2,c50x3|800,800
        """

    func testWidthsAreTheBrowsers() throws {
        let kinds: [Character: (MarkdownColumnKind, (min: CGFloat, max: CGFloat))] = [
            "n": (.numeric, (0, .infinity)), "a": (.atomic, (0, .infinity)),
            "c": (.compact, (88, 176)), "l": (.label, (88, 256)), "p": (.prose, (160, 480)),
        ]
        let cases = browserWidths.split(separator: "\n")
        XCTAssertEqual(cases.count, 43)
        for line in cases {
            let parts = line.split(separator: "|")
            let available = CGFloat(try XCTUnwrap(Double(String(parts[0]))))
            let columns = try parts[1].split(separator: ",").map { column in
                let (kind, limits) = try XCTUnwrap(kinds[try XCTUnwrap(column.first)])
                let numbers = column.dropFirst().split(separator: "x").compactMap { Double(String($0)) }
                let word = CGFloat(try XCTUnwrap(numbers.first))
                let count = CGFloat(try XCTUnwrap(numbers.last))
                return MarkdownTableLayout.column(
                    kind, natural: word * count, word: word, limits: limits)
            }
            let expected = parts[2].split(separator: ",").compactMap { Double(String($0)) }
            let widths = MarkdownTableLayout.share(available, among: columns)
            XCTAssertEqual(widths.count, expected.count, String(line))
            for (width, browser) in zip(widths, expected) {
                XCTAssertEqual(Double(width), browser, accuracy: 0.05, String(line))
            }
        }
    }

    func testAWordWiderThanTheLimitIsKeptWhole() {
        // The web lets it spill over the next cell.
        let column = MarkdownTableLayout.column(
            .label, natural: 300, word: 300, limits: (min: 88, max: 256))
        XCTAssertEqual(column.least, 300)
    }

    // MARK: - Line ends

    private func cuts(_ string: String) -> [Int] {
        MarkdownLineBreaks.pieces(string).map(\.location).filter { $0 > 0 }
    }

    /// Where Chromium 156 ends lines, in a container without width.
    func testLinesEndWhereTheBrowsersDo() {
        for (string, expected) in [
            ("well-known thing", [5, 11]), ("a/b/c", []), ("https://example.com/a-b/c", [22]),
            ("a\u{A0}b", []), ("a\u{202F}b", []), ("\u{2011}x\u{2011}y", []),
            ("日本語です。はい", [1, 2, 3, 4, 6, 7]), ("「日本」語", [2, 4]),
            ("中文ABC中文", [1, 2, 5, 6]), ("สวัสดีครับผม", [6, 10]), ("foo_bar", []), ("foo,bar", []),
            ("a b", [2]), ("", []), ("   ", []),
        ] as [(String, [Int])] {
            XCTAssertEqual(cuts(string), expected, string)
        }
    }

    /// No cell of the least width has a word cut anywhere else.
    func testTextKitEndsLinesOnlyThere() {
        for string in [
            "well-known extraordinarily-long thing", "日本語です。はい、そうです", "สวัสดีครับผม",
            "non\u{A0}breaking spaces\u{A0}here", "中文ABC中文", "한국어 문장입니다", "plain words only",
        ] {
            let text = MarkdownText(string: string)
            let role = MarkdownRole(kind: .cell)
            let width = MarkdownTextCache.widestWord(text, role, metrics)
            let (storage, layout, container) = MarkdownLayout.stack(width: width + 1)
            storage.setAttributedString(MarkdownTextCache.attributed(text, role, metrics))
            layout.ensureLayout(for: container)
            let allowed = Set(cuts(string) + [0])
            let glyphs = layout.glyphRange(for: container)
            layout.enumerateLineFragments(forGlyphRange: glyphs) { _, _, _, line, _ in
                let start = layout.characterIndexForGlyph(at: line.location)
                XCTAssertTrue(allowed.contains(start), "\(string) at \(start)")
            }
        }
        let cjk = MarkdownText(string: String(repeating: "日本語の文章", count: 20))
        XCTAssertLessThan(
            MarkdownTextCache.widestWord(cjk, MarkdownRole(kind: .cell), metrics), 60)
    }

    func testOnlyLongerCodeAndLinksBreakAnywhere() {
        func word(_ source: String) throws -> CGFloat {
            let text = try table("| h |\n|---|\n| \(source) |").rows[1][0]
            return MarkdownTextCache.widestWord(text, MarkdownRole(kind: .cell), metrics)
        }
        XCTAssertEqual(try word("`averylongtokenofcode`"), 0)
        XCTAssertGreaterThan(try word("`short`"), 20)
        XCTAssertEqual(try word("[linktext](https://x.y)"), 0)
        XCTAssertGreaterThan(try word("[`short`](https://x.y)"), 20)
    }

    // MARK: - Right to left

    func testRightToLeftCellsAreAsWideAsTheirText() throws {
        for source in [
            "| שם | ערך |\n|---|---|\n| שלום | 12 |\n| עולם | 3 |",
            "| اسم | قيمة |\n|---|---|\n| مرحبا | 1 |",
            "| a | b |\n|---|---|\n| שלום world | one two three four five six seven eight |",
        ] {
            let table = try table(source)
            let layout = layout(table, 320)
            XCTAssertEqual(layout.width, 320, accuracy: 0.5, source)
            XCTAssertLessThan(layout.height, 400, source)
            let views = host(MarkdownTableView(table: table, metrics: metrics, label: nil), width: 320)
            for cell in cells(views) {
                XCTAssertLessThanOrEqual(cell.frame.width, 320, cell.string)
                let used = cell.geometry.layout.usedRect(for: cell.geometry.container)
                XCTAssertLessThanOrEqual(used.maxX, cell.frame.width + 0.5, cell.string)
            }
        }
    }

    // MARK: - Bounds

    func testALargeTableIsDrawnInPartAndCopiedWhole() throws {
        XCTAssertNil(try table(wide).bounded(metrics))
        let rows = (0..<1_000).map { "| r\($0) | value \($0) |" }.joined(separator: "\n")
        let large = try table("| a | b |\n|---|---|\n" + rows)
        let part = try XCTUnwrap(large.bounded(metrics))
        XCTAssertEqual(part.rows.count, 101)
        XCTAssertEqual(Array(large.rows.prefix(101)), part.rows)
        XCTAssertTrue(large.plainText.contains("r999"))
        let views = host(MarkdownTableView(table: large, metrics: metrics, label: nil), width: 390)
        XCTAssertEqual(cells(views).count, 202)

        let columns = Array(repeating: "x", count: 100).joined(separator: "|")
        let dashes = Array(repeating: "-", count: 100).joined(separator: "|")
        let many = try table("|\(columns)|\n|\(dashes)|\n|\(columns)|")
        XCTAssertEqual(try XCTUnwrap(many.bounded(metrics)).rows.map(\.count), [40, 40])

        let cell = String(repeating: "word ", count: 2_000)
        let long = try table("| a |\n|---|\n| \(cell) |")
        for size in [DynamicTypeSize.large, .accessibility5] {
            let metrics = MarkdownMetrics(size, legibility: nil)
            let shown = try XCTUnwrap(long.bounded(metrics))
            let layout = MarkdownTableLayout.make(shown, metrics, available: 276, viewport: 320)
            XCTAssertLessThanOrEqual((layout.heights.max() ?? 0) * 3, 16_384)
        }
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
        let full = self.layout(try table("| a |\n|---|\n| x |"), 300)
        XCTAssertEqual(layout.heights, full.heights)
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

    func testCopyKeepsCharactersMarkdownWouldRead() throws {
        for cell in [#"a \*b\* \_c\_ \`d\` \\ e"#, #"\[x\](y) \<b> \&amp; \~s\~"#, "https://x.y/a_b_c", "`a*b`", #"x@\*y\*"#, #"a://\_b\_"#, "a_b@x.yz"] {
            let table = try table("| h |\n|---|\n| \(cell) |")
            let copied = try self.table(table.plainText)
            XCTAssertEqual(copied.rows.map { $0.map(\.string) }, table.rows.map { $0.map(\.string) }, cell)
        }
        let table = try table("| h |\n|---|\n| x |")
        withOwnPasteboard { pasteboard in
            table.copy()
            XCTAssertEqual(pasteboard.string, "| h |\n| --- |\n| x |")
        }
    }

    func testCopyOfALongWordIsLinear() {
        for unit in ["a", "a@", "a.", "a@b.", "http", "www.", "_"] {
            let cell = MarkdownText(string: String(repeating: unit, count: 100_000 / unit.count))
            let table = MarkdownTable(alignments: [.unspecified], rows: [[cell]])
            let start = Date()
            XCTAssertGreaterThan(table.plainText.utf8.count, 90_000)
            XCTAssertLessThan(Date().timeIntervalSince(start), 2, unit)
        }
    }

    func testCopyEscapesNothingInsideAnAddress() throws {
        for (cell, copied) in [
            ("(https://x.y/a_b)", "(https://x.y/a_b)"), ("PR:https://x.y/a_b", "PR:https://x.y/a_b"),
            ("a_b@x.yz,", "a_b@x.yz,"), ("www.x.yz/a_b", "www.x.yz/a_b"),
            ("*(https://x.y/a_b", #"\*(https://x.y/a_b"#), ("a_b,c_d@x.yz*", #"a\_b,c_d@x.yz\*"#),
            ("https://x.y/a|b", #"https://x.y/a\|b"#), ("x@*y*", #"x@\*y\*"#), ("👩_b@x.yz", #"👩_b@x.yz"#),
        ] {
            let table = MarkdownTable(
                alignments: [.unspecified], rows: [[MarkdownText(string: cell)]])
            XCTAssertEqual(table.plainText, "| \(copied) |\n| --- |", cell)
        }
    }

    func testVoiceOverHearsColumnAndRowHeaders() throws {
        let table = try table("| Path | Right |\n|---|---|\n| /a | Read |\n|  | Write |")
        XCTAssertNil(table.label(row: 0, column: 1))
        XCTAssertEqual(table.label(row: 1, column: 0), "Path")
        XCTAssertEqual(table.label(row: 1, column: 1), "Right, /a")
        XCTAssertEqual(table.label(row: 2, column: 1), "Right")
        let views = host(MarkdownTableView(table: table, metrics: metrics, label: nil), width: 320)
        let elements = cells(views).flatMap(\.spokenElements)
        let read = try XCTUnwrap(elements.first { $0.accessibilityValue == "Read" })
        XCTAssertEqual(read.accessibilityLabel, "Right, /a")
        let header = try XCTUnwrap(elements.first { $0.accessibilityValue == "Right" })
        // A column's header is no heading, and is not in the Headings rotor.
        XCTAssertFalse(header.accessibilityTraits.contains(.header))
    }

    // MARK: - View

    private var windows: [UIWindow] = []

    /// The drawn cells of every table among `views`, in reading order.
    private func cells(_ views: [UIView]) -> [MarkdownTableCellText] {
        views.compactMap { $0 as? MarkdownTableCanvasView }.flatMap(\.cells)
    }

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
                let texts = cells(views)
                XCTAssertEqual(texts.map(\.string).filter { $0 == "transcript-row" }.count, 1)
                XCTAssertEqual(texts.count, 12)
                let scroll = try XCTUnwrap(views.compactMap { $0 as? UIScrollView }.first)
                XCTAssertEqual(scroll.bounds.width, width, accuracy: 0.5)
                XCTAssertEqual(scroll.contentSize.height, scroll.bounds.height, accuracy: 1)
                if width < 400 || size == .accessibility5 {
                    XCTAssertGreaterThan(scroll.contentSize.width, width + 20)
                } else {
                    XCTAssertEqual(scroll.contentSize.width, width, accuracy: 1)
                }
                for text in texts {
                    let geometry = text.geometry
                    geometry.layout.ensureLayout(for: geometry.container)
                    let used = geometry.layout.usedRect(for: geometry.container)
                    XCTAssertEqual(text.frame.height, used.height, accuracy: 1, text.string)
                    let frame = try XCTUnwrap(text.canvas).convert(text.frame, to: scroll)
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

    func testColumnLimitsFollowTheScreenAndNotTheTable() throws {
        let words = "one two three four five six seven eight nine"
        let table = try table("| a | b | c |\n|---|---|---|\n| \(words) | \(words) | \(words) |")
        func width(_ viewport: CGFloat) throws -> CGFloat {
            let view = MarkdownTableView(table: table, metrics: metrics, label: nil)
                .environment(\.markdownViewport, viewport)
            let views = host(view, width: 300)
            return try XCTUnwrap(
                views.compactMap { $0 as? UIScrollView }.first { !($0 is UITextView) }).contentSize.width
        }
        XCTAssertGreaterThan(try width(1_000), try width(320) + 20)
    }

    func testHeaderAndStripesAreDrawn() throws {
        let table = try table("| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |")
        let layout = layout(table, 276)
        let host = UIHostingController(rootView: MarkdownTableView(
            table: table, metrics: metrics, label: nil)
            .environment(\.markdownViewport, 320).frame(width: 276).background(Color.white))
        host.safeAreaRegions = []
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 276, height: layout.height + 44))
        window.windowScene = UIApplication.shared.connectedScenes.lazy
            .compactMap { $0 as? UIWindowScene }.first
        window.overrideUserInterfaceStyle = .light
        window.rootViewController = host
        window.isHidden = false
        windows.append(window)
        for _ in 0..<4 {
            host.view.layoutIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        }
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let image = UIGraphicsImageRenderer(bounds: window.bounds, format: format).image { _ in
            window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
        }
        let pixels = try XCTUnwrap(image.cgImage)
        var data = [UInt8](repeating: 0, count: pixels.width * pixels.height * 4)
        let context = try XCTUnwrap(CGContext(
            data: &data, width: pixels.width, height: pixels.height, bitsPerComponent: 8,
            bytesPerRow: pixels.width * 4, space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        context.draw(pixels, in: CGRect(x: 0, y: 0, width: pixels.width, height: pixels.height))
        var top: CGFloat = 0
        // In the padding of the first column, where there is no text.
        let greens = layout.heights.map { height -> Int in
            let y = Int(top + height / 2)
            top += height
            return Int(data[(y * pixels.width + 5) * 4 + 1])
        }
        XCTAssertLessThan(greens[0], greens[1] - 3, "header")
        XCTAssertLessThan(greens[2], greens[1] - 3, "stripe")
        XCTAssertEqual(greens[1], greens[3], accuracy: 1)
    }

    func testHeadersAreSemiboldAndQuotedCellsMuted() throws {
        let content = MarkdownMessage.contents([(0, "> | H |\n> |---|\n> | x |")])[0]
        let views = cells(host(MarkdownView(content: content), width: 320))
        func attributes(_ text: String) throws -> (UIFont, UIColor) {
            let view = try XCTUnwrap(views.first { $0.string == text }, text)
            let found = view.geometry.storage.attributes(at: 0, effectiveRange: nil)
            return (
                try XCTUnwrap(found[.font] as? UIFont),
                try XCTUnwrap(found[.foregroundColor] as? UIColor))
        }
        XCTAssertEqual(try attributes("H").0, .systemFont(ofSize: metrics.rem(14), weight: .semibold))
        XCTAssertEqual(try attributes("x").0, .systemFont(ofSize: metrics.rem(14), weight: .regular))
        XCTAssertEqual(try attributes("H").1, .label)
        XCTAssertEqual(try attributes("x").1, MarkdownColor.muted)
    }

    func testAlignment() throws {
        let content = MarkdownMessage.contents([
            (0, "| L | C | R | N |\n|:--|:-:|--:|---|\n| l | c | r | n |"),
        ])[0]
        let views = host(MarkdownView(content: content), width: 390)
        let shown = cells(views).suffix(4).map { cell -> NSTextAlignment in
            let style = cell.geometry.storage.attribute(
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
