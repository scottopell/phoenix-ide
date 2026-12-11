import SwiftUI

/// Text that is still arriving, parsed at most ten times a second. The last
/// text to arrive is always parsed.
@MainActor @Observable
final class MarkdownStream {
    private(set) var content: MarkdownContent?
    @ObservationIgnored private var latest = ""
    @ObservationIgnored private var latestRequest: String?
    @ObservationIgnored private var pending: Timer?
    /// When the next text may be parsed.
    @ObservationIgnored private var due = Date.distantPast
    /// What the last parse took to draw is not known yet: nothing goes on from it until it is.
    @ObservationIgnored private var measuring = false
    /// A text waits for that cost.
    @ObservationIgnored private var waitsForCost = false
    @ObservationIgnored private let interval: TimeInterval

    /// How many times the text has been parsed, for the performance gates.
    @ObservationIgnored private(set) var parseCount = 0

    /// How long the last text took to be parsed and drawn.
    @ObservationIgnored private(set) var lastCost: TimeInterval = 0

    init(interval: TimeInterval = 0.1) {
        self.interval = interval
    }

    func update(_ text: String, request: String? = nil) {
        guard !text.isEmpty else { return cancel() }
        // Another request's text is parsed at once.
        let continues = Self.continues(
            length: text.utf8.count, of: request, earlierLength: latest.utf8.count, of: latestRequest)
        latest = text
        latestRequest = request
        let wait = due.timeIntervalSinceNow
        guard continues, wait > 0 || measuring else { return parse() }
        guard pending == nil, !waitsForCost else { return }
        if measuring { waitsForCost = true } else { schedule(after: wait) }
    }

    private func schedule(after wait: TimeInterval) {
        // Fires while the transcript is being scrolled, too.
        let timer = Timer(timeInterval: wait, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.fire() }
        }
        RunLoop.main.add(timer, forMode: .common)
        pending = timer
    }

    /// A text that arrived before the last one was drawn did not know what that cost.
    private func fire() {
        pending = nil
        if measuring { return waitsForCost = true }
        let wait = due.timeIntervalSinceNow
        if wait > 0.001 { schedule(after: wait) } else { parse() }
    }

    /// Keeps what is drawn. `update` goes on from it.
    func pause() { stop() }

    /// Whether a text goes on from the earlier one: the same request's text only grows.
    /// It takes lengths, not texts: comparing them at each token would make a reply cost
    /// the square of its length.
    nonisolated static func continues(
        length: Int, of request: String?, earlierLength: Int, of earlierRequest: String?
    ) -> Bool {
        request == earlierRequest && length >= earlierLength
    }

    static func parsed(_ text: String) -> MarkdownContent? {
        guard !text.isEmpty else { return nil }
        return MarkdownContent(ordinal: 0, document: MarkdownParser.parse(text, firstBlockIndex: 0))
    }

    /// Nothing is parsed after this until there is new text.
    func cancel() {
        stop()
        latest = ""
        due = .distantPast
        measuring = false
        content = nil
    }

    private func stop() {
        pending?.invalidate()
        pending = nil
        waitsForCost = false
    }

    private func parse() {
        stop()
        parseCount += 1
        let parse = parseCount
        let start = Date()
        content = Self.parsed(latest)
        guard interval > 0 else { return }
        due = Date().addingTimeInterval(interval)
        measuring = true
        // SwiftUI draws the rows in a source or in an observer of the run loop, before it
        // waits or as it ends a run without waiting; this observer comes after them at
        // both. A timer can fire between the drawing and this observer, so what arrives
        // meanwhile waits for it. What it all took is also left free, so that a long
        // text takes at most half of the main thread.
        let observer = CFRunLoopObserverCreateWithHandler(
            nil, CFRunLoopActivity.beforeWaiting.rawValue | CFRunLoopActivity.exit.rawValue,
            false, Self.afterCommit
        ) { [weak self] _, _ in
            MainActor.assumeIsolated {
                guard let self, self.parseCount == parse, self.measuring else { return }
                self.measuring = false
                guard self.content != nil else { return }
                self.lastCost = -start.timeIntervalSinceNow
                self.due = max(self.due, Date().addingTimeInterval(max(self.interval, self.lastCost)))
                guard self.waitsForCost else { return }
                self.waitsForCost = false
                self.schedule(after: max(0, self.due.timeIntervalSinceNow))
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
    /// The reply's parse, kept by the transcript that shows the reply.
    let stream: MarkdownStream
    /// The height of what is queued below it, with the space before it.
    var queued: CGFloat = 0
    /// Set once what is queued grew too tall to be kept in view with the reply.
    var followsReplyEnd = false
    /// What is followed, given whether the queue is kept in view with the reply;
    /// nothing while the reader reads.
    var target: (_ withQueue: Bool) -> TranscriptScroll.Target? = { _ in nil }
    /// Called when the end of what is followed has left the view downwards.
    var follow: (TranscriptScroll.Target) -> Void = { _ in }
    /// At each layout: the view's height, how far the bubble's end is below the view,
    /// and whether the queue is kept in view with it.
    var drawn: (_ viewport: CGFloat, _ below: CGFloat, _ withQueue: Bool) -> Void = { _, _, _ in }
    /// What decides whether to follow, as of one layout.
    private struct Drawn: Equatable {
        var parses: Int
        var height: CGFloat
        var viewport: CGFloat
        /// How far the bubble's end is below the transcript's bottom edge.
        var below: CGFloat

        /// Not for a disclosure the user opens, nor for a bubble that comes into view.
        func leaves(in next: Drawn) -> Bool {
            let grew = next.parses != parses && next.height > height
            return (grew || next.viewport < viewport) && TranscriptScroll.followsGrowth(targetBelow: next.below)
        }
    }

    var body: some View {
        // A container of its own: the modifiers of a `Group` are its children's,
        // and it has none until the text is parsed.
        VStack(alignment: .leading, spacing: 0) {
            // Before the stream has any, so that the bubble never has no height.
            if let content = stream.content ?? MarkdownStream.parsed(text) {
                MarkdownView(content: content, isStreaming: true)
                    .modifier(AgentBubble())
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.markdownMessageID, MarkdownExpansion.streamingID(requestID))
        // Not yet a message: nothing to put a note on.
        .environment(\.markdownAddNote, nil)
        .onChange(of: text, initial: true) { stream.update(text, request: requestID) }
        .onDisappear { stream.pause() }
        .onAppear { stream.update(text, request: requestID) }
        .background(GeometryReader { geometry in
            let bounds = geometry.bounds(of: .scrollView(axis: .vertical)) ?? .zero
            let withQueue = !followsReplyEnd
                && TranscriptScroll.queueFits(queue: queued, viewport: bounds.height)
            let current = Drawn(
                parses: stream.parseCount, height: geometry.size.height,
                viewport: bounds.height, below: geometry.size.height + (withQueue ? queued : 0) - bounds.maxY)
            Color.clear.onChange(of: current, initial: true) { old, new in
                drawn(new.viewport, new.height - bounds.maxY, withQueue)
                if old.leaves(in: new), let target = target(withQueue) { follow(target) }
            }
        })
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
    /// The whole paragraph's direction, when `text` is only its end.
    var direction: NSWritingDirection?

    /// Up to here a text view is quick enough, and wraps as the finished one will.
    static let textViewLimit = 4_000

    var body: some View {
        Text(Self.attributed(text, role, metrics))
            .lineSpacing(MarkdownStyleSpacing.line(role, metrics))
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
            // In the direction the finished text view lays it out in, against that edge.
            .environment(\.layoutDirection, Self.layoutDirection(text, role, direction) ?? layoutDirection)
            .accessibilityIdentifier("markdown.tail")
            .modifier(MarkdownTailSpeech(text: text.string, role: role, label: label))
    }

    @Environment(\.layoutDirection) private var layoutDirection

    /// The direction a text view gives this text; nil where it follows the interface.
    static func layoutDirection(
        _ text: MarkdownText, _ role: MarkdownRole, _ direction: NSWritingDirection? = nil
    ) -> LayoutDirection? {
        if role.kind == .code { return .leftToRight }
        switch direction ?? MarkdownTextCache.writingDirection(text.string) {
        case .rightToLeft: return .rightToLeft
        case .leftToRight: return .leftToRight
        default: return nil
        }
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
