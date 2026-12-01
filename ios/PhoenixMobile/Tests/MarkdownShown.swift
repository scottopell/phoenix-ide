import Foundation
@testable import PhoenixMobile

/// Documents as `crates/phoenix-markdown-ffi/tests/decoded.json` states them.
/// Compared as Foundation objects: Swift strings that differ can be equal.
enum MarkdownShown {
    static func blocks(_ blocks: [MarkdownBlock]) -> [Any] {
        blocks.map { block -> [Any] in
            switch block {
            case .paragraph(let content): ["paragraph", text(content)]
            case .heading(let level, let content): ["heading", level, text(content)]
            case .code(let language, let content): ["code", language as Any? ?? NSNull(), text(content)]
            case .quote(let inner): ["quote", Self.blocks(inner)]
            case .list(let start, let items): ["list", start as Any? ?? NSNull(), items.map(item)]
            case .table(let table):
                ["table", table.alignments.map(alignment), table.rows.map { $0.map(text) }]
            case .rule: ["rule"]
            case .source(let content): ["source", text(content)]
            case .footnotes(let notes):
                ["footnotes", notes.map { [$0.number, Self.blocks($0.blocks)] as [Any] }]
            case .details(let open, let summary, let inner):
                ["details", open ? "open" : "closed", text(summary), Self.blocks(inner)]
            }
        }
    }

    /// The stated links, as Foundation reads them: some it escapes or refuses.
    static func readingURLs(_ value: Any) -> Any {
        guard let values = value as? [Any] else { return value }
        // A span is the only list of four that starts with a number.
        if values.count == 4, values[0] is NSNumber, let link = values[3] as? String {
            return [values[0], values[1], values[2], URL(string: link)?.absoluteString as Any? ?? NSNull()]
        }
        return values.map(readingURLs) as NSArray
    }

    private static func item(_ item: MarkdownItem) -> [Any] {
        let task = switch item.task {
        case nil: "item"
        case false?: "open"
        case true?: "done"
        }
        return [task, blocks(item.blocks)]
    }

    private static func alignment(_ alignment: MarkdownAlignment) -> String {
        switch alignment {
        case .unspecified: "none"
        case .left: "left"
        case .center: "center"
        case .right: "right"
        }
    }

    private static func text(_ text: MarkdownText) -> [Any] {
        [text.string, text.blockIndex as Any? ?? NSNull(), text.spans.map(span)]
    }

    private static func span(_ span: MarkdownText.Span) -> [Any] {
        let letters: [(MarkdownText.Style, String)] = [
            (.emphasis, "e"), (.strong, "s"), (.code, "c"), (.strikethrough, "d"),
        ]
        let styles = letters.filter { span.style.contains($0.0) }.map(\.1).joined()
        let target: Any = switch span.target {
        case nil: NSNull()
        case .link(let url)?: url.absoluteString
        case .footnote(let number)?: number
        }
        return [span.range.location, NSMaxRange(span.range), styles, target]
    }
}
