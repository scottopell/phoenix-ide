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
    }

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
