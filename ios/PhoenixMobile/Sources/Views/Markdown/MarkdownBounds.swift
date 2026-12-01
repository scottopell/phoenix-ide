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

    /// The end of `text` that is as large as `prefix` would draw, or nil for all of
    /// it. A part of its own: its ranges are not the whole text's.
    static func suffix(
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
        var index = string.length
        while index > 0 {
            let unit = string.character(at: index - 1)
            if isLineEnd(unit) {
                lines += 1
                used = 0
            } else {
                used += unit == 0x09 ? 8 : unit < 0x80 ? 1 : 2
                if used > perLine {
                    // A line of code that is too wide is all that is drawn.
                    if isCode { break }
                    lines += 1
                    used = unit == 0x09 ? 8 : unit < 0x80 ? 1 : 2
                }
            }
            if lines > maxLines { break }
            index -= 1
        }
        guard index > 0 else { return nil }
        let character = string.rangeOfComposedCharacterSequence(at: index - 1)
        let start = NSMaxRange(character)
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

    @State private var isShown = false

    var body: some View {
        Button("Show all") { isShown = true }
            .font(.callout)
            .frame(minHeight: 44)
            .contentShape(Rectangle())
            .buttonStyle(.borderless)
            .accessibilityIdentifier("markdown.showAll")
            .sheet(isPresented: $isShown) {
                NavigationStack {
                    SelectableTextBlock(text: text, role: role, sizing: .scrolls)
                        .padding(.horizontal, 12)
                        .navigationBarTitleDisplayMode(.inline)
                        .toolbar {
                            ToolbarItem(placement: .cancellationAction) {
                                Button("Copy all") { UIPasteboard.general.string = text.string }
                            }
                            ToolbarItem(placement: .confirmationAction) {
                                Button("Done") { isShown = false }
                            }
                        }
                }
            }
    }
}
