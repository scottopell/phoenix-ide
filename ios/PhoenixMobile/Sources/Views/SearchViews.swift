import SwiftUI

/// The text-search tools: `search` (regex over files), `keyword_search` (files picked
/// for a question) and `tool_search` (tools found for a query).
enum SearchTool: Equatable {
    case search
    case keywordSearch
    case toolSearch

    /// What a call asked for, on one line: as the web's tool input display shows it.
    static func query(_ tool: SearchTool, input: JSONValue?) -> String {
        switch tool {
        case .search:
            var line = "\"\(input?["pattern"]?.stringValue ?? "")\""
            if let path = input?["path"]?.stringValue, !path.isEmpty { line += " in \(path)" }
            if let include = input?["include"]?.stringValue, !include.isEmpty { line += " (\(include))" }
            return line
        case .keywordSearch:
            let query = "\"\(input?["query"]?.stringValue ?? "")\""
            let terms = input?["search_terms"]?.arrayValue?.compactMap(\.stringValue) ?? []
            guard !terms.isEmpty else { return query }
            return "\(query) [\(terms.prefix(3).joined(separator: ", "))\(terms.count > 3 ? "..." : "")]"
        case .toolSearch:
            return "\"\(input?["query"]?.stringValue ?? "")\""
        }
    }
}

/// A search tool's result, read as the web reads it. Bracketed lines are notes the
/// tool adds, such as a cap on the results.
enum SearchResult: Equatable {
    struct Group: Equatable {
        let path: String
        var hits: [(line: Int, content: String)]

        static func == (lhs: Group, rhs: Group) -> Bool {
            lhs.path == rhs.path && lhs.hits.map(\.line) == rhs.hits.map(\.line)
                && lhs.hits.map(\.content) == rhs.hits.map(\.content)
        }
    }

    /// `search`: hits by file, in the order found.
    case matches([Group], notes: [String])
    /// `keyword_search`: each relevant file and why.
    case files([(path: String, why: String)], notes: [String])
    /// `keyword_search` when its filter was unavailable: what ripgrep found.
    case raw(String, notes: [String])
    /// `tool_search`: the tools found.
    case tools([String])
    case none(notes: [String])

    static func == (lhs: SearchResult, rhs: SearchResult) -> Bool {
        switch (lhs, rhs) {
        case let (.matches(a, n), .matches(b, m)): return a == b && n == m
        case let (.files(a, n), .files(b, m)):
            return a.map(\.path) == b.map(\.path) && a.map(\.why) == b.map(\.why) && n == m
        case let (.raw(a, n), .raw(b, m)): return a == b && n == m
        case let (.tools(a), .tools(b)): return a == b
        case let (.none(n), .none(m)): return n == m
        default: return false
        }
    }

    /// Nil when the text is not shaped as the tool's result: it is shown as it is.
    init?(_ tool: SearchTool, text: String) {
        switch tool {
        case .search: self.init(search: text)
        case .keywordSearch: self.init(keywordSearch: text)
        case .toolSearch: self.init(toolSearch: text)
        }
    }

    private init?(search text: String) {
        if text.trimmingCharacters(in: .whitespacesAndNewlines) == "No matches found." {
            self = .none(notes: [])
            return
        }
        var groups: [Group] = []
        var groupOfPath: [String: Int] = [:]
        var notes: [String] = []
        var unread = false
        for line in text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).map(String.init) {
            guard !line.trimmingCharacters(in: .whitespaces).isEmpty else { continue }
            // A hit first: a file's path may start with "[" and its line end with "]".
            if let hit = Self.hit(line) {
                if let index = groupOfPath[hit.path] {
                    groups[index].hits.append((hit.line, hit.content))
                } else {
                    groupOfPath[hit.path] = groups.count
                    groups.append(Group(path: hit.path, hits: [(hit.line, hit.content)]))
                }
            } else if line.hasPrefix("["), line.trimmingCharacters(in: .whitespaces).hasSuffix("]") {
                notes.append(Self.note(line))
            } else {
                notes.append(line)
                unread = true
            }
        }
        // Only the tool's own notes may stand without a match, as when its walk was cut short.
        if groups.isEmpty, unread || notes.isEmpty { return nil }
        self = groups.isEmpty ? .none(notes: notes) : .matches(groups, notes: notes)
    }

    private init?(keywordSearch text: String) {
        var notes: [String] = []
        var lines: [String] = []
        for raw in text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).map(String.init) {
            let line = raw.trimmingCharacters(in: .whitespaces)
            guard !line.isEmpty else { continue }
            // A ripgrep line first: a file's path may start with "[" and its line end with "]".
            if line.hasPrefix("["), line.hasSuffix("]"), !Self.isRipgrepLine(raw) {
                notes.append(Self.note(line))
            } else {
                lines.append(raw)
            }
        }
        let content = lines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        if content.isEmpty || content == "No matches found for the given search terms."
            || content.hasPrefix("No relevant files found")
        {
            self = .none(notes: notes)
            return
        }
        let ripgrepShaped = lines.filter { $0 == "--" || Self.isRipgrepLine($0) }.count
        // Short raw output too: a context line such as `a.swift-1-let x: Int` must not
        // pass for a file and its reason.
        if Double(ripgrepShaped) / Double(lines.count) > 0.25 {
            self = .raw(lines.joined(separator: "\n"), notes: notes)
            return
        }
        let files = lines.compactMap(Self.file)
        guard !files.isEmpty else { return nil }
        self = .files(files, notes: notes)
    }

    private init?(toolSearch text: String) {
        guard let data = text.data(using: .utf8),
              let value = try? JSONDecoder().decode(JSONValue.self, from: data),
              let names = value["tools"]?.arrayValue?.map(\.stringValue),
              !names.contains(nil)
        else { return nil }
        let tools = names.compactMap { $0 }
        self = tools.isEmpty ? .none(notes: []) : .tools(tools)
    }

    private static func note(_ line: String) -> String {
        String(line.trimmingCharacters(in: .whitespaces).dropFirst().dropLast()).trimmingCharacters(in: .whitespaces)
    }

    /// `path:line: content`, the path the shortest prefix that is followed by a number.
    private static func hit(_ line: String) -> (path: String, line: Int, content: String)? {
        var searchStart = line.startIndex
        while let colon = line[searchStart...].firstIndex(of: ":") {
            guard colon > line.startIndex else { return nil }
            let afterColon = line.index(after: colon)
            let digits = line[afterColon...].prefix(while: \.isASCIIDigitCharacter)
            if !digits.isEmpty, let number = Int(digits) {
                let end = line.index(afterColon, offsetBy: digits.count)
                if end < line.endIndex, line[end] == ":" {
                    var content = line[line.index(after: end)...]
                    if content.first == " " { content = content.dropFirst() }
                    return (String(line[..<colon]), number, String(content))
                }
            }
            searchStart = afterColon
        }
        return nil
    }

    /// `path: why`, as the web's `/^([^:\s][^:]*?):\s+(.+)$/`.
    private static func file(_ line: String) -> (path: String, why: String)? {
        guard let first = line.first, !first.isWhitespace, first != ":",
              let colon = line.firstIndex(of: ":")
        else { return nil }
        let path = line[..<colon]
        let rest = line[line.index(after: colon)...]
        guard rest.first?.isWhitespace == true else { return nil }
        let why = rest.trimmingCharacters(in: .whitespaces)
        guard !why.isEmpty else { return nil }
        return (path.trimmingCharacters(in: .whitespaces), why)
    }

    /// As the web's `/^[^\s].*?[-:]\d+[-:]/`.
    private static func isRipgrepLine(_ line: String) -> Bool {
        guard let first = line.first, !first.isWhitespace else { return false }
        let characters = Array(line.dropFirst())
        var index = 0
        while index < characters.count {
            if characters[index] == "-" || characters[index] == ":" {
                var end = index + 1
                while end < characters.count, characters[end].isASCIIDigitCharacter { end += 1 }
                if end > index + 1, end < characters.count, characters[end] == "-" || characters[end] == ":" { return true }
            }
            index += 1
        }
        return false
    }

    /// "12 matches in 3 files", "2 relevant files", "3 tools".
    var summary: String {
        func count(_ n: Int, _ one: String, _ many: String) -> String { "\(n) \(n == 1 ? one : many)" }
        switch self {
        case .matches(let groups, _):
            let hits = groups.reduce(0) { $0 + $1.hits.count }
            return "\(count(hits, "match", "matches")) in \(count(groups.count, "file", "files"))"
        case .files(let files, _): return count(files.count, "relevant file", "relevant files")
        case .raw: return "raw ripgrep results"
        case .tools(let tools): return count(tools.count, "tool", "tools")
        case .none: return "no matches"
        }
    }

    var notes: [String] {
        switch self {
        case .matches(_, let notes), .files(_, let notes), .raw(_, let notes), .none(let notes): return notes
        case .tools: return []
        }
    }

    /// The lines the card lists, one per row.
    var rows: [SearchRow] {
        switch self {
        case .matches(let groups, _):
            return groups.flatMap { group in
                [SearchRow.heading(group.path)] + group.hits.map { SearchRow.line(number: $0.line, text: $0.content) }
            }
        case .files(let files, _): return files.flatMap { [SearchRow.heading($0.path), .text($0.why)] }
        case .raw(let text, _): return text.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).map { .code(String($0)) }
        case .tools(let tools): return tools.map(SearchRow.code)
        case .none: return []
        }
    }
}

enum SearchRow: Hashable {
    case heading(String)
    case line(number: Int, text: String)
    case text(String)
    case code(String)
}

private extension Character {
    var isASCIIDigitCharacter: Bool { isASCII && isNumber }
}

/// A search call: the tool and what it was asked to find.
struct SearchUseCard: View {
    let tool: SearchTool
    let block: JSONValue

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Image(systemName: tool == .toolSearch ? "wrench.and.screwdriver" : "magnifyingglass")
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(block["name"]?.stringValue ?? "search")
                .font(.caption.monospaced().bold())
            Text(SearchTool.query(tool, input: block["input"]))
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(2)
                .toolTextSelectable(SearchTool.query(tool, input: block["input"]))
            Spacer(minLength: 0)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("tool.search.use")
    }
}

/// A search result: how much was found, then what, collapsed past a few rows.
struct SearchResultCard: View {
    let result: SearchResult
    @RowOpen("searchResult") private var expanded: Bool

    static let collapsedRows = 8

    var body: some View {
        let rows = result.rows
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                Text(result.summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer(minLength: 4)
                if !rows.isEmpty {
                    ToolCopyButton(label: "Copy the results", text: Self.plain(rows))
                }
            }
            if case .raw = result {
                Text("Raw ripgrep results: the filter was unavailable.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            if !rows.isEmpty {
                let shown = Self.budgeted(expanded ? rows : Self.collapsed(rows))
                ScrollView(.horizontal, showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(Array(shown.enumerated()), id: \.offset) { _, row in
                            rowView(row)
                        }
                    }
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(6)
                }
                .background(Color(.secondarySystemBackground))
                .clipShape(RoundedRectangle(cornerRadius: 6))
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(Self.plain(shown, cut: true))
                if Self.budgeted(rows).count < rows.count {
                    Text("Longer than this card shows: copy the results for all of it.")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                if rows.count > Self.collapsedRows {
                    Button(expanded ? "Show less" : "Show all \(rows.count) lines") {
                        withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                    }
                    .font(.caption)
                    .frame(minHeight: 44)
                    .accessibilityIdentifier("tool.search.expand")
                }
            }
            ForEach(result.notes, id: \.self) { note in
                Text(note)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.search.result")
    }

    /// What a row draws of a line: a minified file's line can be megabytes long. The
    /// whole of it is copied.
    static let shownCharacters = 300
    /// What a card draws in all: as the generic card's bound.
    static let cardCharacters = 8_000
    /// What a row costs besides its text: its line number, its spacing.
    static let rowOverhead = 16

    static func shown(_ text: String) -> String {
        // `prefix` reads only what it keeps: a megabyte line is not walked to be counted.
        let head = text.prefix(shownCharacters + 1)
        return head.count > shownCharacters ? String(head.prefix(shownCharacters)) + "…" : text
    }

    /// The rows drawn: each line cut, and no more of them than the card's total allows.
    static func budgeted(_ rows: [SearchRow]) -> [SearchRow] {
        var left = cardCharacters
        var kept: [SearchRow] = []
        for row in rows {
            // A row costs its text and what it draws besides: an empty line is not free.
            let cost: Int
            switch row {
            case .heading(let text), .line(_, let text), .text(let text), .code(let text):
                cost = rowOverhead + min(text.utf16.count, shownCharacters + 1)
            }
            guard left - cost >= 0 || kept.isEmpty else { break }
            left -= cost
            kept.append(row)
        }
        return kept
    }

    @ViewBuilder
    private func rowView(_ row: SearchRow) -> some View {
        switch row {
        case .heading(let path):
            Text(Self.shown(path))
                .font(.caption.monospaced().weight(.semibold))
                .padding(.top, 2)
        case .line(let number, let text):
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(String(number))
                    .foregroundStyle(.tertiary)
                    .frame(minWidth: 28, alignment: .trailing)
                Text(text.isEmpty ? " " : Self.shown(text))
            }
            .font(.caption.monospaced())
        case .text(let text):
            Text(Self.shown(text))
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: 320, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
        case .code(let text):
            Text(text.isEmpty ? " " : Self.shown(text))
                .font(.caption.monospaced())
        }
    }

    /// The first rows, never ending on a heading whose lines are cut.
    static func collapsed(_ rows: [SearchRow]) -> [SearchRow] {
        var shown = Array(rows.prefix(collapsedRows))
        if shown.count < rows.count, case .heading = shown.last { shown.removeLast() }
        return shown
    }

    static func plain(_ rows: [SearchRow], cut: Bool = false) -> String {
        let fit = { (text: String) in cut ? shown(text) : text }
        return rows.map { row in
            switch row {
            case .heading(let path): return path
            case .line(let number, let text): return "\(number): \(fit(text))"
            case .text(let text), .code(let text): return fit(text)
            }
        }.joined(separator: "\n")
    }
}
