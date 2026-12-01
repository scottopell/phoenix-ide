import Foundation

/// When a conversation on screen advances the server's read cursor
/// (REQ-IOS-023). Opening it acknowledges, in one attempt. Everything after,
/// that attempt failing included, only observes: an acknowledgement sent later
/// could clear an unread mark made since.
///
/// One attempt runs at a time and at most one per `interval`; triggers that
/// arrive meanwhile become one more. Leaving the screen cancels it.
@MainActor
final class ReadCursor {
    /// Test seam.
    static var interval: Duration = .seconds(5)

    private var rowId: String?
    private var isOpening = true
    private var isOnScreen = false
    private var task: Task<Void, Never>?
    private var triggeredAgain = false

    nonisolated init() {}

    func appeared() { isOnScreen = true }

    func disappeared() {
        isOnScreen = false
        stop()
    }

    func stop() {
        task?.cancel()
        task = nil
        triggeredAgain = false
    }

    /// `attempt` must check for cancellation before it sends anything.
    func trigger(
        rowId: String, attempt: @escaping @MainActor (ProductConversationReadAdvance) async -> Void
    ) {
        // A view can be handed another conversation without being replaced.
        if rowId != self.rowId {
            stop()
            self.rowId = rowId
            isOpening = true
        }
        guard isOnScreen else { return }
        guard task == nil else {
            triggeredAgain = true
            return
        }
        task = Task {
            repeat {
                triggeredAgain = false
                let advance: ProductConversationReadAdvance = isOpening ? .acknowledged : .observed
                isOpening = false
                await attempt(advance)
                try? await Task.sleep(for: Self.interval)
                // Cancelled: `task` is no longer this one.
                guard !Task.isCancelled else { return }
            } while triggeredAgain
            task = nil
        }
    }
}
