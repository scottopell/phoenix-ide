import SwiftUI

/// Text that is still arriving, parsed at most ten times a second. The last
/// text to arrive is always parsed.
@MainActor @Observable
final class MarkdownStream {
    private(set) var content: MarkdownContent?
    @ObservationIgnored private var latest = ""
    @ObservationIgnored private var pending: Timer?
    /// When the next text may be parsed.
    @ObservationIgnored private var due = Date.distantPast
    @ObservationIgnored private let interval: TimeInterval

    /// How many times the text has been parsed, for the performance gates.
    @ObservationIgnored private(set) var parseCount = 0

    /// How long the last text took to be parsed and drawn.
    @ObservationIgnored private(set) var lastCost: TimeInterval = 0

    init(interval: TimeInterval = 0.1) {
        self.interval = interval
    }

    func update(_ text: String) {
        guard !text.isEmpty else { return cancel() }
        // A text that does not continue the one shown is another request's.
        let continues = text.utf8.starts(with: latest.utf8)
        latest = text
        let wait = due.timeIntervalSinceNow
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
        due = .distantPast
        content = nil
    }

    private func stop() {
        pending?.invalidate()
        pending = nil
    }

    private func parse() {
        stop()
        parseCount += 1
        let parse = parseCount
        let start = Date()
        content = MarkdownContent(
            ordinal: 0, document: MarkdownParser.parse(latest, firstBlockIndex: 0))
        guard interval > 0 else { return }
        due = Date().addingTimeInterval(interval)
        // Core Animation commits, and SwiftUI draws the rows, in observers before the
        // run loop waits. This one comes after them. What it all took is also left
        // free, so that a long text takes at most half of the main thread.
        let observer = CFRunLoopObserverCreateWithHandler(
            nil, CFRunLoopActivity.beforeWaiting.rawValue, false, Self.afterCommit
        ) { [weak self] _, _ in
            MainActor.assumeIsolated {
                guard let self, self.parseCount == parse, self.content != nil else { return }
                self.lastCost = -start.timeIntervalSinceNow
                self.due = max(self.due, Date().addingTimeInterval(max(self.interval, self.lastCost)))
            }
        }
        CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
    }

    /// Core Animation's own observer has 2,000,000.
    private static let afterCommit = 3_000_000
}

/// In-flight LLM text from token events.
struct StreamingBubble: View {
    let text: String
    var requestID: String?
    @State private var stream = MarkdownStream()

    var body: some View {
        // A container of its own: the modifiers of a `Group` are its children's,
        // and it has none until the text is parsed.
        VStack(alignment: .leading, spacing: 0) {
            if let content = stream.content {
                MarkdownView(content: content, isStreaming: true)
                    .modifier(AgentBubble())
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.markdownMessageID, MarkdownExpansion.streamingID(requestID))
        .onChange(of: text, initial: true) { stream.update(text) }
        .onDisappear { stream.cancel() }
        .onAppear { stream.update(text) }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("message.streaming")
    }
}

/// The last text of a streaming message when it is long: a long text view that is
/// laid out again for every token is too slow, so this is `Text`, with the same
/// attributes. It may wrap a word differently from the finished text.
struct MarkdownTailText: View {
    let text: MarkdownText
    let role: MarkdownRole
    let metrics: MarkdownMetrics
    var label: String?

    /// Up to here a text view is quick enough, and wraps as the finished one will.
    static let textViewLimit = 4_000

    var body: some View {
        Text(Self.attributed(text, role, metrics))
            .lineSpacing(MarkdownStyleSpacing.line(role, metrics))
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityIdentifier("markdown.tail")
            .modifier(MarkdownTailSpeech(text: text.string, role: role, label: label))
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

/// A `Text` is spoken as the text view is that will take its place. One with a label
/// is a single stop until then, without stops for its links.
struct MarkdownTailSpeech: ViewModifier {
    let text: String
    let role: MarkdownRole
    let label: String?

    private var isHeading: Bool {
        if case .heading = role.kind { true } else { false }
    }

    func body(content: Content) -> some View {
        if let label {
            content
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(label)
                .accessibilityValue(text)
                .accessibilityAddTraits(isHeading ? .isHeader : [])
        } else {
            content.accessibilityAddTraits(isHeading ? .isHeader : [])
        }
    }
}
