import Foundation

/// The block model `phoenix-markdown` produces (REQ-IOS-010, REQ-IOS-025).
struct MarkdownDocument: Equatable, Sendable {
    var blocks: [MarkdownBlock]
    /// First `blockIndex` for the message's next text content block.
    var nextBlockIndex: UInt32
}

indirect enum MarkdownBlock: Equatable, Sendable {
    case paragraph(MarkdownText)
    case heading(level: Int, MarkdownText)
    case code(language: String?, MarkdownText)
    case quote([MarkdownBlock])
    case list(start: UInt64?, [MarkdownItem])
    case table(MarkdownTable)
    case rule
    case source(MarkdownText)
    case footnotes([MarkdownFootnote])
    /// A disclosure (REQ-CONV-025).
    case details(open: Bool, summary: MarkdownText, [MarkdownBlock])
}

struct MarkdownItem: Equatable, Sendable {
    /// Nil for an ordinary item, otherwise whether the task is done.
    var task: Bool?
    var blocks: [MarkdownBlock]
}

struct MarkdownFootnote: Equatable, Sendable {
    var number: UInt32
    var blocks: [MarkdownBlock]
}

enum MarkdownAlignment: UInt8, Equatable, Sendable {
    case unspecified, left, center, right
}

struct MarkdownTable: Equatable, Sendable {
    var alignments: [MarkdownAlignment]
    /// Header first. Every row has one cell per alignment.
    var rows: [[MarkdownText]]
}

/// Exactly what a text view shows; markers are drawn outside it.
struct MarkdownText: Equatable, Sendable {
    struct Style: OptionSet, Hashable, Sendable {
        let rawValue: UInt8
        static let emphasis = Style(rawValue: 1)
        static let strong = Style(rawValue: 2)
        static let code = Style(rawValue: 4)
        static let strikethrough = Style(rawValue: 8)
        static let all: Style = [.emphasis, .strong, .code, .strikethrough]
    }

    enum Target: Equatable, Sendable {
        case link(URL)
        case footnote(UInt32)
    }

    struct Span: Equatable, Sendable {
        /// UTF-16 range within `string`.
        var range: NSRange
        var style: Style
        var target: Target?
    }

    var string: String
    var spans: [Span] = []
    /// REQ-IOS-025 anchor index; nil when the text is empty.
    var blockIndex: UInt32?
}
