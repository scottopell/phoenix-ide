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

    /// The menu for a link drawn in `view`. No preview: a preview would load the page
    /// without being asked to.
    static func configuration(
        for url: URL, in view: UIView, open: @escaping () -> Void
    ) -> UIContextMenuConfiguration {
        UIContextMenuConfiguration(identifier: nil, previewProvider: nil) { [weak view] _ in
            menu(for: url, open: open, share: { share(url, from: view) })
        }
    }

    private static func share(_ url: URL, from view: UIView?) {
        guard let view, let controller = view.window?.rootViewController else { return }
        let sheet = UIActivityViewController(activityItems: [url], applicationActivities: nil)
        sheet.popoverPresentationController?.sourceView = view
        (controller.presentedViewController ?? controller).present(sheet, animated: true)
    }
}
