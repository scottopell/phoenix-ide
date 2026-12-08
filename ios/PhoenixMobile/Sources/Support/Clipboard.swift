import UIKit

/// Where copying puts text: the system's general pasteboard, which other apps, and a
/// simulator's host, also write. Tests give it a pasteboard of their own.
@MainActor
enum Clipboard {
    static var pasteboard: UIPasteboard = .general
}
