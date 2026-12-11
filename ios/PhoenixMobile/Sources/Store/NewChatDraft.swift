import Foundation

/// What is typed into New before Create, per server (REQ-IOS-009): its text, directory,
/// model and effort, kept when the form is closed or the app ends. Images are kept
/// only once Create saves the request. Apart from the transcript rows' drafts and
/// from the saved creation record.
struct NewChatDraft: Codable, Equatable, Sendable {
    var cwd = ""
    var text = ""
    var model: String?
    var effort: String?

    var isEmpty: Bool {
        cwd.trimmingCharacters(in: .whitespaces).isEmpty
            && text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    static let storeName = "new-chat-drafts"
    static let schemaVersion = 1

    /// By server, as `ConversationCreation.identity` spells it.
    @MainActor private static var all: [String: NewChatDraft] {
        DiskStore.loadVersioned([String: NewChatDraft].self, name: storeName, version: schemaVersion) ?? [:]
    }

    @MainActor static func load(server: String) -> NewChatDraft? {
        all[ConversationCreation.identity(server)]
    }

    /// An empty draft is not kept. False when it could not be written.
    @discardableResult @MainActor
    static func save(_ draft: NewChatDraft, server: String) -> Bool {
        var drafts = all
        let key = ConversationCreation.identity(server)
        guard drafts[key] != (draft.isEmpty ? nil : draft) else { return true }
        drafts[key] = draft.isEmpty ? nil : draft
        if drafts.isEmpty {
            DiskStore.remove(name: storeName)
            return true
        }
        return DiskStore.saveVersioned(drafts, name: storeName, version: schemaVersion)
    }

    /// How many servers' New forms hold a typed first message: what clearing local data
    /// would lose. Nil when the stored forms cannot be read, so may hold one.
    @MainActor static func unsentCount() -> Int? {
        switch DiskStore.loadVersionedResult([String: NewChatDraft].self, name: storeName, version: schemaVersion) {
        case .missing: return 0
        case .value(let drafts):
            return drafts.values.filter { !$0.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }.count
        case .incompatible, .unreadable: return nil
        }
    }

    /// The chat was published, or the user discarded it.
    @MainActor static func clear(server: String) {
        save(NewChatDraft(), server: server)
    }
}
