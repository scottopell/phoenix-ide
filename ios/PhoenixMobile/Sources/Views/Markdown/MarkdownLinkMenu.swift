import SafariServices
import UIKit

/// A link's menu, item for item the one the system shows for a link in a text view:
/// for text drawn without one.
@MainActor
enum MarkdownLinkMenu {
    static func menu(for url: URL, open: @escaping () -> Void, share: @escaping () -> Void) -> UIMenu {
        var items = [UIAction(title: "Open Link", image: UIImage(systemName: "safari")) { _ in open() }]
        if SSReadingList.supportsURL(url) {
            items.append(UIAction(title: "Add to Reading List", image: UIImage(systemName: "eyeglasses")) { _ in
                try? SSReadingList.default()?.addItem(with: url, title: nil, previewText: nil)
            })
        }
        items.append(UIAction(title: "Copy Link", image: UIImage(systemName: "link")) { _ in
            Clipboard.pasteboard.url = url
        })
        items.append(UIAction(title: "Share…", image: UIImage(systemName: "square.and.arrow.up")) { _ in share() })
        return UIMenu(children: items)
    }
}
