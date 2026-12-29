import SwiftUI
import UIKit

/// How much of one text is drawn in the transcript. Text views there do not
/// scroll, so a longer text would be laid out whole on the main thread, and its
/// layer could be larger than a device can draw (16,384 pixels).
enum MarkdownBounds {
    static let size: CGFloat = 3_500
    /// No text this short can reach a bound, at any size.
    private static let alwaysFits = 40
    /// A paragraph is assumed to be this wide.
    static let column: CGFloat = 300

    static func isLineEnd(_ unit: UInt16) -> Bool {
        (0x0A...0x0D).contains(unit) || unit == 0x85 || unit == 0x2028 || unit == 0x2029
    }

    /// The part of `text` to draw in the transcript, or nil for all of it. A
    /// prefix, so that its ranges are the whole text's.
    static func prefix(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics,
        column: CGFloat = MarkdownBounds.column
    ) -> MarkdownText? {
        let string = text.string as NSString
        guard string.length > alwaysFits else { return nil }
        let isCode = role.kind == .code
        let fontSize = role.fontSize(metrics)
        let lineHeight = isCode ? MarkdownCodeSize.lineHeight(metrics) : fontSize * 1.4
        let maxLines = Int(size / lineHeight)
        let advance = isCode ? MarkdownCodeSize.advance(metrics) : fontSize * 0.55
        let perLine = Int((isCode ? size : column) / advance)
        var lines = 1
        var used = 0
        for index in 0..<string.length {
            let unit = string.character(at: index)
            if isLineEnd(unit) {
                lines += 1
                used = 0
            } else {
                // A tab takes up to eight columns, and a wide character two.
                let cost = unit == 0x09 ? 8 : unit < 0x80 ? 1 : 2
                used += cost
                if used > perLine {
                    if isCode { return cut(text, at: index) }
                    lines += 1
                    used = cost
                }
            }
            if lines > maxLines { return cut(text, at: index) }
        }
        return nil
    }

    /// The end of `text` that is at most as large as `prefix` would draw, or nil for
    /// all of it. A part of its own: its ranges are not the whole text's.
    ///
    /// Its start moves by a quarter of the bound at a time, to after a space, so that
    /// the lines of a growing text stay as they are in between. Lines are counted
    /// from the text's start, which growing does not change.
    static func suffix(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics,
        column: CGFloat = MarkdownBounds.column
    ) -> MarkdownText? {
        let string = text.string as NSString
        guard string.length > alwaysFits else { return nil }
        let isCode = role.kind == .code
        let fontSize = role.fontSize(metrics)
        let lineHeight = isCode ? MarkdownCodeSize.lineHeight(metrics) : fontSize * 1.4
        let maxLines = max(1, Int(size / lineHeight))
        let advance = isCode ? MarkdownCodeSize.advance(metrics) : fontSize * 0.55
        let perLine = max(1, Int((isCode ? size : column) / advance))
        let step = max(1, maxLines / 4)
        // A line of code does not wrap, so one that is too wide is cut itself.
        let wideStep = max(1, perLine / 4)
        var starts = [0]
        var wideStarts: [Int] = []
        var wideStart = 0
        var lines = 1
        var used = 0
        for index in 0..<string.length {
            let unit = string.character(at: index)
            if isLineEnd(unit) {
                lines += 1
                used = 0
                wideStarts = []
                if lines % step == 1 || step == 1 { starts.append(index + 1) }
                continue
            }
            let cost = unit == 0x09 ? 8 : unit < 0x80 ? 1 : 2
            used += cost
            guard isCode else {
                if used > perLine {
                    lines += 1
                    used = cost
                    if lines % step == 1 || step == 1 { starts.append(index) }
                }
                continue
            }
            if used > wideStep * (wideStarts.count + 1) { wideStarts.append(index) }
            if used > perLine {
                let hidden = (used - perLine + wideStep - 1) / wideStep
                wideStart = wideStarts[min(hidden, wideStarts.count) - 1]
            }
        }
        let hidden = (max(0, lines - maxLines) + step - 1) / step
        let start = max(starts[min(hidden, starts.count - 1)], wideStart)
        guard start > 0 else { return nil }
        return cut(text, from: wholeStart(string, start, within: isCode ? 0 : perLine))
    }

    /// `start`, or after the first space that follows it in the next `limit` units.
    private static func wholeStart(_ string: NSString, _ start: Int, within limit: Int) -> Int {
        if start == string.length || isLineEnd(string.character(at: start - 1)) { return start }
        for index in start..<min(string.length, start + limit) {
            let unit = string.character(at: index)
            if unit == 0x20 || unit == 0x09 || isLineEnd(unit) { return index + 1 }
        }
        let character = string.rangeOfComposedCharacterSequence(at: start)
        return character.location == start ? start : NSMaxRange(character)
    }

    private static func cut(_ text: MarkdownText, from start: Int) -> MarkdownText? {
        let string = text.string as NSString
        let kept = NSRange(location: start, length: string.length - start)
        guard kept.length > 0 else { return nil }
        return MarkdownText(
            string: string.substring(with: kept),
            spans: text.spans.compactMap { span in
                var range = NSIntersectionRange(span.range, kept)
                guard range.length > 0 else { return nil }
                range.location -= start
                return MarkdownText.Span(range: range, style: span.style, target: span.target)
            },
            blockIndex: nil)
    }

    /// At most `units` of `text`, or nil for all of it.
    static func prefix(_ text: MarkdownText, units: Int) -> MarkdownText? {
        text.string.utf16.count > units ? cut(text, at: units) : nil
    }

    private static func cut(_ text: MarkdownText, at index: Int) -> MarkdownText {
        let string = text.string as NSString
        let character = string.rangeOfComposedCharacterSequence(at: index).location
        let kept = NSRange(location: 0, length: character > 0 ? character : index)
        return MarkdownText(
            string: string.substring(with: kept),
            spans: text.spans.compactMap { span in
                let range = NSIntersectionRange(span.range, kept)
                guard range.length > 0 else { return nil }
                return MarkdownText.Span(range: range, style: span.style, target: span.target)
            },
            blockIndex: text.blockIndex)
    }
}

/// Opens the whole of a text of which only a prefix is drawn.
struct MarkdownShowAllButton: View {
    let text: MarkdownText
    let role: MarkdownRole

    @RowLocal private var isShown = false
    /// The jump the sheet's text brings into view: one of its own, as the transcript's
    /// was acted on when it was passed here.
    @RowLocal private var jump: MarkdownJump? = nil
    @Environment(\.markdownNotes) private var notes
    @Environment(\.markdownMessageID) private var messageID
    @Environment(\.openURL) private var openURL
    @Environment(\.sourceServerURL) private var serverURL

    var body: some View {
        Button("Show all") { isShown = true }
            .onChange(of: MarkdownShowAllRequest.shared.jump?.token, initial: true) { openForJump() }
            .font(.callout)
            .frame(minHeight: 44)
            .contentShape(Rectangle())
            .buttonStyle(.borderless)
            .accessibilityIdentifier("markdown.showAll")
            .sheet(isPresented: $isShown) {
                NavigationStack {
                    SelectableTextBlock(text: text, role: role, sizing: .scrolls)
                        .environment(\.markdownJump, jump)
                        .environment(\.markdownJumpTargets, nil)
                        // A link into Phoenix or a workspace file leaves this sheet for what it opens.
                        .environment(\.openURL, OpenURLAction { url in
                            if ConversationLink(url: url, serverURL: URL(string: serverURL)) != nil
                                || ConversationFileTarget(url: url) != nil {
                                isShown = false
                            }
                            openURL(url)
                            return .handled
                        })
                        // A note is written in the dock, below this sheet.
                        // A selection here does not open the dock: the sheet covers it.
                        .environment(\.markdownNotes, notes.map { notes in
                            { request in
                                guard case .add = request else { return }
                                isShown = false
                                notes(request)
                            }
                        })
                        .padding(.horizontal, 12)
                        .navigationBarTitleDisplayMode(.inline)
                        .toolbar {
                            ToolbarItem(placement: .cancellationAction) {
                                Button("Copy all") { Clipboard.pasteboard.string = text.string }
                            }
                            ToolbarItem(placement: .confirmationAction) {
                                Button("Done") { isShown = false }
                            }
                        }
                }
            }
    }

    /// Opens on a jump to a passage of this block.
    private func openForJump() {
        guard let jump = MarkdownShowAllRequest.shared.jump, jump.messageID == messageID,
              let index = text.blockIndex, jump.blockIndex == Int(index) else { return }
        MarkdownShowAllRequest.shared.jump = nil
        self.jump = MarkdownJump(messageID: jump.messageID, blockIndex: jump.blockIndex, range: jump.range)
        isShown = true
    }
}
