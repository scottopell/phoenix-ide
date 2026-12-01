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
    private let range: NSRange
    private let url: URL?

    init(_ view: MarkdownTextView, range: NSRange, url: URL?) {
        self.view = view
        self.range = range
        self.url = url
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

    @MainActor
    static func elements(_ spoken: MarkdownSpoken, in view: MarkdownTextView) -> [MarkdownSpokenElement] {
        guard !spoken.links.isEmpty else { return [] }
        let header: UIAccessibilityTraits = spoken.isHeading ? .header : []
        let text = spoken.text as NSString
        let whole = NSRange(location: 0, length: text.length)
        func element(_ link: MarkdownSpoken.Link) -> MarkdownSpokenElement {
            let element = MarkdownSpokenElement(view, range: link.range, url: link.url)
            element.accessibilityLabel = text.substring(with: link.range)
            element.accessibilityTraits = .link
            return element
        }
        if spoken.linksOnly { return spoken.links.map { element($0) } }
        if let link = spoken.onlyLink {
            let element = MarkdownSpokenElement(view, range: link.range, url: link.url)
            let string = text.substring(with: link.range)
            element.accessibilityLabel = spoken.label ?? string
            element.accessibilityValue = spoken.label == nil ? nil : string
            element.accessibilityTraits = header.union(.link)
            return [element]
        }
        let all = MarkdownSpokenElement(view, range: whole, url: nil)
        all.accessibilityLabel = spoken.label
        all.accessibilityValue = spoken.text
        all.accessibilityTraits = header.union(.staticText)
        return [all] + spoken.links.map { element($0) }
    }
}
