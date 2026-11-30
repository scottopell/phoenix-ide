import SwiftUI

/// Text that is still arriving, parsed at most ten times a second. The last
/// text to arrive is always parsed.
@MainActor @Observable
final class MarkdownStream {
    private(set) var content: MarkdownContent?
    @ObservationIgnored private var latest = ""
    @ObservationIgnored private var pending: Timer?
    @ObservationIgnored private var lastParse: Date?
    @ObservationIgnored private let interval: TimeInterval

    /// How many times the text has been parsed, for the performance gates.
    @ObservationIgnored private(set) var parseCount = 0

    init(interval: TimeInterval = 0.1) {
        self.interval = interval
    }

    func update(_ text: String) {
        guard !text.isEmpty else { return cancel() }
        // A text that does not continue the one shown is another request's.
        let continues = text.utf8.starts(with: latest.utf8)
        latest = text
        let wait = (lastParse ?? .distantPast).addingTimeInterval(interval).timeIntervalSinceNow
        guard continues, wait > 0 else { return parse() }
        guard pending == nil else { return }
        // Fires while the transcript is being scrolled, too.
        let timer = Timer(timeInterval: wait, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.parse() }
        }
        RunLoop.main.add(timer, forMode: .common)
        pending = timer
    }

    /// Nothing is parsed after this until there is new text.
    func cancel() {
        stop()
        latest = ""
        lastParse = nil
        content = nil
    }

    private func stop() {
        pending?.invalidate()
        pending = nil
    }

    private func parse() {
        stop()
        parseCount += 1
        lastParse = .now
        content = MarkdownContent(
            ordinal: 0, document: MarkdownParser.parse(latest, firstBlockIndex: 0))
    }
}

/// The last text of a streaming message when it is long: a long text view that is
/// laid out again for every token is too slow, so this is `Text`, with the same
/// attributes. It may wrap a word differently from the finished text.
struct MarkdownTailText: View {
    let text: MarkdownText
    let role: MarkdownRole
    let metrics: MarkdownMetrics

    /// Up to here a text view is quick enough, and wraps as the finished one will.
    static let textViewLimit = 4_000

    var body: some View {
        Text(Self.attributed(text, role, metrics))
            .lineSpacing(MarkdownStyleSpacing.line(role, metrics))
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityIdentifier("markdown.tail")
    }

    static func attributed(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics
    ) -> AttributedString {
        var result = AttributedString()
        let string = text.string as NSString
        func append(_ range: NSRange, _ span: MarkdownText.Span?) {
            guard range.length > 0 else { return }
            var part = AttributedString(string.substring(with: range))
            part.font = Font(role.font(metrics, style: span?.style ?? []))
            part.foregroundColor = Color(uiColor: role.color)
            if let span {
                if span.style.contains(.strikethrough) { part.strikethroughStyle = .single }
                if span.style.contains(.code), role.kind != .code {
                    part.backgroundColor = Color(uiColor: MarkdownColor.codeBackground)
                }
                switch span.target {
                case .link(let url):
                    part.link = url
                    part.underlineStyle = .single
                    part.foregroundColor = Color(uiColor: MarkdownColor.link)
                case .footnote:
                    let size = role.fontSize(metrics)
                    part.font = .system(size: size * 0.75)
                    part.baselineOffset = size * 0.33
                    part.foregroundColor = Color(uiColor: MarkdownColor.link)
                case nil:
                    break
                }
            }
            result += part
        }
        var cursor = 0
        for span in text.spans {
            append(NSRange(location: cursor, length: span.range.location - cursor), nil)
            append(span.range, span)
            cursor = NSMaxRange(span.range)
        }
        append(NSRange(location: cursor, length: string.length - cursor), nil)
        return result
    }
}
