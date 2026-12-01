import Foundation

/// When a conversation on screen advances the server's read cursor
/// (REQ-IOS-023). Opening it acknowledges, in one attempt. Everything after,
/// that attempt failing included, only observes: an acknowledgement sent later
/// could clear an unread mark made since.
///
/// One attempt runs at a time. A later trigger waits for `debounce` of quiet, so
/// that a burst of messages is one attempt and its last message is soon read, but
/// for no longer than `floor`. Leaving the screen cancels what is waiting.
@MainActor
final class ReadCursor {
    /// Test seams.
    static var debounce: Duration = .seconds(1)
    static var floor: Duration = .seconds(5)

    private var rowId: String?
    private var isOpening = true
    private var isOnScreen = false
    private var task: Task<Void, Never>?
    private var lastTrigger = ContinuousClock.now
    private var triggers = 0

    nonisolated init() {}

    func appeared() { isOnScreen = true }

    func disappeared() {
        isOnScreen = false
        stop()
    }

    /// The user opened this conversation again without leaving it, so the
    /// next attempt acknowledges, at once.
    func reopened() {
        stop()
        isOpening = true
    }

    func stop() {
        task?.cancel()
        task = nil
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
        lastTrigger = .now
        triggers += 1
        guard task == nil else { return }
        // A cancelled task returns without touching state: it is a later one's by then.
        task = Task {
            var handled: Int
            repeat {
                if !isOpening {
                    let latest = ContinuousClock.now + Self.floor
                    while ContinuousClock.now < min(lastTrigger + Self.debounce, latest), !Task.isCancelled {
                        try? await Task.sleep(until: min(lastTrigger + Self.debounce, latest), clock: .continuous)
                    }
                }
                guard !Task.isCancelled else { return }
                handled = triggers
                let advance: ProductConversationReadAdvance = isOpening ? .acknowledged : .observed
                isOpening = false
                await attempt(advance)
                guard !Task.isCancelled else { return }
            } while triggers != handled
            task = nil
        }
    }
}
