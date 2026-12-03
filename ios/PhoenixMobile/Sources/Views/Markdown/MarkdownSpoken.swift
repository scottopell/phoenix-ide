import Accessibility
import UIKit

/// How VoiceOver reads a text view. UIKit drops the view's own label and traits
/// when its text has links, so such a text speaks through these instead.
struct MarkdownSpoken: Equatable {
    struct Link: Equatable {
        var range: NSRange
        var url: URL
    }

    /// Spoken before the text.
    var label: String?
    var text: String
    var isHeading: Bool
    /// Something beside the text speaks it, so that only its links are left to say.
    var linksOnly: Bool
    var links: [Link]

    init(label: String?, text: MarkdownText, isHeading: Bool, linksOnly: Bool = false) {
        self.label = label
        self.text = text.string
        self.isHeading = isHeading
        self.linksOnly = linksOnly
        links = []
        for span in text.spans {
            guard case .link(let url) = span.target else { continue }
            if let last = links.last, last.url == url, NSMaxRange(last.range) == span.range.location {
                links[links.count - 1].range.length += span.range.length
            } else {
                links.append(Link(range: span.range, url: url))
            }
        }
    }

    /// Left to UIKit otherwise, which then reads line by line.
    var isOwn: Bool { linksOnly || label != nil || isHeading || !links.isEmpty }

    /// The one link that is all of the text.
    var onlyLink: Link? {
        guard links.count == 1, let link = links.first else { return nil }
        let rest = (text as NSString).replacingCharacters(in: link.range, with: "")
        return rest.allSatisfy(\.isWhitespace) ? link : nil
    }
}

/// A text with links, or one link in it.
final class MarkdownSpokenElement: UIAccessibilityElement {
    private weak var view: MarkdownTextView?
    private var range: NSRange
    private var url: URL?

    private init(_ view: MarkdownTextView) {
        self.view = view
        range = NSRange(location: 0, length: 0)
        super.init(accessibilityContainer: view)
    }

    override var accessibilityFrame: CGRect {
        get {
            guard let view else { return .zero }
            return UIAccessibility.convertToScreenCoordinates(view.rect(of: range), in: view)
        }
        set {}
    }

    override func accessibilityActivate() -> Bool {
        // Otherwise a double tap is a touch at the text's center, where a link may be.
        if let url { view?.follow(url) }
        return true
    }

    private struct Stop {
        var label: String?
        var value: String?
        var traits: UIAccessibilityTraits
        var range: NSRange
        var url: URL?
    }

    private static func stops(_ spoken: MarkdownSpoken) -> [Stop] {
        guard !spoken.links.isEmpty else { return [] }
        let header: UIAccessibilityTraits = spoken.isHeading ? .header : []
        let text = spoken.text as NSString
        let links = spoken.links.map { link in
            Stop(
                label: text.substring(with: link.range), value: nil, traits: .link,
                range: link.range, url: link.url)
        }
        if spoken.linksOnly { return links }
        if let link = spoken.onlyLink {
            let string = text.substring(with: link.range)
            return [Stop(
                label: spoken.label ?? string, value: spoken.label == nil ? nil : string,
                traits: header.union(.link), range: link.range, url: link.url)]
        }
        let all = Stop(
            label: spoken.label, value: spoken.text, traits: header.union(.staticText),
            range: NSRange(location: 0, length: text.length), url: nil)
        return [all] + links
    }

    /// `old` elements stay the same stops, as far as there are any.
    @MainActor
    static func elements(
        _ spoken: MarkdownSpoken, in view: MarkdownTextView, reusing old: [MarkdownSpokenElement]
    ) -> [MarkdownSpokenElement] {
        stops(spoken).enumerated().map { index, stop in
            let element = index < old.count ? old[index] : MarkdownSpokenElement(view)
            element.range = stop.range
            element.url = stop.url
            element.accessibilityLabel = stop.label
            element.accessibilityValue = stop.value
            element.accessibilityTraits = stop.traits
            return element
        }
    }
}

/// The notes on annotated passages are spoken with the text they are on.
extension MarkdownSpokenElement: AXCustomContentProvider {
    var accessibilityCustomContent: [AXCustomContent]! {
        get { view?.spokenNotes(in: range) ?? [] }
        set {}
    }
}

extension MarkdownTextView: AXCustomContentProvider {
    var accessibilityCustomContent: [AXCustomContent]! {
        get { spokenNotes(in: NSRange(location: 0, length: textStorage.length)) }
        set {}
    }

    /// "Note 2", with its note, for each passage that ends within `range`.
    func spokenNotes(in range: NSRange) -> [AXCustomContent] {
        // A control beside the text speaks it, and its notes with it.
        if spoken?.linksOnly == true { return [] }
        return badges.filter { NSLocationInRange($0.end, range) }.flatMap { badge in
            zip(badge.numbers, badge.notes).map { number, note in
                let content = AXCustomContent(label: "Note \(number)", value: note)
                content.importance = .high
                return content
            }
        }
    }
}
