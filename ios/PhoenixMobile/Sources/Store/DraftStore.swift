import Foundation
import Observation

/// Where an annotation points in a message (REQ-IOS-025).
struct DraftTextAnchor: Codable, Equatable, Sendable {
    var message_id: String
    var sequence_id: Int64
    var block_index: Int
    var utf16_start: Int
    var utf16_end: Int
    var quotation: String
}

struct DraftAnnotation: Codable, Equatable, Sendable {
    var number: Int
    var anchor: DraftTextAnchor
    var note: String
}

struct DraftUnfinishedNote: Codable, Equatable, Sendable {
    var anchor: DraftTextAnchor
    var note: String
}

/// A ProductConversation the server placed this row in, and which response said so.
struct DraftRelation: Codable, Equatable, Sendable {
    enum Source: String, Codable, Sendable {
        case list
        case productHistory = "product_history"
        case lookup
    }

    var product_conversation_id: String
    var source: Source
}

/// Contents owned by a send whose handoff to the queue is not complete.
struct DraftSubmission: Codable, Equatable, Sendable {
    enum Stage: String, Codable, Sendable {
        case recording, queued, clearing, recovering
    }

    var local_id: String
    var text: String
    var images: [ImagePayload]
    var annotations: [DraftAnnotation]
    var stage: Stage
}

/// One transcript row's composer draft, as stored (REQ-IOS-026,
/// `specs/ios_client/ios_draft.allium`). Annotations, the unfinished note, the
/// relation and the submission are part of the stored shape from the start.
struct StoredDraft: Codable, Equatable, Sendable {
    var text = ""
    var images: [ImagePayload] = []
    var highest_annotation_number = 0
    var annotations: [DraftAnnotation] = []
    // owned: absent while there is none; nil is the only meaning.
    var unfinished_note: DraftUnfinishedNote?
    var relation: DraftRelation?
    var submission: DraftSubmission?

    var isEmpty: Bool {
        text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && images.isEmpty && annotations.isEmpty && unfinished_note == nil && submission == nil
    }
}

/// A transcript row's composer draft, kept across navigation, backgrounding and
/// relaunch. Changes are saved within a second, and at once when asked.
@MainActor
@Observable
final class ComposerDraft {
    /// Whether the draft can be kept on this device.
    enum Durability: Equatable {
        case saved
        /// The last save failed; the draft is in memory only until a later save works.
        case unsaved
        /// The stored draft is unreadable or from a newer app version. An empty
        /// draft stands in for it until the process ends, and is never written.
        case standIn
    }

    static let version = 1
    static let saveDelay: Duration = .seconds(1)

    let rowId: String
    private(set) var stored: StoredDraft
    private(set) var durability: Durability

    var text: String {
        get { stored.text }
        set { change { $0.text = newValue } }
    }

    var images: [ImagePayload] {
        get { stored.images }
        set { change { $0.images = newValue } }
    }

    @ObservationIgnored private let writer: VersionedDiskWriter
    @ObservationIgnored private var pendingSave: Task<Void, Never>?
    @ObservationIgnored private var dirty = false

    /// Rows whose stored draft an in-memory one stands in for, for the rest of the process.
    private static var standIns: Set<String> = []

    static func fileName(rowId: String) -> String { "draft-\(rowId)" }

    init(rowId: String) {
        self.rowId = rowId
        writer = DiskStore.versionedWriter(
            name: Self.fileName(rowId: rowId), version: Self.version,
            protection: DiskFileProtection(excludedFromBackup: true, untilFirstUnlock: true))
        if Self.standIns.contains(rowId) {
            stored = StoredDraft()
            durability = .standIn
            return
        }
        switch DiskStore.loadVersionedResult(StoredDraft.self, name: Self.fileName(rowId: rowId), version: Self.version) {
        case .missing:
            stored = StoredDraft()
            durability = .saved
        case .value(let draft):
            stored = draft
            durability = .saved
        case .incompatible, .unreadable:
            Self.standIns.insert(rowId)
            stored = StoredDraft()
            durability = .standIn
        }
    }

    /// Empties what was handed to the queue, keeping what changed since.
    func clear(sentText: String, sentImages: [ImagePayload]) {
        change {
            if $0.text == sentText { $0.text = "" }
            if $0.images == sentImages { $0.images = [] }
        }
    }

    /// Saves a pending change now: the conversation closes, the app leaves the
    /// foreground, or the user sends.
    func saveNow() async {
        pendingSave?.cancel()
        pendingSave = nil
        await save()
    }

    private func change(_ edit: (inout StoredDraft) -> Void) {
        var next = stored
        edit(&next)
        guard next != stored else { return }
        stored = next
        guard durability != .standIn else { return }
        dirty = true
        guard pendingSave == nil else { return }
        pendingSave = Task { [weak self] in
            try? await Task.sleep(for: Self.saveDelay)
            guard !Task.isCancelled, let self else { return }
            self.pendingSave = nil
            await self.save()
        }
    }

    private func save() async {
        guard dirty, durability != .standIn else { return }
        dirty = false
        let revision = writer.reserveRevision()
        let snapshot = stored
        let receipt = snapshot.isEmpty
            ? await writer.removeReceipt(revision: revision)
            : await writer.saveReceipt(snapshot, revision: revision)
        switch receipt {
        case .written:
            if !dirty { durability = .saved }
        case .superseded:
            break
        case .failed:
            // Kept in memory, and tried again with the next change.
            durability = .unsaved
            dirty = true
        }
    }

    func standInForTesting() { Self.standIns.insert(rowId) }
    static func forgetStandInsForTesting() { standIns = [] }
}
