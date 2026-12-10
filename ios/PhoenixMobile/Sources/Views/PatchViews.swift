import SwiftUI

/// A `patch` result's display data (`PatchTool`): the file and the unified diff applied.
struct PatchDisplay: Decodable, Equatable {
    let path: String
    let diff: String

    /// Nil when the data is not a patch's.
    init?(_ value: JSONValue?) {
        guard let value, let data = try? JSONEncoder().encode(value),
              let decoded = try? JSONDecoder().decode(PatchDisplay.self, from: data)
        else { return nil }
        self = decoded
    }

    init(path: String, diff: String) {
        self.path = path
        self.diff = diff
    }
}

/// A unified diff of one file, as lines to draw.
struct PatchDiff: Equatable {
    enum Kind: Equatable {
        /// A hunk's `@@ -a,b +c,d @@` line.
        case hunk
        case added
        case removed
        case context
        /// `\ No newline at end of file`.
        case note
    }

    struct Line: Equatable, Identifiable {
        let id: Int
        let kind: Kind
        let text: String
    }

    /// At most this many lines are drawn; a diff can be as long as the file.
    static let lineBound = 1_000

    /// The lines after the file headers, up to the bound.
    let lines: [Line]
    let added: Int
    let removed: Int
    /// Lines past the bound, not drawn.
    let omitted: Int
    /// The file did not exist before: its only hunk starts at line 0 of the old file.
    let isNewFile: Bool

    init(_ diff: String) {
        var lines: [Line] = []
        var added = 0, removed = 0, omitted = 0
        var inHunks = false
        var firstHunk: String?
        // By scalar: a CRLF file's diff keeps its line endings, and "\r\n" is one Character.
        for raw in diff.unicodeScalars.split(separator: "\n", omittingEmptySubsequences: false) {
            var text = String(String.UnicodeScalarView(raw))
            if text.unicodeScalars.last == "\r" { text.unicodeScalars.removeLast() }
            let kind: Kind
            if text.hasPrefix("@@") {
                inHunks = true
                firstHunk = firstHunk ?? text
                kind = .hunk
            } else if !inHunks {
                // The `---`/`+++` file headers, and anything before the first hunk.
                continue
            } else if text.hasPrefix("+") {
                added += 1
                kind = .added
            } else if text.hasPrefix("-") {
                removed += 1
                kind = .removed
            } else if text.hasPrefix("\\") {
                kind = .note
            } else if text.isEmpty {
                continue
            } else {
                kind = .context
            }
            if lines.count < Self.lineBound {
                lines.append(Line(id: lines.count, kind: kind, text: text))
            } else {
                omitted += 1
            }
        }
        self.lines = lines
        self.added = added
        self.removed = removed
        self.omitted = omitted
        self.isNewFile = firstHunk?.hasPrefix("@@ -0,0 ") ?? false
    }
}

/// What a `patch` result's text says besides the diff: `<warning>` and `<next_step>`
/// elements of its receipt, such as that the file looks generated.
struct PatchNotes: Equatable {
    let warnings: [String]
    let nextSteps: [String]

    init(_ text: String) {
        warnings = Self.elements("warning", in: text)
        nextSteps = Self.elements("next_step", in: text)
    }

    /// The contents of each `<name>…</name>` outside the `<diff>` block.
    private static func elements(_ name: String, in text: String) -> [String] {
        var rest = Substring(text)
        if let diff = rest.range(of: "<diff>"), let end = rest.range(of: "</diff>", range: diff.upperBound..<rest.endIndex) {
            rest = rest[..<diff.lowerBound] + rest[end.upperBound...]
        }
        var found: [String] = []
        while let open = rest.range(of: "<\(name)>"),
              let close = rest.range(of: "</\(name)>", range: open.upperBound..<rest.endIndex)
        {
            let content = rest[open.upperBound..<close.lowerBound].trimmingCharacters(in: .whitespacesAndNewlines)
            if !content.isEmpty { found.append(content) }
            rest = rest[close.upperBound...]
        }
        return found
    }
}

/// A `patch` call: the file it edits and how many edits.
struct PatchUseCard: View {
    let block: JSONValue

    private var path: String { block["input"]?["path"]?.stringValue ?? "" }
    private var edits: Int { block["input"]?["patches"]?.arrayValue?.count ?? 0 }

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: "pencil.line")
                .foregroundStyle(.secondary)
            Text(path)
                .font(.callout.monospaced())
                .lineLimit(1)
                .truncationMode(.head)
            if edits > 1 {
                Text("\(edits) edits")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("Patch \(path)\(edits > 1 ? ", \(edits) edits" : "")")
        .accessibilityIdentifier("tool.patch.use")
    }
}

/// A `patch` result: the file, the lines added and removed, and the diff itself,
/// collapsed when long.
struct PatchResultCard: View {
    let display: PatchDisplay
    /// What the result's text says besides the diff.
    var notes = PatchNotes("")
    @RowOpen("patch") private var expanded: Bool
    /// The card's width: the lines fill it, and scroll when longer.
    @State private var width: CGFloat = 0

    private var diff: PatchDiff { PatchDiff(display.diff) }
    /// Shown before the card is expanded.
    static let collapsedLines = 12

    var body: some View {
        let diff = diff
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 4) {
                header(diff)
                ToolCopyButton(label: "Copy the diff", text: display.diff)
            }
            ForEach(notes.warnings, id: \.self) { warning in
                Label(warning, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("tool.patch.warning")
            }
            ForEach(notes.nextSteps, id: \.self) { step in
                Text(step)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            let shown = expanded ? diff.lines : Array(diff.lines.prefix(Self.collapsedLines))
            ScrollView(.horizontal, showsIndicators: false) {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(shown) { line in
                        Text(line.text.isEmpty ? " " : line.text)
                            .toolTextSelectable(line.text)
                            .font(.caption.monospaced())
                            .foregroundStyle(foreground(line.kind))
                            .padding(.horizontal, 6)
                            .frame(minWidth: width, maxWidth: .infinity, alignment: .leading)
                            .background(background(line.kind))
                    }
                }
                .fixedSize(horizontal: true, vertical: false)
            }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
            .background(Color(.secondarySystemBackground))
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(shown.map(\.text).joined(separator: "\n"))
            if diff.lines.count > Self.collapsedLines {
                Button(expanded ? "Show less" : "Show all \(diff.lines.count) lines") {
                    withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                }
                .font(.caption)
                .frame(minHeight: 44)
                .accessibilityIdentifier("tool.patch.expand")
            }
            if expanded, diff.omitted > 0 {
                Text("\(diff.omitted) more lines not shown")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.patch.result")
    }

    private func header(_ diff: PatchDiff) -> some View {
        HStack(spacing: 6) {
            Text(display.path)
                .font(.caption.monospaced())
                .lineLimit(1)
                .truncationMode(.head)
            if diff.isNewFile {
                Text("new file")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 4)
            Text("+\(diff.added)")
                .font(.caption.monospacedDigit())
                .foregroundStyle(.green)
            Text("−\(diff.removed)")
                .font(.caption.monospacedDigit())
                .foregroundStyle(.red)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            "\(display.path)\(diff.isNewFile ? ", new file" : ""), \(diff.added) lines added, \(diff.removed) removed")
    }

    private func foreground(_ kind: PatchDiff.Kind) -> Color {
        switch kind {
        case .hunk, .note: .secondary
        default: .primary
        }
    }

    private func background(_ kind: PatchDiff.Kind) -> Color {
        switch kind {
        case .added: .green.opacity(0.18)
        case .removed: .red.opacity(0.18)
        case .hunk: Color(.tertiarySystemFill)
        case .context, .note: .clear
        }
    }
}
