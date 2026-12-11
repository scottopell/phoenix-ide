#if DEBUG
import Foundation

/// `-seed-heavy-cache`: the app's own cache holds one conversation, the last page of the
/// dev server's seeded 484-message shape, as a session leaves it after a sync. With a
/// server that cannot be reached, opening it shows those rows as soon as it appears.
enum FixtureSeededCache {
    static let flag = "-seed-heavy-cache"
    /// `-seed-heavy-count <n>`: the last n of the 484 messages, 51 by default (a first page).
    static let countFlag = "-seed-heavy-count"
    static let conversationId = "seeded-heavy"
    static let title = "Seeded heavy conversation"

    @MainActor
    static func seedIfRequested() {
        guard ProcessInfo.processInfo.arguments.contains(flag) else { return }
        let args = ProcessInfo.processInfo.arguments
        seed(count: args.firstIndex(of: countFlag).flatMap { args.indices.contains($0 + 1) ? Int(args[$0 + 1]) : nil } ?? 51)
        if args.contains(otherDraftFlag) { seedOtherDraft() }
    }

    /// `-seed-other-draft`: an earlier transcript of the same ProductConversation holds an
    /// unsent draft, with a note and an image, shown read-only above the composer.
    static let otherDraftFlag = "-seed-other-draft"

    @MainActor
    static func seedOtherDraft() {
        let relation = DraftRelation(product_conversation_id: "seeded-heavy-product", source: .list)
        ComposerDraft.shared(rowId: conversationId).supply(relation)
        let other = ComposerDraft.shared(rowId: "\(conversationId)-earlier")
        other.text = "Before we ship, double-check the migration on staging and note anything the release notes should say."
        other.images = [ImagePayload(data: redSquare, media_type: "image/png")]
        other.supply(relation)
        let anchor = DraftTextAnchor(message_id: "m", sequence_id: 1, block_index: 0, utf16_start: 0, utf16_end: 5, quotation: "Heavy")
        if other.startNote(at: anchor) { other.editUnfinishedNote("Ask about the rollback") }
        // And a send of that transcript the server refused.
        Task {
            let outbox = Outbox(conversationId: "\(conversationId)-earlier")
            if let entry = await outbox.enqueue(text: "Ship it once the migration is checked.") {
                outbox.markFailed(entry.localId, error: "The conversation moved on")
                _ = await outbox.flushPersistence()
            }
        }
    }

    /// A 2x2 red PNG.
    private static let redSquare = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAFklEQVR4nGP8z8Dwn4GBgYGJAQoAAP//AwB0BAGZ6Rk4WQAAAABJRU5ErkJggg=="

    /// Seeds the cache with the last `count` of the 484 messages.
    @MainActor
    static func seed(count: Int) {
        let messages = FixtureScenario.heavyMessages().suffix(count).map { message -> Message in
            var copy = message
            copy.conversation_id = conversationId
            return copy
        }
        let json = """
            {"id":"\(conversationId)","slug":"\(conversationId)","title":"\(title)","transcript_generation":1,
             "message_count":\(messages.count),"state":{"type":"idle"},"created_at":"2025-01-02T03:04:05Z",
             "updated_at":"2025-01-02T03:04:05Z"}
            """
        guard let conversation = try? JSONDecoder().decode(Conversation.self, from: Data(json.utf8)) else {
            assertionFailure("the seeded conversation does not decode")
            return
        }
        ConversationListStore.seedForUITesting([conversation])
        ConversationSession.seedForUITesting(conversation: conversation, messages: Array(messages))
    }
}
#endif
