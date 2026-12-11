import Foundation
import Observation

/// A locally-authored message that has not yet been confirmed by
/// authoritative server history. Implements the client-side delivery
/// contract in specs/user_message_queue/user_message_queue.allium:
/// `localId` doubles as the POST `message_id`, so retries are idempotent
/// and reconciliation joins that submitted identity to server history.
struct OutboxEntry: Codable, Identifiable, Equatable, Sendable {
    enum Status: String, Codable, Sendable {
        /// Authored; awaiting send or awaiting reflection in server history.
        case pending
        /// The server definitively rejected the send; manual retry required.
        case failed
        /// Accepted onto the steering queue (conversation was busy).
        case steeringQueued
        /// The server accepted the POST but the message hasn't shown up in
        /// history within the expected window — surfaced with a retry
        /// affordance instead of an indefinite spinner.
        case recoverableInconsistency
        /// Terminal: observed in authoritative history.
        case reconciled
        /// Terminal: user discarded the entry.
        case dismissed
    }

    var localId: String
    var conversationId: String
    var text: String
    var images: [ImagePayload]
    var status: Status
    var acceptedByServer: Bool
    var createdAt: Date
    /// When the server accepted the POST. The staleness window for the
    /// recoverable-inconsistency surface runs from here, not createdAt — a
    /// message composed offline an hour ago and accepted just now deserves
    /// the full window before being flagged. Optional: pre-acceptance
    /// entries (and rows persisted before this field existed) have none;
    /// absent-with-accepted falls back to createdAt.
    var acceptedAt: Date?
    var lastError: String?
    var attemptCount: Int
    /// Made from a draft's recorded submission (REQ-IOS-026): withheld while that
    /// draft cannot be read or still holds the submission, until the server accepts
    /// it. Only ever absent or true.
    // owned: entries from before drafts had no mark; absent is unmarked, no migration owed.
    var fromRecordedDraft: Bool?

    var id: String { localId }

    var isVisible: Bool {
        status != .reconciled && status != .dismissed
    }

    func isReflected(in authoritativeMessageIds: Set<String>) -> Bool {
        authoritativeMessageIds.contains(localId)
            || authoritativeMessageIds.contains("\(conversationId):\(localId)")
    }
}

/// Per-conversation persistent outbox. Entries survive app restarts and
/// render immediately on conversation open, so a message queued in a tunnel
/// is never lost — it sends when connectivity returns.
@MainActor
@Observable
final class Outbox {
    enum StoredContents: Equatable {
        case empty
        case hasVisibleEntries
        case inaccessible
    }

    let conversationId: String
    private(set) var entries: [OutboxEntry] = [] {
        // Views showing other rows' queues read them again.
        didSet { if entries != oldValue { DraftRelations.shared.changed() } }
    }
    private var suppressedMessageIds: Set<String> = []
    /// False when the last disk write failed (storage full/unavailable).
    /// Queued entries then exist in memory only — the UI warns that they
    /// won't survive an app restart. Cleared by the next successful write.
    private(set) var persistenceHealthy = true
    private var storageWritable = true
    private var unreadableAtLoad = false
    private let writer: VersionedDiskWriter
    private var latestPersistenceRevision = 0

    /// v1 stores visible OutboxEntry values in a versioned envelope.
    static let schemaVersion = 1

    private var storeName: String { "outbox-\(conversationId)" }

    init(conversationId: String) {
        self.conversationId = conversationId
        self.writer = DiskStore.versionedWriter(
            name: "outbox-\(conversationId)", version: Self.schemaVersion)
        // Rehydrate only entries tagged with this conversation — a foreign
        // entry can never reconcile here and must not render (spec rule
        // RehydrateQueueForConversationOnly).
        switch DiskStore.loadVersionedResult(
            [OutboxEntry].self, name: storeName, version: Self.schemaVersion)
        {
        case .missing:
            entries = []
        case .value(let loaded):
            entries = loaded.filter { $0.conversationId == conversationId && $0.isVisible }
        case .incompatible, .unreadable:
            entries = []
            persistenceHealthy = false
            storageWritable = false
            unreadableAtLoad = true
        }
    }

    var visibleEntries: [OutboxEntry] {
        entries.filter { $0.isVisible && !$0.isReflected(in: suppressedMessageIds) }
    }

    var hasSendableEntries: Bool {
        entries.contains { $0.status == .pending && !$0.acceptedByServer }
    }

    /// The visible entries a row's stored queue holds, read without opening the row; nil
    /// when the queue cannot be read.
    static func storedVisibleEntries(conversationId: String) -> [OutboxEntry]? {
        switch DiskStore.loadVersionedResult(
            [OutboxEntry].self, name: "outbox-\(conversationId)", version: Self.schemaVersion)
        {
        case .missing: return []
        case .value(let entries): return entries.filter { $0.conversationId == conversationId && $0.isVisible }
        case .incompatible, .unreadable: return nil
        }
    }

    static func storedContents(conversationId: String) -> StoredContents {
        let name = "outbox-\(conversationId)"
        switch DiskStore.loadVersionedResult(
            [OutboxEntry].self, name: name, version: Self.schemaVersion)
        {
        case .missing:
            return .empty
        case .value(let entries):
            return entries.contains {
                $0.conversationId == conversationId && $0.isVisible
            } ? .hasVisibleEntries : .empty
        case .incompatible, .unreadable:
            return .inaccessible
        }
    }

    /// True only when this write, or a newer one, reached the disk with every
    /// visible entry as it was then: a superseded revision writes again.
    @discardableResult
    private func persist() async -> Bool {
        guard storageWritable else {
            persistenceHealthy = false
            return false
        }
        while true {
            let revision = writer.reserveRevision()
            latestPersistenceRevision = revision
            let snapshot = entries.filter(\.isVisible)
            let receipt = await writer.saveReceipt(snapshot, revision: revision)
            switch receipt {
            case .written:
                if latestPersistenceRevision == revision { persistenceHealthy = true }
                return true
            case .failed:
                if latestPersistenceRevision == revision { persistenceHealthy = false }
                return false
            case .superseded:
                continue
            }
        }
    }

    private func persistEventually() {
        guard storageWritable else {
            persistenceHealthy = false
            return
        }
        let revision = writer.reserveRevision()
        latestPersistenceRevision = revision
        let snapshot = entries.filter(\.isVisible)
        Task {
            let saved = await writer.save(snapshot, revision: revision)
            guard latestPersistenceRevision == revision else { return }
            persistenceHealthy = saved
        }
    }

    /// Re-establish the enqueue-before-POST durability point immediately
    /// before delivery. A transiently failed enqueue write can recover here;
    /// a continuing failure keeps every entry unsendable.
    func prepareForDelivery() async -> Bool {
        await persist()
    }

    func flushPersistence() async -> Bool {
        await persist()
    }

    private func invalidateForRemoval() -> Int {
        unreadableAtLoad = false
        entries.removeAll()
        suppressedMessageIds.removeAll()
        persistenceHealthy = true
        storageWritable = false
        let revision = writer.reserveRevision()
        latestPersistenceRevision = revision
        return revision
    }

    /// A hard-deleted conversation owns no remaining local delivery state.
    func clear() {
        let revision = invalidateForRemoval()
        Task { await writer.remove(revision: revision) }
    }

    /// Invalidate every queued write and wait until the revision fence has
    /// removed this store. Later-arriving older writes are rejected.
    func clearAndWait() async {
        let revision = invalidateForRemoval()
        await writer.remove(revision: revision)
    }

    private func update(_ localId: String, _ mutate: (inout OutboxEntry) -> Void) {
        guard let idx = entries.firstIndex(where: { $0.localId == localId }) else { return }
        mutate(&entries[idx])
        persistEventually()
    }

    // MARK: - Contract transitions

    /// EnqueueLocalMessage: the entry exists (and persists) before any POST
    /// is attempted, so navigation or connection loss cannot erase the
    /// user's words. Nil when the write did not reach the disk; the entry is
    /// then in memory only.
    func enqueue(text: String, images: [ImagePayload] = []) async -> OutboxEntry? {
        let entry = append(localId: UUID().uuidString.lowercased(), text: text, images: images)
        return await persist() ? entry : nil
    }

    /// Adds an entry under a chosen local id and reports whether it reached the
    /// disk. Not durable: the entry is in memory only, and `persistAgain` retries.
    func enqueueDurably(
        localId: String, text: String, images: [ImagePayload], fromRecordedDraft: Bool
    ) async -> Bool {
        if !entries.contains(where: { $0.localId == localId }) {
            var entry = append(localId: localId, text: text, images: images)
            if fromRecordedDraft {
                entry.fromRecordedDraft = true
                entries[entries.count - 1] = entry
            }
        }
        return await persist()
    }

    /// Writes the entries again, reporting whether they reached the disk.
    func persistAgain() async -> Bool {
        await persist()
    }

    /// Whether this outbox, in memory, holds the entry in any visible status.
    func containsVisible(_ localId: String) -> Bool {
        entries.contains { $0.localId == localId && $0.isVisible }
    }

    /// Whether the stored outbox can be read and written: false when the file is
    /// unreadable or newer, or this instance cannot write.
    var isReadable: Bool {
        reloadIfItBecameReadable()
        return storageWritable && Self.storedContents(conversationId: conversationId) != .inaccessible
    }

    /// A store unreadable when loaded is loaded again once it can be read, so that a
    /// recovery waiting on it can go on. A store cleared on purpose stays closed.
    private func reloadIfItBecameReadable() {
        guard unreadableAtLoad, !storageWritable else { return }
        let loaded: [OutboxEntry]
        switch DiskStore.loadVersionedResult([OutboxEntry].self, name: storeName, version: Self.schemaVersion) {
        case .missing: loaded = []
        case .value(let stored): loaded = stored
        case .incompatible, .unreadable: return
        }
        let known = Set(entries.map(\.localId))
        entries += loaded.filter { $0.conversationId == conversationId && $0.isVisible && !known.contains($0.localId) }
        unreadableAtLoad = false
        storageWritable = true
        persistenceHealthy = true
    }

    /// Whether the stored outbox holds the entry in any visible status.
    func persistedContainsVisible(_ localId: String) -> Bool {
        guard case .value(let stored) = DiskStore.loadVersionedResult(
            [OutboxEntry].self, name: storeName, version: Self.schemaVersion)
        else { return false }
        return stored.contains { $0.localId == localId && $0.isVisible }
    }

    @discardableResult
    private func append(localId: String, text: String, images: [ImagePayload]) -> OutboxEntry {
        let entry = OutboxEntry(
            localId: localId,
            conversationId: conversationId,
            text: text,
            images: images,
            status: .pending,
            acceptedByServer: false,
            createdAt: Date(),
            acceptedAt: nil,
            lastError: nil,
            attemptCount: 0)
        entries.append(entry)
        return entry
    }

    func markAttempted(_ localId: String) {
        update(localId) { $0.attemptCount += 1 }
    }

    /// PostAcceptedAsSteeringQueued / PostAcceptedAsPendingReflection.
    /// Terminal entries are immune: a replayed steer_message_queued event
    /// (SSE pending-events ring) or a POST completing after dismissal must
    /// not resurrect an entry the user discarded or that already reconciled.
    func markAccepted(_ localId: String, steering: Bool) {
        update(localId) { entry in
            guard entry.isVisible else { return }
            entry.acceptedByServer = true
            entry.acceptedAt = Date()
            entry.fromRecordedDraft = nil
            entry.lastError = nil
            if steering {
                entry.status = .steeringQueued
            }
            // Non-steering accept stays `pending` until authoritative
            // history reflects it (reconcile below).
        }
    }

    /// PostFailedIsRetryable — for definitive server rejections. Transport
    /// failures (offline, timeouts) do NOT call this: those entries stay
    /// `pending` and are auto-retried when connectivity returns, which is
    /// safe because message_id makes resends idempotent.
    func markFailed(_ localId: String, error: String) {
        update(localId) { entry in
            guard entry.isVisible else { return }
            entry.status = .failed
            entry.lastError = error
        }
    }

    /// RetryFailedMessage. Clears `acceptedByServer` so the drain loop
    /// (which skips already-accepted entries) actually re-POSTs — safe by
    /// message_id idempotency, and required for the recoverable-
    /// inconsistency path where the previous accept evidently went nowhere.
    func retry(_ localId: String) {
        update(localId) { entry in
            guard entry.status == .failed || entry.status == .recoverableInconsistency else {
                return
            }
            entry.status = .pending
            entry.acceptedByServer = false
            entry.acceptedAt = nil
            entry.lastError = nil
        }
    }

    /// DismissLocalMessage.
    func dismiss(_ localId: String) async {
        guard let idx = entries.firstIndex(where: { $0.localId == localId }) else { return }
        entries[idx].status = .dismissed
        _ = await persist()
    }

    /// Hide a local bubble as soon as authoritative history reflects it.
    /// This is deliberately memory-only: durable reconciliation still waits
    /// until the matching conversation snapshot is safely on disk.
    func suppress(authoritativeMessageIds: Set<String>) {
        suppressedMessageIds.formUnion(authoritativeMessageIds)
    }
    /// AuthoritativeMessageReconcilesQueueEntry: an entry reflected by the
    /// server's exact or conversation-scoped canonical identity is done.
    /// Applies to fresh sends, steering-queued sends, and rehydrated
    /// entries after an app restart alike.
    func reconcile(authoritativeMessageIds: Set<String>) {
        var changed = false
        for idx in entries.indices {
            let entry = entries[idx]
            if entry.isVisible && entry.isReflected(in: authoritativeMessageIds) {
                entries[idx].status = .reconciled
                changed = true
            }
        }
        if changed { persistEventually() }
    }

    /// AcceptedButCausallyProvenMissingBecomesRecoverable, approximated by
    /// time: a non-steering entry the server accepted that still hasn't
    /// appeared in history after `window` seconds is surfaced with a retry
    /// affordance rather than left spinning forever. The window runs from
    /// acceptance, not composition. Steering-queued entries are exempt —
    /// they legitimately wait for the current turn to finish.
    func surfaceStaleAcceptedEntries(window: TimeInterval = 60) {
        var changed = false
        let cutoff = Date().addingTimeInterval(-window)
        for idx in entries.indices {
            let entry = entries[idx]
            if entry.acceptedByServer,
               entry.status == .pending,
               (entry.acceptedAt ?? entry.createdAt) < cutoff {
                entries[idx].status = .recoverableInconsistency
                changed = true
            }
        }
        if changed { persistEventually() }
    }
}
