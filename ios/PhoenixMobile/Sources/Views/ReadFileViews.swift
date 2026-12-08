import SwiftUI

/// A `read_file` result's display data (`ReadFileTool`): what was asked for and what
/// came back.
struct ReadFileDisplay: Decodable, Equatable {
    let type: String
    let path: String
    let requested_offset: Int
    let requested_limit: Int
    let returned_start_line: Int?
    let returned_end_line: Int?
    let returned_line_count: Int
    let total_line_count: Int
    let remaining_line_count: Int
    /// Whether the web can open the whole file in its viewer; iOS has none.
    let viewer_available: Bool

    /// Nil when the data is not a `read_file` result's, or its counts are not.
    init?(_ value: JSONValue?) {
        guard let value, let data = try? JSONEncoder().encode(value),
              let decoded = try? JSONDecoder().decode(ReadFileDisplay.self, from: data),
              decoded.type == "read_file",
              [decoded.requested_offset, decoded.requested_limit, decoded.returned_line_count,
               decoded.total_line_count, decoded.remaining_line_count].allSatisfy({ $0 >= 0 }),
              (decoded.returned_start_line ?? 1) > 0, (decoded.returned_end_line ?? 1) > 0
        else { return nil }
        self = decoded
    }
}

/// A `read_file` result's text: `<number>\t<line>` for each line read, and notes
/// such as how many more lines there are.
struct ReadFileText: Equatable {
    struct Line: Equatable, Identifiable {
        let number: Int
        let text: String
        var id: Int { number }
    }

    /// At most this many lines are drawn; the tool returns up to its limit.
    static let lineBound = 2_000

    let lines: [Line]
    let notes: [String]
    /// Lines the tool returned past the bound, not drawn.
    let omitted: Int

    /// The lines kept, as the file has them, without their numbers.
    var contents: String { lines.map(\.text).joined(separator: "\n") }

    init(_ text: String) {
        var lines: [Line] = []
        var notes: [String] = []
        var omitted = 0
        for raw in text.split(separator: "\n", omittingEmptySubsequences: false) {
            let row = String(raw)
            guard !row.trimmingCharacters(in: .whitespaces).isEmpty else { continue }
            if let tab = row.firstIndex(of: "\t"),
               let number = Int(row[..<tab].trimmingCharacters(in: .whitespaces)),
               number > 0
            {
                if lines.count < Self.lineBound {
                    lines.append(Line(number: number, text: String(row[row.index(after: tab)...])))
                } else {
                    omitted += 1
                }
            } else if row != "(empty file)" {
                notes.append(row)
            }
        }
        self.lines = lines
        self.notes = notes
        self.omitted = omitted
    }
}

/// A `read_file` result: the file, which of its lines were read, and those lines,
/// numbered, collapsed when long.
struct ReadFileResultCard: View {
    let display: ReadFileDisplay
    let text: ReadFileText
    @State private var expanded = false
    @State private var width: CGFloat = 0

    static let collapsedLines = 20

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            header
            if display.total_line_count == 0 {
                Text("Empty file")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else if display.returned_line_count == 0 || text.lines.isEmpty {
                Text("No lines in the requested range; the file has \(display.total_line_count) lines.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                let shown = expanded ? text.lines : Array(text.lines.prefix(Self.collapsedLines))
                let digits = String(text.lines.last?.number ?? 0).count
                ScrollView(.horizontal, showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(shown) { line in
                            HStack(alignment: .firstTextBaseline, spacing: 8) {
                                Text(String(line.number))
                                    .foregroundStyle(.tertiary)
                                    .frame(width: CGFloat(digits) * 8, alignment: .trailing)
                                Text(line.text.isEmpty ? " " : line.text)
                                    .textSelection(.enabled)
                            }
                            .font(.caption.monospaced())
                            .padding(.horizontal, 6)
                            .frame(minWidth: width, alignment: .leading)
                        }
                    }
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(.vertical, 4)
                }
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
                .background(Color(.secondarySystemBackground))
                .clipShape(RoundedRectangle(cornerRadius: 6))
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(shown.map { "\($0.number): \($0.text)" }.joined(separator: "\n"))
                if text.lines.count > Self.collapsedLines {
                    Button(expanded ? "Show less" : "Show all \(text.lines.count) lines") {
                        withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                    }
                    .font(.caption)
                    .frame(minHeight: 44)
                    .accessibilityIdentifier("tool.readFile.expand")
                }
            }
            if text.omitted > 0 {
                Text("\(text.omitted) more lines were returned and are not shown here.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier("tool.readFile.omitted")
            }
            ForEach(text.notes, id: \.self) { note in
                Text(note)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.readFile.result")
    }

    private var header: some View {
        HStack(spacing: 6) {
            Image(systemName: "doc.text")
                .foregroundStyle(.secondary)
            Text(display.path)
                .font(.caption.monospaced())
                .lineLimit(1)
                .truncationMode(.head)
            Spacer(minLength: 4)
            Text(summary)
                .font(.caption2)
                .foregroundStyle(.secondary)
            if !text.lines.isEmpty {
                Button {
                    Clipboard.pasteboard.string = text.contents
                } label: {
                    Image(systemName: "doc.on.doc")
                        .frame(minWidth: 44, minHeight: 44)
                }
                .buttonStyle(.borderless)
                .accessibilityLabel("Copy the lines read")
                .accessibilityIdentifier("tool.readFile.copy")
            }
        }
    }

    /// "12 lines · 1–12 of 40", or of a single line, "line 7 of 40".
    private var summary: String {
        guard display.total_line_count > 0, display.returned_line_count > 0,
              let start = display.returned_start_line, let end = display.returned_end_line
        else { return "\(display.total_line_count) lines" }
        if start == end { return "line \(start) of \(display.total_line_count)" }
        return "\(display.returned_line_count) lines · \(start)–\(end) of \(display.total_line_count)"
    }
}
