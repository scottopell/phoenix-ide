import Foundation

/// Advances the server's read cursor for one visit to a conversation: one
/// acknowledgement, then observations, which never clear an unread mark.
/// Triggers that arrive while a request is out become one more request.
@MainActor
final class ReadCursor {
    private var acknowledgedId: String?
    private var isAdvancing = false
    private var triggeredAgain = false
    /// A row the list never names must not refetch the list on every message.
    private var refreshesLeft = 3

    nonisolated init() {}

    /// `identity` is read again after every wait. `refresh` fetches what
    /// supplies it, and returns whether it did.
    func advance(
        identity: () -> String?,
        refresh: () async -> Bool,
        send: (String, ProductConversationReadAdvance) async -> Bool
    ) async {
        guard !isAdvancing else {
            triggeredAgain = true
            return
        }
        isAdvancing = true
        defer { isAdvancing = false }
        repeat {
            if identity() == nil, refreshesLeft > 0, await refresh() {
                refreshesLeft -= 1
            }
            triggeredAgain = false
            guard let id = identity() else { continue }
            let advance: ProductConversationReadAdvance =
                acknowledgedId == id ? .observed : .acknowledged
            if await send(id, advance), advance == .acknowledged { acknowledgedId = id }
        } while triggeredAgain
    }
}
