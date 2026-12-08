import SwiftUI
import UIKit
import os

/// Sizes and fonts of rendered Markdown: the web's ratios (its rem is 16px) over
/// the Dynamic Type body size.
struct MarkdownMetrics: Hashable {
    let category: UIContentSizeCategory
    let bold: Bool
    let body: CGFloat

    init(category: UIContentSizeCategory, bold: Bool) {
        self.category = category
        self.bold = bold
        let traits = UITraitCollection(preferredContentSizeCategory: category)
        body = UIFont.preferredFont(forTextStyle: .body, compatibleWith: traits).pointSize
    }

    init(_ size: DynamicTypeSize, legibility: LegibilityWeight?) {
        self.init(category: UIContentSizeCategory(size), bold: legibility == .bold)
    }

    /// A web length, scaled with the text.
    func rem(_ pixels: CGFloat) -> CGFloat { pixels / 16 * body }

    /// A web margin or padding. Grows less than the text, so that indents leave
    /// the largest sizes room for words.
    func space(_ pixels: CGFloat) -> CGFloat { pixels / 16 * min(body, 22) }

    static func == (a: Self, b: Self) -> Bool { a.category == b.category && a.bold == b.bold }

    func hash(into hasher: inout Hasher) {
        hasher.combine(category)
        hasher.combine(bold)
    }
}

/// What a text is, as far as its look is concerned.
struct MarkdownRole: Hashable {
    enum Kind: Hashable {
        case body, heading(Int), code, cell, headerCell, summary
    }

    var kind: Kind
    /// Inside a quote.
    var muted = false

    func fontSize(_ metrics: MarkdownMetrics) -> CGFloat {
        switch kind {
        case .body, .summary: metrics.body
        case .heading(1): metrics.rem(24)
        case .heading(2): metrics.rem(20.8)
        case .heading(3): metrics.rem(18.4)
        case .heading(4): metrics.rem(16.8)
        case .heading: metrics.body
        case .code: metrics.rem(13)
        case .cell, .headerCell: metrics.rem(14)
        }
    }

    var weight: UIFont.Weight {
        switch kind {
        case .heading, .headerCell, .summary: .semibold
        case .body, .code, .cell: .regular
        }
    }

    func font(_ metrics: MarkdownMetrics, style: MarkdownText.Style = []) -> UIFont {
        var weight = weight
        if style.contains(.strong) { weight = .bold }
        if metrics.bold { weight = weight == .regular ? .semibold : .heavy }
        var size = fontSize(metrics)
        let font: UIFont
        if kind == .code || style.contains(.code) {
            // The web's inline code is 13px, and takes a cell's size in a table.
            if kind != .code, kind != .cell, kind != .headerCell { size = metrics.rem(13) }
            font = .monospacedSystemFont(ofSize: size, weight: weight)
        } else {
            font = .systemFont(ofSize: size, weight: weight)
        }
        guard style.contains(.emphasis),
              let italic = font.fontDescriptor.withSymbolicTraits(
                font.fontDescriptor.symbolicTraits.union(.traitItalic))
        else { return font }
        return UIFont(descriptor: italic, size: size)
    }

    var color: UIColor { muted ? MarkdownColor.muted : .label }
}

enum MarkdownStyleSpacing {
    /// Between the lines of a paragraph.
    static func line(_ role: MarkdownRole, _ metrics: MarkdownMetrics) -> CGFloat {
        role.kind == .code ? 0 : (role.fontSize(metrics) * 0.2).rounded()
    }
}

enum MarkdownColor {
    /// At least 4.5:1 on a quote, in both appearances.
    static let muted = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(white: 0.72, alpha: 1) : UIColor(white: 0.3, alpha: 1)
    }
    static let codeBackground = UIColor.tertiarySystemFill
    /// At least 4.5:1 on the message background, in both appearances.
    static let link = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.49, green: 0.72, blue: 1, alpha: 1)
            : UIColor(red: 0, green: 0.32, blue: 0.72, alpha: 1)
    }
}

extension NSAttributedString.Key {
    /// Marks inline code, whose box `MarkdownLayoutManager` draws.
    static let markdownCode = NSAttributedString.Key("phoenix.markdown.code")
}

/// Attributed text and its measurements, kept so that drawing a row again
/// neither builds nor measures.
@MainActor
enum MarkdownTextCache {
    final class Key: NSObject {
        let text: MarkdownText
        let role: MarkdownRole
        let metrics: MarkdownMetrics
        /// Zero for an unmeasured text.
        let width: CGFloat
        private let hashed: Int

        init(_ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics, width: CGFloat) {
            self.text = text
            self.role = role
            self.metrics = metrics
            self.width = width
            var hasher = Hasher()
            hasher.combine(text.string)
            hasher.combine(role)
            hasher.combine(metrics)
            hasher.combine(width)
            hashed = hasher.finalize()
        }

        override var hash: Int { hashed }

        override func isEqual(_ object: Any?) -> Bool {
            guard let other = object as? Key else { return false }
            return hashed == other.hashed && role == other.role && metrics == other.metrics
                && width == other.width && text.isSame(as: other.text)
        }
    }

    private static let strings = NSCache<Key, NSAttributedString>()
    private static let sizes = NSCache<Key, NSValue>()
    private static let words = NSCache<Key, NSNumber>()

    /// How many texts have been built and laid out, for the performance gates.
    private(set) static var buildCount = 0
    private(set) static var measureCount = 0

    static let limit: Void = {
        strings.totalCostLimit = 8 * 1024 * 1024
        sizes.countLimit = 8_192
        // A key keeps its text.
        sizes.totalCostLimit = 8 * 1024 * 1024
        words.countLimit = 8_192
        words.totalCostLimit = 2 * 1024 * 1024
    }()

    static func removeAll() {
        strings.removeAllObjects()
        sizes.removeAllObjects()
        words.removeAllObjects()
    }

    static func attributed(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics
    ) -> NSAttributedString {
        _ = limit
        let key = Key(text, role, metrics, width: 0)
        if let hit = strings.object(forKey: key) { return hit }
        buildCount += 1
        let built = build(text, role, metrics)
        strings.setObject(built, forKey: key, cost: text.string.utf16.count * 2)
        return built
    }

    /// The text's size when wrapped to `width`.
    static func size(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics, width: CGFloat
    ) -> CGSize {
        _ = limit
        let key = Key(text, role, metrics, width: width)
        if let hit = sizes.object(forKey: key) { return hit.cgSizeValue }
        measureCount += 1
        let size = MarkdownLayout.measure(attributed(text, role, metrics), width: width)
        sizes.setObject(NSValue(cgSize: size), forKey: key, cost: text.string.utf16.count * 2)
        return size
    }

    /// The widest run that may not be broken: a word, except where the web lets
    /// it break anywhere, in longer inline code and in links.
    static func widestWord(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics
    ) -> CGFloat {
        _ = limit
        let key = Key(text, role, metrics, width: 0)
        if let hit = words.object(forKey: key) { return CGFloat(hit.doubleValue) }
        let widest = measuredWord(text, role, metrics)
        words.setObject(NSNumber(value: Double(widest)), forKey: key, cost: text.string.utf16.count * 2)
        return widest
    }

    private static func measuredWord(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics
    ) -> CGFloat {
        let string = text.string as NSString
        let breakable = text.spans.filter { span in
            let isCode = span.style.contains(.code)
            if isCode, isShortAtomic(string.substring(with: span.range)) { return false }
            if case .link = span.target { return true }
            return isCode
        }
        let attributed = attributed(text, role, metrics)
        var widest: CGFloat = 0
        for piece in MarkdownLineBreaks.pieces(text.string) {
            var kept = [piece]
            for span in breakable {
                kept = kept.flatMap { part -> [NSRange] in
                    let cut = NSIntersectionRange(part, span.range)
                    guard cut.length > 0 else { return [part] }
                    return [
                        NSRange(location: part.location, length: cut.location - part.location),
                        NSRange(location: NSMaxRange(cut), length: NSMaxRange(part) - NSMaxRange(cut)),
                    ].filter { $0.length > 0 }
                }
            }
            for part in kept {
                widest = max(widest, ceil(attributed.attributedSubstring(from: part).size().width))
            }
        }
        return widest
    }

    /// A text's direction from its first strong character, as the web's `dir="auto"`
    /// and the Unicode bidirectional algorithm (UAX #9, rules P2 and P3) take it: the
    /// first character of bidi class L, R or AL outside an isolate. Natural with none.
    nonisolated static func writingDirection(_ string: String) -> NSWritingDirection {
        guard let direction = charDirection else { return .natural }
        var isolates = 0
        for scalar in string.unicodeScalars {
            switch direction(Int32(bitPattern: scalar.value)) {
            case BidiClass.firstStrongIsolate, BidiClass.leftToRightIsolate, BidiClass.rightToLeftIsolate:
                isolates += 1
            case BidiClass.popDirectionalIsolate:
                isolates = max(0, isolates - 1)
            case BidiClass.leftToRight where isolates == 0:
                return .leftToRight
            case BidiClass.rightToLeft where isolates == 0, BidiClass.arabicLetter where isolates == 0:
                return .rightToLeft
            default:
                continue
            }
        }
        return .natural
    }

    /// ICU's `UCharDirection` values.
    private enum BidiClass {
        static let leftToRight: Int32 = 0
        static let rightToLeft: Int32 = 1
        static let arabicLetter: Int32 = 13
        static let leftToRightIsolate: Int32 = 20
        static let rightToLeftIsolate: Int32 = 21
        static let firstStrongIsolate: Int32 = 19
        static let popDirectionalIsolate: Int32 = 22
    }

    /// ICU's `u_charDirection`, from the system's ICU library: Foundation does not
    /// give a character's bidi class.
    private nonisolated(unsafe) static let charDirection: (@convention(c) (Int32) -> Int32)? = {
        guard let library = dlopen("/usr/lib/libicucore.A.dylib", RTLD_NOW),
              let symbol = dlsym(library, "u_charDirection")
        else {
            Logger(subsystem: "PhoenixMobile", category: "markdown")
                .error("No u_charDirection: right-to-left paragraphs are not detected")
            return nil
        }
        return unsafeBitCast(symbol, to: (@convention(c) (Int32) -> Int32).self)
    }()

    /// The web's `inlineCodeTokenKind`.
    static func isShortAtomic(_ code: String) -> Bool {
        let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
        return (1...12).contains(trimmed.utf16.count)
            && !trimmed.unicodeScalars.contains(where: MarkdownColumnKind.isSpace)
    }

    static func build(
        _ text: MarkdownText, _ role: MarkdownRole, _ metrics: MarkdownMetrics
    ) -> NSAttributedString {
        let paragraph = NSMutableParagraphStyle()
        let font = role.font(metrics)
        if role.kind == .code {
            // Lines of code never wrap and all have one height, so a block's
            // size follows from its text without laying it out.
            paragraph.lineBreakMode = .byClipping
            paragraph.baseWritingDirection = .leftToRight
            paragraph.alignment = .left
            paragraph.minimumLineHeight = MarkdownCodeSize.lineHeight(metrics)
            paragraph.maximumLineHeight = MarkdownCodeSize.lineHeight(metrics)
            paragraph.tabStops = []
            paragraph.defaultTabInterval = MarkdownCodeSize.advance(metrics) * 8
        } else {
            // Natural alignment follows the paragraph's direction only once it is set;
            // left unset, a text view takes it as left to right.
            paragraph.baseWritingDirection = writingDirection(text.string)
            paragraph.alignment = .natural
            paragraph.lineBreakMode = .byWordWrapping
            paragraph.lineSpacing = MarkdownStyleSpacing.line(role, metrics)
        }
        let result = NSMutableAttributedString(string: text.string, attributes: [
            .font: font, .foregroundColor: role.color, .paragraphStyle: paragraph,
        ])
        for span in text.spans {
            var attributes: [NSAttributedString.Key: Any] = [.font: role.font(metrics, style: span.style)]
            if span.style.contains(.strikethrough) {
                attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue
            }
            if span.style.contains(.code), role.kind != .code {
                attributes[.markdownCode] = true
            }
            switch span.target {
            case .link(let url):
                attributes[.link] = url
                attributes[.foregroundColor] = MarkdownColor.link
                attributes[.underlineStyle] = NSUnderlineStyle.single.rawValue
            case .footnote:
                let size = role.fontSize(metrics)
                attributes[.font] = UIFont.systemFont(ofSize: size * 0.75, weight: role.weight)
                attributes[.baselineOffset] = size * 0.33
                attributes[.foregroundColor] = MarkdownColor.link
            case nil:
                break
            }
            result.addAttributes(attributes, range: span.range)
        }
        return result
    }
}

extension MarkdownText {
    /// Unlike `==`, distinguishes strings that are only canonically equivalent:
    /// they differ in their UTF-16 offsets.
    func isSame(as other: MarkdownText) -> Bool {
        blockIndex == other.blockIndex && spans == other.spans
            && string.utf8.elementsEqual(other.string.utf8)
    }
}

/// The size of a code block, from its text alone.
enum MarkdownCodeSize {
    static func font(_ metrics: MarkdownMetrics) -> UIFont {
        MarkdownRole(kind: .code).font(metrics)
    }

    static func lineHeight(_ metrics: MarkdownMetrics) -> CGFloat {
        ceil(font(metrics).lineHeight * 1.2)
    }

    static func advance(_ metrics: MarkdownMetrics) -> CGFloat {
        ("0" as NSString).size(withAttributes: [.font: font(metrics)]).width
    }

    @MainActor
    static func size(_ text: String, _ metrics: MarkdownMetrics) -> CGSize {
        // TextKit ends a line at more than a line feed. Such text is rare, and
        // what is drawn of it is bounded, so it is measured.
        if text.utf16.contains(where: { MarkdownBounds.isLineEnd($0) && $0 != 0x0A }) {
            let measured = MarkdownLayout.measure(
                MarkdownTextCache.attributed(
                    MarkdownText(string: text), MarkdownRole(kind: .code), metrics),
                width: 1_000_000)
            return CGSize(
                width: measured.width + 1, height: max(measured.height, lineHeight(metrics)))
        }
        let font = font(metrics)
        let advance = advance(metrics)
        var lines = 1
        var widest: CGFloat = 0
        for line in text.utf8.split(separator: UInt8(ascii: "\n"), omittingEmptySubsequences: false) {
            var columns = 0
            var ascii = true
            for byte in line {
                if byte == UInt8(ascii: "\t") {
                    columns += 8 - columns % 8
                } else {
                    columns += 1
                    ascii = ascii && byte >= 0x20 && byte < 0x7F
                }
            }
            var width = CGFloat(columns) * advance
            if !ascii {
                // Only such a line has characters of other widths.
                let string = String(Substring(line)).replacingOccurrences(of: "\t", with: "        ")
                width = (string as NSString).size(withAttributes: [.font: font]).width
            }
            widest = max(widest, width)
            lines += 1
        }
        return CGSize(
            width: ceil(widest) + 1, height: CGFloat(max(1, lines - 1)) * lineHeight(metrics))
    }
}
