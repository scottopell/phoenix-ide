import SwiftUI
import UIKit

/// A view that draws text blocks of a message and brings a passage of one into view.
@MainActor
protocol MarkdownJumpTarget: UIView {
    /// Takes the jump if it draws the jump's block, and reveals the passage at its next
    /// layout in a window. False when it no longer draws that block.
    func accept(_ jump: MarkdownJump) -> Bool
}

/// The text blocks a transcript draws, by message and block. The transcript hands a jump
/// to the block that draws it once it has brought the block's row in; a block not yet
/// drawn takes it when it registers.
@MainActor
final class MarkdownJumpTargets {
    private struct Key: Hashable {
        let messageID: String
        let blockIndex: Int
    }

    private final class Target {
        weak var view: (any MarkdownJumpTarget)?
        init(_ view: any MarkdownJumpTarget) { self.view = view }
    }

    private var targets: [Key: Target] = [:]
    private var pending: MarkdownJump?

    func register(_ view: any MarkdownJumpTarget, messageID: String, blockIndex: Int) {
        let key = Key(messageID: messageID, blockIndex: blockIndex)
        if targets[key]?.view !== view { targets[key] = Target(view) }
        if let jump = pending, Key(messageID: jump.messageID, blockIndex: jump.blockIndex) == key, view.accept(jump) {
            pending = nil
        }
    }

    func jump(_ jump: MarkdownJump) {
        let key = Key(messageID: jump.messageID, blockIndex: jump.blockIndex)
        pending = targets[key]?.view?.accept(jump) == true ? nil : jump
    }

    /// Drops a jump still waiting for its block once its message is no longer drawn.
    func keepPending(while drawn: (String) -> Bool) {
        if let jump = pending, !drawn(jump.messageID) { pending = nil }
    }

    #if DEBUG
    var pendingForTesting: MarkdownJump? { pending }
    #endif
}

private struct MarkdownJumpTargetsKey: EnvironmentKey {
    static let defaultValue: MarkdownJumpTargets? = nil
}

extension EnvironmentValues {
    /// Where the transcript's text blocks register for its jumps. Nil outside a
    /// transcript, where a block takes `markdownJump` itself.
    var markdownJumpTargets: MarkdownJumpTargets? {
        get { self[MarkdownJumpTargetsKey.self] }
        set { self[MarkdownJumpTargetsKey.self] = newValue }
    }
}
