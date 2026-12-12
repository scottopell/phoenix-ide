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
    /// `-seed-continued`: the conversation is the latest context of a ProductConversation
    /// continued twice; its cached Product History holds the two earlier contexts.
    static let continuedFlag = "-seed-continued"
    static let productId = "seeded-product"
    static let earlierRowIds = ["seeded-first", "seeded-second"]

    @MainActor
    static func seedIfRequested() {
        guard ProcessInfo.processInfo.arguments.contains(flag) else { return }
        let args = ProcessInfo.processInfo.arguments
        seed(count: args.firstIndex(of: countFlag).flatMap { args.indices.contains($0 + 1) ? Int(args[$0 + 1]) : nil } ?? 51,
             continued: args.contains(continuedFlag))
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
    static func seed(count: Int, continued: Bool = false) {
        let messages = FixtureScenario.heavyMessages().suffix(count).map { message -> Message in
            var copy = message
            copy.conversation_id = conversationId
            return copy
        }
        func conversation(_ extra: String) -> Conversation? {
            let json = """
                {"id":"\(conversationId)","slug":"\(conversationId)","title":"\(title)","transcript_generation":1,\(extra)
                 "message_count":\(messages.count),"state":{"type":"idle"},"created_at":"2025-01-02T03:04:05Z",
                 "updated_at":"2025-01-02T03:04:05Z"}
                """
            return try? JSONDecoder().decode(Conversation.self, from: Data(json.utf8))
        }
        // The list row says the conversation was continued, as the server's ProductConversation
        // list does; the session's conversation, as its stream sends it, does not.
        let continuation = continued
            ? #""product_conversation_id":"\#(productId)","chain_root_id":"\#(earlierRowIds[0])","#
            : ""
        guard let listed = conversation(continuation), let streamed = conversation("") else {
            assertionFailure("the seeded conversation does not decode")
            return
        }
        ConversationListStore.seedForUITesting([listed])
        ConversationSession.seedForUITesting(conversation: streamed, messages: Array(messages))
        if continued { seedHistory(latest: Array(messages)) }
    }

    /// The Product History of the continued conversation: two earlier contexts, each a
    /// few messages ending in its handoff, then the latest.
    @MainActor
    private static func seedHistory(latest: [Message]) {
        func message(_ row: String, _ index: Int, _ type: String, _ text: String) -> Message {
            Message(
                message_id: "\(row)-\(index)", conversation_id: row, sequence_id: Int64(index), message_type: type,
                content: type == "user" ? .object(["text": .string(text)]) : .array([.object(["type": .string("text"), "text": .string(text)])]),
                display_data: nil, created_at: "2025-01-01T0\(index):00:00Z")
        }
        let titles = ["Plan the drafts store", "Build the drafts store"]
        var segments: [ProductConversationSegment] = []
        for (ordinal, row) in earlierRowIds.enumerated() {
            let next = ordinal + 1 < earlierRowIds.count ? earlierRowIds[ordinal + 1] : conversationId
            segments.append(ProductConversationSegment(
                segment_ordinal: Int64(ordinal), transcript_row_id: row, slug: row, title: titles[ordinal],
                messages: [
                    message(row, 1, "user", "Context \(ordinal + 1): \(titles[ordinal].lowercased())."),
                    message(row, 2, "agent", "Working through context \(ordinal + 1). The store keeps a draft per row, with its relation and its notes."),
                    message(row, 3, "user", "Continue in a new context."),
                ],
                handoff: .completed(
                    predecessorTranscriptRowId: row, successorTranscriptRowId: next,
                    continuationMessageId: "\(row)-3", acceptedSuccessorMessageId: "\(next)-0",
                    summary: "Context \(ordinal + 1) handed off: \(titles[ordinal].lowercased()) is done.")))
        }
        segments.append(ProductConversationSegment(
            segment_ordinal: Int64(earlierRowIds.count), transcript_row_id: conversationId, slug: conversationId,
            title: title, messages: latest, handoff: nil))
        let snapshot = ProductConversationSnapshot(
            product_conversation_id: productId, close: nil, canonical_route: "/product-conversations/\(productId)",
            requested_transcript_row_id: conversationId,
            canonical_root: ProductConversationTranscriptRow(transcript_row_id: earlierRowIds[0], slug: earlierRowIds[0], title: titles[0]),
            ordinary_lifecycle: .open, latest_transcript_row_id: conversationId, writable_transcript_row_id: conversationId,
            updated_at: "2025-01-02T03:04:05Z", presentation: .state(displayName: title, presentationMode: "idle"),
            work_identity: nil, source: nil, chain_qa_compatibility: nil, segments: segments, before: nil, has_older: false,
            latest_opening: .none)
        _ = DiskStore.saveVersioned(
            CachedProductHistory(snapshot: snapshot, fetchedAt: Date()),
            name: ProductHistorySnapshotStore.cacheName(productConversationId: productId),
            version: ProductHistorySnapshotStore.schemaVersion)
    }
}
#endif
