import Foundation
import os
import Observation

/// Where an annotation points in a message (REQ-IOS-025): from `utf16_start` in the block
/// `block_index` to `utf16_end` in the block `end_block_index`.
struct DraftTextAnchor: Codable, Equatable, Sendable {
    var message_id: String
    var sequence_id: Int64
    var block_index: Int
    var utf16_start: Int
    var end_block_index: Int
    var utf16_end: Int
    var quotation: String

    /// On a passage within one block, unless `end_block_index` names another.
    init(
        message_id: String, sequence_id: Int64, block_index: Int, utf16_start: Int,
        end_block_index: Int? = nil, utf16_end: Int, quotation: String
    ) {
        self.message_id = message_id
        self.sequence_id = sequence_id
        self.block_index = block_index
        self.utf16_start = utf16_start
        self.end_block_index = end_block_index ?? block_index
        self.utf16_end = utf16_end
        self.quotation = quotation
    }

    init(from decoder: any Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        try self.init(
            message_id: values.decode(String.self, forKey: .message_id),
            sequence_id: values.decode(Int64.self, forKey: .sequence_id),
            block_index: values.decode(Int.self, forKey: .block_index),
            utf16_start: values.decode(Int.self, forKey: .utf16_start),
            // owned: a draft saved before passages could cross blocks has no end block, and
            // its passages end in the block they start in; no migration owed.
            end_block_index: values.decodeIfPresent(Int.self, forKey: .end_block_index),
            utf16_end: values.decode(Int.self, forKey: .utf16_end),
            quotation: values.decode(String.self, forKey: .quotation))
    }

    var start: MarkdownPoint { MarkdownPoint(block: block_index, offset: utf16_start) }
    var end: MarkdownPoint { MarkdownPoint(block: end_block_index, offset: utf16_end) }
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
    /// Ember's: its relation, never looked up (REQ-IOS-026). Only true or absent.
    // owned: drafts saved before the mark had none; absent is correct, no migration owed.
    var coordinator: Bool?

    var isEmpty: Bool {
        text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && images.isEmpty && annotations.isEmpty && unfinished_note == nil && submission == nil
    }
}

/// Runs operations one at a time, in the order they were asked for.
@MainActor
final class SerialGate {
    private var tail: Task<Void, Never>?

    func run<T: Sendable>(_ operation: @escaping @MainActor () async -> T) async -> T {
        let previous = tail
        let task = Task { @MainActor in
            await previous?.value
            return await operation()
        }
        tail = Task { _ = await task.value }
        return await task.value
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

        /// What a draft's composer, or its block elsewhere, says about it; nil once saved.
        var note: String? {
            switch self {
            case .saved: nil
            case .unsaved: "This draft could not be saved and may not survive a restart."
            case .standIn: "This draft can't be saved on this device and is lost when the app restarts."
            }
        }
    }

    /// 2: a passage may end in another block than it starts in, where `utf16_end` is an
    /// offset. Version 1 took it for one in `block_index`.
    static let version = 2

    static func load(name: String) -> DiskStore.VersionedLoad<StoredDraft> {
        DiskStore.loadVersionedResult(StoredDraft.self, name: name, version: version) { _, data in
            // An anchor with no end block is read as ending where it starts.
            try? JSONDecoder().decode(DiskStore.LoadEnvelope<StoredDraft>.self, from: data).payload
        }
    }
    static let saveDelay: Duration = .seconds(1)

    let rowId: String
    private(set) var textRevision = UUID()
    private(set) var stored: StoredDraft {
        didSet { if oldValue.text != stored.text { textRevision = UUID() } }
    }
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
    /// Every write of this row's draft, in order: no save overlaps a record or a clear.
    @ObservationIgnored private let writes = SerialGate()
    /// A send's handoff and every delivery trigger's, one at a time.
    @ObservationIgnored let handoff = SerialGate()

    /// The draft of each row this process has opened: one per row, shared by every
    /// session of that row.
    private static var live: [String: ComposerDraft] = [:]

    /// Local data is being cleared: no draft opened so far writes again, and rows
    /// opened next load from the cleared store.
    static func retireAll() {
        for draft in live.values { draft.retire() }
        live = [:]
        // Every draft file goes with the rest of local data.
        pendingRemovals = []
        deleted = []
        supplied = [:]
        standIns = []
    }

    /// Set once local data is cleared: the draft keeps working in memory and never
    /// writes again.
    @ObservationIgnored private var retired = false

    private func retire() {
        retired = true
        pendingSave?.cancel()
        pendingSave = nil
    }

    /// Retired, and empty: what a permanently deleted row's draft holds.
    private func fence() {
        retire()
        stored = StoredDraft()
    }

    /// Rows permanently deleted in this process: their drafts stay fenced, whoever asks.
    private static var deleted: Set<String> = []

    static func shared(rowId: String) -> ComposerDraft {
        // By store as well as row: tests point the store at a fresh folder.
        let key = DiskStore.baseDirectory.path + "\n" + rowId
        if let draft = live[key] { return draft }
        let draft = ComposerDraft(rowId: rowId)
        live[key] = draft
        // A permanently deleted row's draft is empty and never writes (RowDeletionFencesDraft).
        if deleted.contains(key) || pendingRemovals.contains(rowId) {
            draft.fence()
            return draft
        }
        // A draft starts with the relation already known for its row (ios_draft.allium):
        // the newest a response supplied in this process, else the list's. Not a change to
        // which drafts belong where: the row had no draft until now.
        if draft.stored.relation == nil, let known = supplied[key] ?? knownRelation(rowId) { draft.change { $0.relation = known } }
        return draft
    }

    /// The relation the server has supplied for a row, as far as the app knows it: set
    /// by the app model from its list.
    static var knownRelation: (String) -> DraftRelation? = { _ in nil }

    /// The newest relation each response supplied, by row, whether or not the row had a
    /// draft then: a draft made later starts with it. Kept in memory only.
    private static var supplied: [String: DraftRelation] = [:]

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
        switch Self.load(name: Self.fileName(rowId: rowId)) {
        case .missing:
            stored = StoredDraft()
            durability = .saved
        case .value(let draft):
            stored = draft
            durability = .saved
            if draft.submission != nil { submissionStage = .recovering }
        case .incompatible, .unreadable:
            Self.standIns.insert(rowId)
            stored = StoredDraft()
            durability = .standIn
        }
    }

    // MARK: - Annotations (REQ-IOS-025, ios_draft.allium "editing")

    /// The ProductConversation the server last placed this row in, and which response
    /// said so (REQ-IOS-026).
    var relation: DraftRelation? { stored.relation }

    /// The row is Ember's.
    var isCoordinator: Bool { stored.coordinator == true }

    /// A list, Product History or a lookup named this row: the newest relation is kept.
    /// An empty draft keeps it in memory, with no file.
    func supply(_ relation: DraftRelation) {
        guard stored.relation != relation else { return }
        change { $0.relation = relation }
        DraftRelations.shared.changed()
    }

    func markCoordinator() {
        guard stored.coordinator != true else { return }
        change { $0.coordinator = true }
    }

    /// Records the relations a list or Product History supplied, by row, on every
    /// stored or open draft. A row the response does not name keeps what it has.
    static func supply(
        _ placed: [String: String], source: DraftRelation.Source, onlyWhereMissing: Bool = false
    ) {
        guard !placed.isEmpty else { return }
        for (rowId, identity) in placed {
            let key = DiskStore.baseDirectory.path + "\n" + rowId
            // A cached response fills what is missing, and replaces nothing newer.
            if onlyWhereMissing, supplied[key] != nil { continue }
            supplied[key] = DraftRelation(product_conversation_id: identity, source: source)
        }
        let prefix = fileName(rowId: "")
        let stored = DiskStore.names(withPrefix: prefix).map { String($0.dropFirst(prefix.count)) }
        // An open draft keeps it in memory while it is empty, and so has it once it is not.
        let open = live.values.map(\.rowId)
        for rowId in Set(stored + open) {
            guard let identity = placed[rowId] else { continue }
            let draft = shared(rowId: rowId)
            // A cached response fills what is missing, and replaces nothing newer.
            if onlyWhereMissing, draft.stored.relation != nil { continue }
            draft.supply(DraftRelation(product_conversation_id: identity, source: source))
        }
    }

    /// Permanent deletion (REQ-IOS-026): the drafts of `rowIds`, and every draft the server
    /// placed in `productConversationId`, stop writing and their files are removed. A later
    /// save of such a draft writes nothing. True when every removal was written.
    static func removeDeleted(rowIds: Set<String>, productConversationId: String?) async -> Bool {
        fenceDeleted(rowIds: rowIds, productConversationId: productConversationId)
        return await removeFenced()
    }

    /// The first step of permanent deletion, before anything else of the conversation is
    /// removed: the rows are recorded for removal, kept across a relaunch, and their
    /// drafts fenced, so no draft of them writes again.
    static func fenceDeleted(rowIds: Set<String>, productConversationId: String?) {
        let prefix = fileName(rowId: "")
        let stored = DiskStore.names(withPrefix: prefix).map { String($0.dropFirst(prefix.count)) }
        var rows = rowIds
        if let productConversationId {
            for row in Set(stored + live.values.map(\.rowId))
            where shared(rowId: row).relation?.product_conversation_id == productConversationId {
                rows.insert(row)
            }
        }
        pendingRemovals.formUnion(rows)
        for row in rows {
            let key = DiskStore.baseDirectory.path + "\n" + row
            deleted.insert(key)
            supplied[key] = nil
            shared(rowId: row).fence()
        }
    }

    /// Removes the files of the rows recorded for removal; a failure keeps the record.
    static func removeFenced() async -> Bool {
        var removed = true
        for row in pendingRemovals.sorted() {
            let draft = shared(rowId: row)
            // An unreadable or newer file is never written by its stand-in, but deletion
            // removes it: the conversation is gone.
            let receipt = await draft.writes.run { [writer = draft.writer] in
                await writer.removeReceipt(revision: writer.reserveRevision())
            }
            if receipt == .failed {
                removed = false
                logger.error("a deleted conversation's draft could not be removed; tried again at launch")
            } else {
                pendingRemovals.remove(row)
            }
        }
        return removed
    }

    /// At launch: the removals that failed before are tried again.
    @discardableResult
    static func retryPendingRemovals() async -> Bool {
        guard !pendingRemovals.isEmpty else { return true }
        return await removeFenced()
    }

    private static let logger = Logger(subsystem: Bundle.main.bundleIdentifier ?? "PhoenixMobile", category: "drafts")

    /// Rows of permanently deleted conversations whose draft file could not be removed.
    /// Kept in user defaults, apart from the draft files, so that a store that cannot be
    /// written still records them; one list per store.
    private static var pendingRemovals: Set<String> {
        get { Set(UserDefaults.standard.stringArray(forKey: pendingRemovalsKey) ?? []) }
        set {
            if newValue.isEmpty {
                UserDefaults.standard.removeObject(forKey: pendingRemovalsKey)
            } else {
                UserDefaults.standard.set(newValue.sorted(), forKey: pendingRemovalsKey)
            }
        }
    }

    private static var pendingRemovalsKey: String { "phoenix.pendingDraftRemovals\n" + DiskStore.baseDirectory.path }

    #if DEBUG
    static var pendingRemovalsForTesting: Set<String> { pendingRemovals }
    #endif

    /// The drafts that hold anything not sent, stored or open, and those whose file this
    /// app cannot read: what clearing local data would lose.
    static func unsent() -> (drafts: Int, unreadable: Int) {
        let prefix = fileName(rowId: "")
        let stored = DiskStore.names(withPrefix: prefix).map { String($0.dropFirst(prefix.count)) }
        // A deleted row's draft is gone, whatever it was given since.
        let drafts = Set(stored + live.values.map(\.rowId)).map { shared(rowId: $0) }.filter { !$0.retired }
        return (drafts.filter { !$0.stored.isEmpty }.count, drafts.filter { $0.durability == .standIn }.count)
    }

    /// Rows whose stored or open draft has content, no server relation and no Coordinator
    /// mark: the rows a lookup by row id places (REQ-IOS-026).
    static func rowsWithoutRelation() -> [String] {
        let prefix = fileName(rowId: "")
        let stored = DiskStore.names(withPrefix: prefix).map { String($0.dropFirst(prefix.count)) }
        return Set(stored + live.values.map(\.rowId)).sorted().filter { rowId in
            let draft = shared(rowId: rowId)
            return !draft.stored.isEmpty && draft.stored.relation == nil && draft.stored.coordinator != true
        }
    }

    /// The other non-empty drafts the server placed in `productConversationId`, by row,
    /// stored or open: what the read-only blocks show (REQ-IOS-026).
    static func others(in productConversationId: String, excluding rowId: String?) -> [ComposerDraft] {
        let prefix = fileName(rowId: "")
        let stored = DiskStore.names(withPrefix: prefix).map { String($0.dropFirst(prefix.count)) }
        return Set(stored + live.values.map(\.rowId)).subtracting([rowId].compactMap { $0 }).sorted()
            .map { shared(rowId: $0) }
            // A draft emptied by Discard whose removal failed is kept, to say so.
            .filter { (!$0.stored.isEmpty || $0.durability == .unsaved) && $0.relation?.product_conversation_id == productConversationId }
    }

    /// Whether this app knows which ProductConversation the server placed a row in: from
    /// its draft, stored or open, or from a response in this process.
    static func knowsRelation(rowId: String) -> Bool {
        supplied[DiskStore.baseDirectory.path + "\n" + rowId] != nil || shared(rowId: rowId).relation != nil
    }

    /// Every row the server placed in `productConversationId`, as this app's drafts know
    /// it: stored, open, or supplied in this process, whether or not the draft holds anything.
    static func rows(in productConversationId: String) -> Set<String> {
        let prefix = fileName(rowId: "")
        let stored = DiskStore.names(withPrefix: prefix).map { String($0.dropFirst(prefix.count)) }
        let store = DiskStore.baseDirectory.path + "\n"
        let suppliedRows = supplied.compactMap { key, relation in
            key.hasPrefix(store) && relation.product_conversation_id == productConversationId
                ? String(key.dropFirst(store.count)) : nil
        }
        return Set(stored + live.values.map(\.rowId))
            .filter { shared(rowId: $0).relation?.product_conversation_id == productConversationId }
            .union(suppliedRows)
    }

    /// Everything the draft holds as text, for Copy text: its text, its notes, the note
    /// being written, and a submission still being handed to the queue.
    var copiedText: String {
        var parts: [String] = []
        if !stored.text.isEmpty { parts.append(stored.text) }
        for annotation in annotations {
            parts.append("Note \(annotation.number) on \u{201C}\(annotation.anchor.quotation)\u{201D}: \(annotation.note)")
        }
        if let unfinished = stored.unfinished_note {
            parts.append("Unfinished note on \u{201C}\(unfinished.anchor.quotation)\u{201D}: \(unfinished.note)")
        }
        if let submission = stored.submission {
            if !submission.text.isEmpty { parts.append("Being sent: \(submission.text)") }
            for annotation in submission.annotations.sorted(by: { $0.number < $1.number }) {
                parts.append("Being sent, note \(annotation.number) on \u{201C}\(annotation.anchor.quotation)\u{201D}: \(annotation.note)")
            }
        }
        return parts.joined(separator: "\n\n")
    }

    /// Empties the draft's text, images and notes. Refused while a submission is being
    /// handed to the queue, whose contents are not the reader's to drop.
    @discardableResult
    func discard() -> Bool {
        guard stored.submission == nil else { return false }
        change {
            $0.text = ""
            $0.images = []
            $0.annotations = []
            $0.unfinished_note = nil
        }
        return true
    }

    var annotations: [DraftAnnotation] { stored.annotations.sorted { $0.number < $1.number } }
    var unfinishedNote: DraftUnfinishedNote? { stored.unfinished_note }

    /// Whether the unfinished note follows the reader's selection: a selection opened
    /// it, and neither Add note nor a tap on its field has kept it since. Not stored.
    @ObservationIgnored private(set) var noteFollowsSelection = false

    /// Starts a note on a passage. Refused while the dock holds note text, which is
    /// added or discarded first.
    @discardableResult
    func startNote(at anchor: DraftTextAnchor) -> Bool {
        guard !anchor.quotation.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return false }
        if let unfinished = stored.unfinished_note,
           !unfinished.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        {
            return false
        }
        noteFollowsSelection = false
        if stored.unfinished_note?.anchor != anchor {
            change { $0.unfinished_note = DraftUnfinishedNote(anchor: anchor, note: "") }
        }
        return true
    }

    /// A selection opens a note on its passage, and moves a blank one with the handles.
    /// A note that holds text stays as it is.
    @discardableResult
    func followSelection(at anchor: DraftTextAnchor) -> Bool {
        guard startNote(at: anchor) else { return false }
        noteFollowsSelection = true
        return true
    }

    /// The note stays when its selection goes away: the reader chose to write it.
    func keepNote() {
        noteFollowsSelection = false
    }

    /// The selection in a block went away: a blank note that still follows a selection
    /// there closes.
    func selectionCleared(messageID: String, blockIndex: Int) {
        guard noteFollowsSelection, let unfinished = stored.unfinished_note,
              unfinished.anchor.message_id == messageID, unfinished.anchor.block_index == blockIndex,
              unfinished.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return }
        discardUnfinishedNote()
    }

    func editUnfinishedNote(_ note: String) {
        guard stored.unfinished_note != nil else { return }
        change { $0.unfinished_note?.note = note }
    }

    func discardUnfinishedNote() {
        noteFollowsSelection = false
        change { $0.unfinished_note = nil }
    }

    /// Adds the unfinished note as an annotation with the next number; nil when there
    /// is none, or its note is blank.
    @discardableResult
    func addUnfinishedNote() -> Int? {
        guard let unfinished = stored.unfinished_note,
              !unfinished.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return nil }
        let number = nextAnnotationNumber
        change {
            $0.annotations.append(DraftAnnotation(number: number, anchor: unfinished.anchor, note: unfinished.note))
            $0.highest_annotation_number = number
            $0.unfinished_note = nil
        }
        return number
    }

    func editAnnotation(number: Int, note: String) {
        change {
            guard let index = $0.annotations.firstIndex(where: { $0.number == number }) else { return }
            $0.annotations[index].note = note
        }
    }

    func removeAnnotation(number: Int) {
        change { $0.annotations.removeAll { $0.number == number } }
    }

    /// Numbers are not reused while the draft holds an annotation or a submission.
    private var nextAnnotationNumber: Int {
        let holdsAny = !stored.annotations.isEmpty || stored.submission != nil
        return holdsAny ? stored.highest_annotation_number + 1 : 1
    }

    // MARK: - Submission (ios_draft.allium, handoff to the queue)

    /// Where a send's handoff stands. Not stored: a submission loaded from disk
    /// starts as `recovering`.
    @ObservationIgnored private(set) var submissionStage: DraftSubmission.Stage?

    var submission: DraftSubmission? { stored.submission }

    /// A submission the stored draft could not keep, held for this process only.
    var submissionIsMemoryOnly: Bool { durability == .standIn }

    enum RecordResult: Equatable {
        case recorded
        case failed
    }

    /// Moves the draft's text, images and annotations into a submission under
    /// `localId`, at once and without a save: the composer is empty as soon as this
    /// returns. `recordTakenSubmission` then writes it. False when a submission is
    /// already held.
    @discardableResult
    func takeSubmission(localId: String) -> Bool {
        guard stored.submission == nil else { return false }
        pendingSave?.cancel()
        pendingSave = nil
        var next = stored
        next.submission = DraftSubmission(
            local_id: localId, text: next.text, images: next.images,
            annotations: next.annotations.sorted { $0.number < $1.number }, stage: .recording)
        next.text = ""
        next.images = []
        next.annotations = []
        stored = next
        submissionStage = .recording
        return true
    }

    /// Writes the submission `takeSubmission` took under `localId`, with one save of
    /// the whole draft. A stood-in draft records in memory at once. A failed save
    /// returns the contents to the draft.
    func recordTakenSubmission(localId: String) async -> RecordResult {
        guard stored.submission?.local_id == localId, submissionStage == .recording else { return .failed }
        if durability == .standIn { return .recorded }
        if await write() { return .recorded }
        returnSubmission()
        return .failed
    }

    /// `takeSubmission`, then `recordTakenSubmission`.
    func recordSubmission(localId: String) async -> RecordResult {
        guard takeSubmission(localId: localId) else { return .failed }
        return await recordTakenSubmission(localId: localId)
    }

    /// Puts a submission's contents back in front of what the draft holds now.
    func returnSubmission() {
        guard let submission = stored.submission else { return }
        submissionStage = nil
        change {
            $0.submission = nil
            $0.text = Self.joined(submission.text, $0.text)
            $0.images = submission.images + $0.images
            $0.annotations = submission.annotations + $0.annotations
        }
    }

    func markSubmission(_ stage: DraftSubmission.Stage) {
        guard stored.submission != nil else { return }
        submissionStage = stage
    }

    /// Removes the submission under `localId` once its queue entry is durable; true
    /// when that removal reached the disk, or when that submission is no longer held.
    /// A newer submission is never cleared by it.
    func clearSubmission(localId: String) async -> Bool {
        await writes.run { [self] in
            guard stored.submission?.local_id == localId else { return true }
            submissionStage = .clearing
            if durability == .standIn {
                stored.submission = nil
                submissionStage = nil
                return true
            }
            pendingSave?.cancel()
            pendingSave = nil
            // Held until the removal is written: until then the entry stays withheld
            // and no other send starts.
            guard await writeNow(omittingSubmission: true) else { return false }
            if stored.submission?.local_id == localId {
                stored.submission = nil
                submissionStage = nil
            }
            return true
        }
    }

    private func write() async -> Bool {
        await writes.run { [self] in await writeNow() }
    }

    /// Writes the draft as it is now and reports whether this revision, or a
    /// newer one, reached the disk.
    private func writeNow(omittingSubmission: Bool = false) async -> Bool {
        while true {
            guard !retired else { return false }
            dirty = false
            let revision = writer.reserveRevision()
            var snapshot = stored
            if omittingSubmission { snapshot.submission = nil }
            let receipt = snapshot.isEmpty
                ? await writer.removeReceipt(revision: revision)
                : await writer.saveReceipt(snapshot, revision: revision)
            switch receipt {
            case .written:
                if !dirty { durability = .saved }
                return true
            case .failed:
                durability = .unsaved
                dirty = true
                return false
            case .superseded:
                continue
            }
        }
    }

    private static func joined(_ first: String, _ second: String) -> String {
        let blank = { (text: String) in text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        if blank(first) { return second }
        if blank(second) { return first }
        return first + "\n\n" + second
    }

    /// Saves a pending change now: the conversation closes, the app leaves the
    /// foreground, or the user sends.
    func saveNow() async {
        pendingSave?.cancel()
        pendingSave = nil
        await save()
    }

    /// Saves at once every open draft with changes waiting, also those no conversation
    /// shows, as a list's relations: the app is leaving the foreground.
    static func savePending() async {
        for draft in live.values where draft.pendingSave != nil { await draft.saveNow() }
    }

    private func change(_ edit: (inout StoredDraft) -> Void) {
        var next = stored
        edit(&next)
        guard next != stored else { return }
        stored = next
        guard durability != .standIn, !retired else { return }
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
        // Kept in memory on failure, and tried again with the next change.
        _ = await write()
    }

    func standInForTesting() { Self.standIns.insert(rowId) }
    static func forgetStandInsForTesting() { standIns = [] }
    /// A relaunch, for tests: every row's draft is loaded again.
    static func forgetLiveDraftsForTesting() {
        live = [:]
        deleted = []
    }
}

/// Which drafts belong to which ProductConversation, or what a queue holds, changed: a
/// view that shows a conversation's other drafts and queued sends reads them again.
@MainActor @Observable
final class DraftRelations {
    static let shared = DraftRelations()
    private(set) var version = 0
    func changed() { version &+= 1 }
}
