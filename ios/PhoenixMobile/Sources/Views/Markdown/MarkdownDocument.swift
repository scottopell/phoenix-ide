import Foundation

/// Identity of a block within one message: which text content block it came
/// from and its position there. Never derived from content (REQ-IOS-010).
struct MarkdownBlockID: Hashable, Sendable {
    var content: Int
    var ordinal: Int
}

/// One selectable run of rendered text. `string` is exactly what a text view
/// shows: markers, task boxes and code info strings are drawn outside it.
struct MarkdownText: Equatable, Sendable {
    struct Style: OptionSet, Hashable, Sendable {
        let rawValue: Int
        static let emphasis = Style(rawValue: 1)
        static let strong = Style(rawValue: 2)
        static let code = Style(rawValue: 4)
        static let strikethrough = Style(rawValue: 8)
    }

    struct Span: Equatable, Sendable {
        /// UTF-16 range within `string`.
        var range: NSRange
        var style: Style
        var link: URL?
    }

    var string: String
    var spans: [Span] = []
    /// REQ-IOS-025 anchor index; nil when the text is empty.
    var blockIndex: Int?
}

enum MarkdownColumnAlignment: Equatable, Sendable {
    case leading, center, trailing
}

enum MarkdownContainer: Equatable, Sendable {
    case quote
    /// `startsItem` is true for the first block of the item, which carries
    /// the marker. `task` is nil for an ordinary item.
    case item(ordinal: Int?, startsItem: Bool, task: Bool?)
}

struct MarkdownTable: Equatable, Sendable {
    var alignments: [MarkdownColumnAlignment]
    /// Header first. Every row has one cell per column.
    var rows: [[MarkdownText]]
}

struct MarkdownBlock: Equatable, Identifiable, Sendable {
    enum Kind: Equatable, Sendable {
        case paragraph(MarkdownText)
        case heading(level: Int, MarkdownText)
        case code(language: String?, MarkdownText)
        case table(MarkdownTable)
        case source(MarkdownText)
        case rule
    }

    var id: MarkdownBlockID
    var kind: Kind
    /// Outermost first.
    var containers: [MarkdownContainer]

    var texts: [MarkdownText] {
        switch kind {
        case .paragraph(let text), .heading(_, let text), .code(_, let text), .source(let text):
            [text]
        case .table(let table):
            table.rows.flatMap { $0 }
        case .rule:
            []
        }
    }
}

/// The blocks of one text content block, from one Foundation full parse.
/// Anything that parse would drop is kept as a visible source block.
struct MarkdownDocument: Equatable, Sendable {
    var blocks: [MarkdownBlock]
    var nextBlockIndex: Int

    /// Documents for every text content block of a message, keyed by the
    /// block's position in the content array. `blockIndex` runs across them.
    static func message(_ contents: [(ordinal: Int, source: String)]) -> [MarkdownDocument] {
        var next = 0
        return contents.map { content in
            let document = parse(
                content.source, content: content.ordinal, firstBlockIndex: next)
            next = document.nextBlockIndex
            return document
        }
    }

    static func parse(
        _ source: String, content: Int = 0, firstBlockIndex: Int = 0
    ) -> MarkdownDocument {
        let normalized = source
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        guard !normalized.allSatisfy(\.isWhitespace) else {
            return MarkdownDocument(blocks: [], nextBlockIndex: firstBlockIndex)
        }
        var builder = MarkdownBuilder(source: normalized)
        var drafts = builder.build()
            ?? [MarkdownDraft(kind: .source(MarkdownText(string: normalized)), path: [], lines: nil)]
        MarkdownBuilder.markItems(&drafts, lines: builder.lines)

        var next = firstBlockIndex
        func numbered(_ text: MarkdownText) -> MarkdownText {
            guard !text.string.isEmpty else { return text }
            var text = text
            text.blockIndex = next
            next += 1
            return text
        }
        let blocks = drafts.enumerated().map { ordinal, draft in
            let kind: MarkdownBlock.Kind = switch draft.kind {
            case .paragraph(let text): .paragraph(numbered(text))
            case .heading(let level, let text): .heading(level: level, numbered(text))
            case .code(let language, let text): .code(language: language, numbered(text))
            case .source(let text): .source(numbered(text))
            case .table(let table):
                .table(MarkdownTable(
                    alignments: table.alignments,
                    rows: table.rows.map { $0.map(numbered) }))
            case .rule: .rule
            }
            return MarkdownBlock(
                id: MarkdownBlockID(content: content, ordinal: ordinal),
                kind: kind,
                containers: draft.containers)
        }
        return MarkdownDocument(blocks: blocks, nextBlockIndex: next)
    }
}

enum MarkdownLinkPolicy {
    /// Only absolute web and mail URLs become links (REQ-IOS-010).
    static func allowed(_ url: URL?) -> URL? {
        guard let url, let scheme = url.scheme?.lowercased() else { return nil }
        switch scheme {
        case "http", "https":
            return url.host?.isEmpty == false ? url : nil
        case "mailto":
            return url
        default:
            return nil
        }
    }
}

/// A container on the path to a block, with the identity Foundation gave it.
struct MarkdownPathComponent: Equatable {
    var identity: Int
    var isQuote: Bool
    var ordinal: Int?
}

struct MarkdownDraft {
    var kind: MarkdownBlock.Kind
    var path: [MarkdownPathComponent]
    /// One-based source lines, when the parser reported them.
    var lines: ClosedRange<Int>?
    var containers: [MarkdownContainer] = []
}

struct MarkdownBuilder {
    let source: String
    let lines: [String]
    /// Lines that look like reference definitions, with their label.
    private let definitionLines: [Int: String]
    private let footnoteLabels: [String]
    /// Every other line, for deciding whether a definition is used.
    private let referenceText: String

    init(source: String) {
        self.source = source
        lines = source.components(separatedBy: "\n")
        let definitions = Self.definitions(in: lines)
        definitionLines = definitions
        footnoteLabels = definitions.values.compactMap {
            $0.hasPrefix("^") ? String($0.dropFirst()) : nil
        }
        referenceText = definitions.isEmpty
            ? ""
            : Self.normalizedLabel(
                lines.enumerated().lazy
                    .filter { definitions[$0.offset + 1] == nil }
                    .map(\.element).joined(separator: "\n"))
    }

    private struct Run {
        var text: String
        var intent: [PresentationIntent.IntentType]
        var inline: InlinePresentationIntent
        var link: URL?
        var image: URL?
        var lines: ClosedRange<Int>?
    }

    mutating func build() -> [MarkdownDraft]? {
        guard let parsed = try? AttributedString(
            markdown: source,
            options: .init(
                interpretedSyntax: .full,
                appliesSourcePositionAttributes: true))
        else { return nil }

        let runs = parsed.runs.map { run in
            Run(
                text: String(parsed[run.range].characters),
                intent: run.presentationIntent?.components ?? [],
                inline: run.inlinePresentationIntent ?? [],
                link: run.link,
                image: run.imageURL,
                lines: run.markdownSourcePosition.flatMap {
                    $0.startLine >= 1 && $0.startLine <= $0.endLine
                        ? $0.startLine...$0.endLine : nil
                })
        }

        var groups: [[Run]] = []
        var keys: [Int?] = []
        for run in runs {
            let key = Self.groupKey(run)
            if let key, keys.last == .some(key), groups.last?.first?.inline.contains(.blockHTML) == false {
                groups[groups.count - 1].append(run)
            } else {
                groups.append([run])
                keys.append(key)
            }
        }
        let drafts = groups.compactMap(draft(from:))
        return insertingLostLines(into: drafts)
    }

    /// Runs of one block share a key; nil never groups.
    private static func groupKey(_ run: Run) -> Int? {
        if run.inline.contains(.blockHTML) { return nil }
        for component in run.intent {
            if case .table = component.kind { return component.identity }
        }
        return run.intent.first?.identity
    }

    private func draft(from runs: [Run]) -> MarkdownDraft? {
        guard let first = runs.first else { return nil }
        let path = first.intent.reversed().compactMap { component -> MarkdownPathComponent? in
            switch component.kind {
            case .blockQuote:
                MarkdownPathComponent(identity: component.identity, isQuote: true)
            case .listItem(let ordinal):
                MarkdownPathComponent(
                    identity: component.identity,
                    isQuote: false,
                    ordinal: Self.isOrdered(component, in: first.intent) ? ordinal : nil)
            default:
                nil
            }
        }
        let ranges = runs.compactMap(\.lines)
        let span: ClosedRange<Int>? = ranges.isEmpty
            ? nil
            : (ranges.map(\.lowerBound).min() ?? 1)...(ranges.map(\.upperBound).max() ?? 1)
        func make(_ kind: MarkdownBlock.Kind, _ lines: ClosedRange<Int>? = span) -> MarkdownDraft {
            MarkdownDraft(kind: kind, path: path, lines: lines)
        }

        if first.inline.contains(.blockHTML) {
            return make(.source(MarkdownText(string: Self.droppingOneNewline(first.text))))
        }
        for component in first.intent {
            if case .table(let columns) = component.kind {
                return table(runs, columns: columns, span: span, make: { make($0, $1) })
            }
        }
        switch first.intent.first?.kind {
        case .thematicBreak:
            return make(.rule, nil)
        case .codeBlock(let hint):
            let text = runs.map(\.text).joined()
            return make(.code(
                language: hint.flatMap { $0.isEmpty ? nil : $0 },
                MarkdownText(string: Self.droppingOneNewline(text))))
        case .header(let level):
            if let span, mustStaySource(span) { return make(.source(sourceText(span))) }
            return make(.heading(level: level, Self.text(from: runs)))
        default:
            if let span, mustStaySource(span) { return make(.source(sourceText(span))) }
            return make(.paragraph(Self.text(from: runs)))
        }
    }

    private static func isOrdered(
        _ item: PresentationIntent.IntentType, in intent: [PresentationIntent.IntentType]
    ) -> Bool {
        guard let index = intent.firstIndex(where: { $0.identity == item.identity }),
              intent.indices.contains(index + 1)
        else { return false }
        if case .orderedList = intent[index + 1].kind { return true }
        return false
    }

    private static func droppingOneNewline(_ text: String) -> String {
        text.hasSuffix("\n") ? String(text.dropLast()) : text
    }

    private static func text(from runs: [Run]) -> MarkdownText {
        var result = MarkdownText(string: "")
        for run in runs {
            var string = run.text
            if run.image != nil {
                string = string.replacingOccurrences(of: "\u{FFFC}", with: "")
                if string.isEmpty { string = "Image" }
            }
            var style: MarkdownText.Style = []
            if run.inline.contains(.emphasized) { style.insert(.emphasis) }
            if run.inline.contains(.stronglyEmphasized) { style.insert(.strong) }
            if run.inline.contains(.code) { style.insert(.code) }
            if run.inline.contains(.strikethrough) { style.insert(.strikethrough) }
            let link = MarkdownLinkPolicy.allowed(run.link ?? run.image)
            let start = result.string.utf16.count
            result.string += string
            if !style.isEmpty || link != nil {
                result.spans.append(.init(
                    range: NSRange(location: start, length: string.utf16.count),
                    style: style,
                    link: link))
            }
        }
        return result
    }

    private func table(
        _ runs: [Run],
        columns: [PresentationIntent.TableColumn],
        span: ClosedRange<Int>?,
        make: (MarkdownBlock.Kind, ClosedRange<Int>?) -> MarkdownDraft
    ) -> MarkdownDraft {
        if let span {
            let whole = tableLines(around: span)
            let loses = whole.contains { Self.cellCount(lines[$0 - 1]) > columns.count }
            if loses || mustStaySource(whole) {
                return make(.source(sourceText(whole)), whole)
            }
        }
        var cells: [Int: [Int: [Run]]] = [:]
        var lastRow = 0
        for run in runs {
            var row = 0, column = 0
            for component in run.intent {
                switch component.kind {
                case .tableCell(let index): column = index
                case .tableRow(let index): row = index
                default: break
                }
            }
            lastRow = max(lastRow, row)
            cells[row, default: [:]][column, default: []].append(run)
        }
        return make(
            .table(MarkdownTable(
                alignments: columns.map {
                    switch $0.alignment {
                    case .left: .leading
                    case .center: .center
                    case .right: .trailing
                    @unknown default: .leading
                    }
                },
                rows: (0...lastRow).map { row in
                    columns.indices.map { Self.text(from: cells[row]?[$0] ?? []) }
                })),
            span)
    }

    /// The table's contiguous source lines, including its delimiter row and
    /// rows whose cells are all empty.
    private func tableLines(around span: ClosedRange<Int>) -> ClosedRange<Int> {
        func isTableLine(_ line: Int) -> Bool {
            lines.indices.contains(line - 1) && lines[line - 1].contains("|")
        }
        var lower = span.lowerBound, upper = span.upperBound
        while Self.isDelimiterRow(line(lower)) || (!hasDelimiter(lower...upper) && isTableLine(lower - 1)) {
            guard isTableLine(lower - 1) else { break }
            lower -= 1
        }
        while isTableLine(upper + 1) { upper += 1 }
        return lower...upper
    }

    private func line(_ number: Int) -> String {
        lines.indices.contains(number - 1) ? lines[number - 1] : ""
    }

    private func hasDelimiter(_ range: ClosedRange<Int>) -> Bool {
        range.contains { Self.isDelimiterRow(line($0)) }
    }

    private static func isDelimiterRow(_ line: String) -> Bool {
        line.range(of: #"^[\s>]*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$"#, options: .regularExpression) != nil
    }

    static func cellCount(_ line: String) -> Int {
        var body = line.replacingOccurrences(
            of: #"^[\s>]*(?:(?:[-*+]|\d{1,9}[.)])\s+)*"#, with: "", options: .regularExpression)
        while body.last?.isWhitespace == true { body.removeLast() }
        if body.hasPrefix("|") { body.removeFirst() }
        var count = 1, escaped = false, trailing = false
        for character in body {
            trailing = false
            if escaped { escaped = false; continue }
            if character == "\\" { escaped = true; continue }
            if character == "|" { count += 1; trailing = true }
        }
        return trailing ? count - 1 : count
    }

    private func sourceText(_ range: ClosedRange<Int>) -> MarkdownText {
        MarkdownText(string: range.map(line).joined(separator: "\n"))
    }

    // MARK: - Structures Foundation would lose

    /// Extended attributes and footnote references are consumed by the parser
    /// without a rendering, so their whole block stays source.
    private func mustStaySource(_ range: ClosedRange<Int>) -> Bool {
        let text = range.map(line).joined(separator: "\n")
            .replacingOccurrences(of: #"(`+)[^`][\s\S]*?\1"#, with: "", options: .regularExpression)
        if text.range(of: #"\^\[[^\]]*\]\("#, options: .regularExpression) != nil { return true }
        return footnoteLabels.contains { text.contains("[^\($0)]") }
    }

    private static func definitions(in lines: [String]) -> [Int: String] {
        var result: [Int: String] = [:]
        for (index, text) in lines.enumerated() {
            guard let match = text.range(
                of: #"^[\s>]*\[(?:[^\[\]\\]|\\.)+\]:"#, options: .regularExpression)
            else { continue }
            let label = text[match].drop { $0 != "[" }.dropFirst().dropLast(2)
            result[index + 1] = String(label)
        }
        return result
    }

    private func isUsed(_ label: String) -> Bool {
        !label.hasPrefix("^") && referenceText.contains("[\(Self.normalizedLabel(label))]")
    }

    private static func normalizedLabel(_ text: String) -> String {
        text.lowercased()
            .replacingOccurrences(of: #"\s+"#, with: " ", options: .regularExpression)
    }

    private func insertingLostLines(into drafts: [MarkdownDraft]) -> [MarkdownDraft] {
        var covered = Set<Int>()
        for draft in drafts {
            guard let range = draft.lines else { continue }
            if case .table = draft.kind { covered.formUnion(tableLines(around: range)) }
            covered.formUnion(range)
        }
        let definitions = definitionLines
        var lost: [ClosedRange<Int>] = []
        var definition: Int?
        for number in 1...max(lines.count, 1) where !covered.contains(number) {
            let text = line(number)
            if let label = definitions[number] {
                definition = isUsed(label) ? nil : number
                if definition == nil { continue }
            } else if definition == nil, definitions[number - 1] != nil,
                      Self.continuesDefinition(text) {
                continue
            } else if Self.isIgnorable(text) {
                definition = nil
                continue
            }
            if let last = lost.last, last.upperBound == number - 1 {
                lost[lost.count - 1] = last.lowerBound...number
            } else {
                lost.append(number...number)
            }
        }
        var result = drafts
        for range in lost.reversed() {
            let index = result.firstIndex { ($0.lines?.lowerBound ?? 0) > range.upperBound }
                ?? result.count
            result.insert(
                MarkdownDraft(kind: .source(sourceText(range)), path: [], lines: range), at: index)
        }
        return result
    }

    private static func continuesDefinition(_ text: String) -> Bool {
        text.range(of: #"^\s*(?:["'(].*["')]|<?\S+>?)\s*$"#, options: .regularExpression) != nil
    }

    /// Uncovered lines that carry no text: blanks, rules, delimiter rows,
    /// setext underlines and bare markers. A fence is not one of them.
    private static func isIgnorable(_ text: String) -> Bool {
        if text.range(of: #"^[\s>]*(?:```|~~~)"#, options: .regularExpression) != nil { return false }
        return text.range(
            of: #"^[\s>]*(?:(?:[-*+]|\d{1,9}[.)])\s*)*[\s>|:=\-*_+#]*$"#,
            options: .regularExpression) != nil
    }

    // MARK: - List items

    static func markItems(_ drafts: inout [MarkdownDraft], lines: [String]) {
        var started = Set<Int>()
        var tasks: [Int: Bool] = [:]
        for index in drafts.indices {
            let path = drafts[index].path
            for component in path where !component.isQuote {
                guard !started.contains(component.identity) else { continue }
                if component == path.last(where: { !$0.isQuote }),
                   let range = drafts[index].lines,
                   let done = takeTaskMarker(
                       &drafts[index].kind,
                       line: lines.indices.contains(range.lowerBound - 1)
                           ? lines[range.lowerBound - 1] : "")
                {
                    tasks[component.identity] = done
                }
            }
            drafts[index].containers = path.map { component in
                component.isQuote
                    ? .quote
                    : .item(
                        ordinal: component.ordinal,
                        startsItem: !started.contains(component.identity),
                        task: tasks[component.identity])
            }
            started.formUnion(path.lazy.filter { !$0.isQuote }.map(\.identity))
        }
    }

    /// Removes a leading `[ ] ` from an item's own text when the source line
    /// really has an unescaped task marker there.
    private static func takeTaskMarker(_ kind: inout MarkdownBlock.Kind, line: String) -> Bool? {
        guard case .paragraph(var text) = kind,
              ["[ ] ", "[x] ", "[X] "].contains(String(text.string.prefix(4))),
              line.range(
                  of: #"^[\s>]*(?:(?:[-*+]|\d{1,9}[.)])\s+)+\[[ xX]\]\s"#,
                  options: .regularExpression) != nil,
              text.spans.allSatisfy({ $0.range.location >= 4 })
        else { return nil }
        let done = text.string.dropFirst().first != " "
        text.string = String(text.string.dropFirst(4))
        text.spans = text.spans.map {
            var span = $0
            span.range.location -= 4
            return span
        }
        kind = .paragraph(text)
        return done
    }
}
