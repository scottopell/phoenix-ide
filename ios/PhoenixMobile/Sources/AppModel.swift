import Foundation
import Observation
import UserNotifications

struct CachedProductHistory: Codable, Equatable, Sendable {
    var snapshot: ProductConversationSnapshot
    var fetchedAt: Date
}

@MainActor
enum ProductHistorySnapshotStore {
    // 3: snapshots carry `latest_opening`; earlier ones are read again from the server.
    static let schemaVersion = 3

    static func cacheName(productConversationId: String) -> String {
        "product-history-\(productConversationId)"
    }

    static func load(productConversationId: String) -> CachedProductHistory? {
        let cached = DiskStore.loadVersioned(
            CachedProductHistory.self,
            name: cacheName(productConversationId: productConversationId),
            version: schemaVersion)
        guard let cached, cached.snapshot.product_conversation_id == productConversationId else {
            return nil
        }
        return cached
    }

    static func writer(productConversationId: String) -> VersionedDiskWriter {
        DiskStore.versionedWriter(
            name: cacheName(productConversationId: productConversationId),
            version: schemaVersion)
    }

    nonisolated static func merging(
        _ accumulated: ProductConversationSnapshot?,
        page: ProductConversationSnapshot
    ) throws -> ProductConversationSnapshot {
        guard var merged = accumulated else {
            var first = page
            first.segments = try normalizedSegments(page.segments)
            first.before = nil
            first.has_older = false
            return first
        }
        guard page.product_conversation_id == merged.product_conversation_id else {
            throw ProductHistoryLoadError.aggregateIdentityChanged
        }

        var segmentsByOrdinal = Dictionary(uniqueKeysWithValues: merged.segments.map {
            ($0.segment_ordinal, $0)
        })
        for segment in page.segments {
            if var existing = segmentsByOrdinal[segment.segment_ordinal] {
                guard existing.transcript_row_id == segment.transcript_row_id else {
                    throw ProductHistoryLoadError.segmentIdentityChanged
                }
                var messagesById: [String: Message] = [:]
                for message in existing.messages + segment.messages
                    where messagesById[message.message_id] == nil
                {
                    messagesById[message.message_id] = message
                }
                existing.messages = messagesById.values.sorted {
                    ($0.sequence_id, $0.message_id) < ($1.sequence_id, $1.message_id)
                }
                if existing.handoff == nil { existing.handoff = segment.handoff }
                segmentsByOrdinal[segment.segment_ordinal] = existing
            } else {
                segmentsByOrdinal[segment.segment_ordinal] = normalizedSegment(segment)
            }
        }
        merged.segments = segmentsByOrdinal.values.sorted {
            ($0.segment_ordinal, $0.transcript_row_id) < ($1.segment_ordinal, $1.transcript_row_id)
        }
        merged.before = nil
        merged.has_older = false
        return merged
    }

    private nonisolated static func normalizedSegments(
        _ segments: [ProductConversationSegment]
    ) throws -> [ProductConversationSegment] {
        var byOrdinal: [Int64: ProductConversationSegment] = [:]
        for segment in segments {
            if let existing = byOrdinal[segment.segment_ordinal],
               existing.transcript_row_id != segment.transcript_row_id
            {
                throw ProductHistoryLoadError.segmentIdentityChanged
            }
            byOrdinal[segment.segment_ordinal] = normalizedSegment(segment)
        }
        return byOrdinal.values.sorted {
            ($0.segment_ordinal, $0.transcript_row_id) < ($1.segment_ordinal, $1.transcript_row_id)
        }
    }

    private nonisolated static func normalizedSegment(
        _ segment: ProductConversationSegment
    ) -> ProductConversationSegment {
        var normalized = segment
        var messagesById: [String: Message] = [:]
        for message in segment.messages where messagesById[message.message_id] == nil {
            messagesById[message.message_id] = message
        }
        normalized.messages = messagesById.values.sorted {
            ($0.sequence_id, $0.message_id) < ($1.sequence_id, $1.message_id)
        }
        return normalized
    }
}

enum ProductCloseConfirmationKind: Equatable {
    case stopWork
    case losses
    case repair
}

struct ProductCloseLossInventory {
    static func isComplete(_ losses: [ProductConversationCloseLoss]) -> Bool {
        !losses.isEmpty && losses.allSatisfy {
            !$0.scope.isEmpty && !$0.category.isEmpty && !$0.identity.isEmpty
        }
    }

    static func message(_ losses: [ProductConversationCloseLoss]) -> String {
        losses
            .sorted {
                ($0.scope, $0.category, $0.identity) < ($1.scope, $1.category, $1.identity)
            }
            .map { "Scope: \($0.scope)\nCategory: \($0.category)\nItem: \($0.identity)" }
            .joined(separator: "\n\n")
    }
}

struct PendingProductCloseConfirmation: Equatable {
    static func isCompleted(snapshot: ProductConversationSnapshot) -> Bool {
        snapshot.close?.phase == .completed || snapshot.ordinary_lifecycle == .history
    }

    var productConversationId: String
    var transcriptRowId: String
    var close: ProductConversationClose

    init?(snapshot: ProductConversationSnapshot) {
        guard let close = snapshot.close,
              close.phase == .awaiting_stop_work_confirmation
                || close.phase == .awaiting_loss_confirmation
                || close.phase == .needs_repair
        else { return nil }
        productConversationId = snapshot.product_conversation_id
        transcriptRowId = snapshot.latest_transcript_row_id
        self.close = close
    }

    init(productConversationId: String, transcriptRowId: String, close: ProductConversationClose) {
        self.productConversationId = productConversationId
        self.transcriptRowId = transcriptRowId
        self.close = close
    }

    var kind: ProductCloseConfirmationKind? {
        switch close.phase {
        case .awaiting_stop_work_confirmation: .stopWork
        case .awaiting_loss_confirmation: .losses
        case .needs_repair: .repair
        default: nil
        }
    }
}

enum ProductHistoryLoadError: Error, LocalizedError, Equatable {
    case emptyResponse
    case aggregateIdentityChanged
    case segmentIdentityChanged
    case missingCursor
    case repeatedCursor
    case staleServerGeneration
    case notFound

    var errorDescription: String? {
        switch self {
        case .emptyResponse: "The server returned no Product History snapshot."
        case .aggregateIdentityChanged: "Product History changed identity while loading."
        case .segmentIdentityChanged: "Product History lineage changed while loading."
        case .missingCursor, .repeatedCursor: "The server returned an invalid Product History page cursor."
        case .staleServerGeneration: "Product History was invalidated while loading."
        case .notFound: "The server has no such conversation."
        }
    }
}

struct ProductActionGenerationTracker {
    private var generations: [String: Int] = [:]

    mutating func begin(productConversationId: String) -> Int {
        let generation = (generations[productConversationId] ?? 0) + 1
        generations[productConversationId] = generation
        return generation
    }

    func isCurrent(_ generation: Int, productConversationId: String) -> Bool {
        generations[productConversationId] == generation
    }

    mutating func reset() {
        generations.removeAll()
    }

    mutating func end(_ generation: Int, productConversationId: String) {
        if isCurrent(generation, productConversationId: productConversationId) {
            generations[productConversationId] = nil
        }
    }
}

struct ProductCloseResolutionTracker {
    private var nextGeneration = 0
    private var current: (productConversationId: String, generation: Int)?

    var isInFlight: Bool { current != nil }

    mutating func begin(productConversationId: String) -> Int? {
        guard current == nil else { return nil }
        nextGeneration &+= 1
        current = (productConversationId, nextGeneration)
        return nextGeneration
    }

    func isCurrent(_ generation: Int, productConversationId: String) -> Bool {
        current?.generation == generation
            && current?.productConversationId == productConversationId
    }

    mutating func end(_ generation: Int, productConversationId: String) {
        guard isCurrent(generation, productConversationId: productConversationId) else { return }
        current = nil
    }

    mutating func reset() {
        current = nil
    }
}

struct AggregateEventStreamBackoff {
    static let maximumDelay: TimeInterval = 30

    private(set) var baseDelay: TimeInterval = 1

    mutating func delayAfterDisconnect(
        streamWasHealthy: Bool,
        jitterFraction: Double
    ) -> TimeInterval {
        if streamWasHealthy {
            baseDelay = 1
        }
        let boundedBase = min(baseDelay, Self.maximumDelay)
        let boundedFraction = min(max(jitterFraction, 0), 1)
        let delay: TimeInterval
        if boundedBase == Self.maximumDelay {
            delay = boundedBase * (0.7 + 0.3 * boundedFraction)
        } else {
            delay = min(boundedBase * (1 + 0.3 * boundedFraction), Self.maximumDelay)
        }
        baseDelay = min(boundedBase * 2, Self.maximumDelay)
        return delay
    }
}

/// Root composition: server settings, connectivity, API client, stores, and
/// the active per-conversation sessions.
@MainActor
@Observable
final class AppModel {
    // MARK: - Settings

    private static let serverURLKey = "phoenix.serverURL"
    private static let trustSelfSignedKey = "phoenix.trustSelfSigned"
    private static let passwordAccount = "server-password"
    /// Shared with NewConversationView's @AppStorage. Cleared on sign-out:
    /// the value is a server-local filesystem path and must not leak (or be
    /// sent) to a different server configured later.
    static let lastCwdKey = "phoenix.lastCwd"
    private static let coordinatorIdKey = "phoenix.coordinatorConversationId"

    var serverURLString: String {
        didSet {
            UserDefaults.standard.set(serverURLString, forKey: Self.serverURLKey)
            rebuildAPI()
        }
    }

    private(set) var password: String

    var trustSelfSigned: Bool {
        didSet {
            UserDefaults.standard.set(trustSelfSigned, forKey: Self.trustSelfSignedKey)
            rebuildAPI()
        }
    }

    var isConfigured: Bool {
        api != nil
    }

    // MARK: - Services

    let connectivity = ConnectivityMonitor()
    let listStore = ConversationListStore()
    private(set) var api: PhoenixAPI?
    /// Invalidates responses started with earlier server credentials or URL.
    private(set) var apiGeneration = 0
    /// Looking up the relations of drafts that have none, at most one pass at a time.
    private var draftLookupTask: Task<Void, Never>?
    private var aggregateEventTask: Task<Void, Never>?
    private var aggregateEventTaskId: UUID?
    /// The list being applied from the list stream.
    private(set) var aggregateReconciliationId: UUID?
    /// How long a list stream attempt after a return, a move or a new client waits
    /// for the list; each later attempt without one waits twice as long.
    private var listStreamFirstDeadline: TimeInterval = 10
    private static let listStreamMaximumDeadline: TimeInterval = 60
    /// Set while sessions may not deliver, until a list has been applied.
    private var deliveryAwaitsList = false
    /// Callers of `refreshList`, by the list stream task whose first list they wait for.
    private var listAttemptWaiters: [UUID: [CheckedContinuation<Void, Never>]] = [:]
    #if DEBUG
    private(set) var aggregateReconciliationStartsForTesting = 0
    #endif
    private var isForeground = true

    /// Sessions for conversations the user has opened, kept alive so their
    /// outboxes continue draining while the user navigates elsewhere.
    private var sessions: [String: ConversationSession] = [:]
    /// Short-lived delivery owners for persisted outboxes whose conversation
    /// is not open. Retaining one per conversation serializes every trigger
    /// through the session's single drain task.
    private var drainSessions: [String: ConversationSession] = [:]
    private var closingProductConversationIds: Set<String> = []
    private var closeAdmissionFencedProductConversationIds: Set<String> = []
    private var closeAdmissionFencedTranscriptIds: [String: Set<String>] = [:]
    private var closeConfirmationReconciliationProductConversationIds: Set<String> = []
    private var closeActionGenerations = ProductActionGenerationTracker()
    private var productHistoryGenerations = ProductActionGenerationTracker()
    private var confirmationRehydrationGenerations = ProductActionGenerationTracker()
    private(set) var deletedProductHistoryIds: Set<String> = []
    private(set) var pendingProductCloseConfirmation: PendingProductCloseConfirmation?
    private var pendingProductCloseResolution = ProductCloseResolutionTracker()
    var isResolvingPendingProductClose: Bool {
        pendingProductCloseResolution.isInFlight
    }

    init() {
        serverURLString = UserDefaults.standard.string(forKey: Self.serverURLKey) ?? ""
        password = Keychain.password(account: Self.passwordAccount) ?? ""
        trustSelfSigned = UserDefaults.standard.object(forKey: Self.trustSelfSignedKey) as? Bool ?? true
        attention = AttentionMonitor(
            currentConversations: listStore.conversations,
            transcriptToAggregate: listStore.transcriptToAggregate)
        rebuildAPI()
        _ = connectivity.addRestoreObserver { [weak self] in
            self?.restartAggregateEventStreamAfterConnectivityRestore()
        }
        notificationRouter.model = self
        // Drafts of deleted conversations whose removal failed are removed now.
        Task { await ComposerDraft.retryPendingRemovals() }
        UNUserNotificationCenter.current().delegate = notificationRouter
        ComposerDraft.knownRelation = { [weak self] rowId in
            self?.listStore.serverAggregateId(forTranscriptRowId: rowId)
                .map { DraftRelation(product_conversation_id: $0, source: .list) }
        }
    }

    private func rebuildAPI() {
        apiGeneration += 1
        draftLookupTask?.cancel()
        draftLookupTask = nil
        aggregateEventTask?.cancel()
        aggregateEventTask = nil
        aggregateEventTaskId = nil
        cancelAggregateReconciliation()
        guard let url = URL(string: serverURLString), url.host != nil else {
            api = nil
            return
        }
        let rebuiltAPI = PhoenixAPI(
            baseURL: url,
            password: password.isEmpty ? nil : password,
            allowSelfSigned: trustSelfSigned)
        api = rebuiltAPI
        guard let rebuiltAPI else { return }
        for session in sessions.values { session.replaceAPI(rebuiltAPI) }
        for session in drainSessions.values { session.replaceAPI(rebuiltAPI) }
        if isForeground {
            holdDeliveryForList()
            startAggregateEventStream(api: rebuiltAPI, generation: apiGeneration)
        }
    }

    func forgetPinnedCertificate() {
        CertPinStore.forget()
        rebuildAPI()
    }

    func configure(serverURL: String, password: String, trustSelfSigned: Bool) throws {
        try Keychain.setPassword(password, account: Self.passwordAccount)
        self.password = password
        self.trustSelfSigned = trustSelfSigned
        serverURLString = serverURL
    }

    func session(for conversationId: String) -> ConversationSession? {
        guard let api else { return nil }
        let aggregateId = aggregateIdentity(forTranscriptRowId: conversationId)
            ?? ConversationSession.cachedConversation(conversationId: conversationId)?
                .product_conversation_id
        guard !deletedProductHistoryIds.contains(conversationId),
              aggregateId.map({ !deletedProductHistoryIds.contains($0) }) ?? true
        else { return nil }
        if let existing = sessions[conversationId] { return existing }
        let onConversationUpdate: (Conversation) -> Void = { [weak self] conversation in
            self?.handleSessionConversationUpdate(conversation, transcriptRowId: conversationId)
        }
        let onHardDeleted: (String) -> Void = { [weak self] deletedId in
            self?.handleHardDeleted(deletedId, aggregateIdentity: self?.aggregateIdentity(forTranscriptRowId: conversationId))
        }
        let session: ConversationSession
        if let draining = drainSessions.removeValue(forKey: conversationId) {
            draining.adoptOpenOwnership(
                onConversationUpdate: onConversationUpdate,
                onHardDeleted: onHardDeleted)
            session = draining
        } else {
            session = ConversationSession(
                conversationId: conversationId, api: api, connectivity: connectivity,
                onConversationUpdate: onConversationUpdate,
                onHardDeleted: onHardDeleted)
        }
        sessions[conversationId] = session
        if conversationId == coordinatorConversationId { session.draft.markCoordinator() }
        for aggregateId in closeAdmissionFencedProductConversationIds where sessionBelongsToAggregate(
            session,
            transcriptId: conversationId,
            productConversationId: aggregateId)
        {
            session.setCloseAdmissionFenced(true)
        }
        return session
    }

    private func aggregateIdentity(forTranscriptRowId transcriptRowId: String) -> String? {
        listStore.aggregateId(forTranscriptRowId: transcriptRowId)
    }

    private func handleSessionConversationUpdate(_ conversation: Conversation, transcriptRowId: String) {
        guard let aggregateIdentity = aggregateIdentity(forTranscriptRowId: transcriptRowId),
              let existing = listStore.conversations.first(where: { $0.aggregateIdentity == aggregateIdentity })
        else {
            listStore.upsert(conversation)
            return
        }
        listStore.upsert(
            existing.projecting(conversation))
    }

    private func handleHardDeleted(_ conversationId: String, aggregateIdentity listIdentity: String?) {
        // A list refresh may have forgotten the conversation: its draft's relation still names it.
        let aggregateIdentity = listIdentity ?? ComposerDraft.shared(rowId: conversationId).relation?.product_conversation_id
        // The rows' drafts go with the conversation: resolved before the list forgets it.
        let rows = Set([conversationId] + (aggregateIdentity.map { listStore.transcriptRowIds(forAggregateId: $0) } ?? []))
        ComposerDraft.fenceDeleted(rowIds: rows, productConversationId: aggregateIdentity)
        Task { _ = await ComposerDraft.removeFenced() }
        let notificationId: String
        if let aggregateIdentity {
            listStore.remove(aggregateId: aggregateIdentity)
            notificationId = aggregateIdentity
        } else {
            listStore.removeByTranscriptRowId(conversationId)
            notificationId = conversationId
        }
        if pendingOpenConversationId == conversationId {
            pendingOpenConversationId = nil
        }
        UNUserNotificationCenter.current().removeDeliveredNotifications(
            withIdentifiers: ["attention-\(notificationId)"])
        UNUserNotificationCenter.current().removePendingNotificationRequests(
            withIdentifiers: ["attention-\(notificationId)"])
    }

    private struct AggregateReconciliationIncomplete: Error {}

    private func restartAggregateEventStreamAfterConnectivityRestore() {
        aggregateEventTask?.cancel()
        aggregateEventTask = nil
        aggregateEventTaskId = nil
        guard let api, isForeground else { return }
        // Delivery waits for the list from now, not from when the stream's task first
        // runs: an open conversation reconnects in the same moment, and nothing of its
        // queue goes out before the list is read.
        holdDeliveryForList()
        api.abandonConnections()
        startAggregateEventStream(api: api, generation: apiGeneration)
    }

    /// Until the list stream's next first list is applied (REQ-IOS-005).
    private func holdDeliveryForList() {
        deliveryAwaitsList = true
        for session in sessions.values { session.suspendDeliveryForReconciliation() }
        for session in drainSessions.values { session.suspendDeliveryForReconciliation() }
    }

    /// The list stream (REQ-IOS-005): each connection's first event is the list,
    /// and each later one the list again once it has changed.
    private func startAggregateEventStream(api: PhoenixAPI, generation: Int) {
        guard aggregateEventTask == nil else { return }
        let taskId = UUID()
        aggregateEventTaskId = taskId
        aggregateEventTask = Task { [weak self] in
            defer {
                self?.endListAttempt(taskId)
                if self?.aggregateEventTaskId == taskId {
                    self?.aggregateEventTask = nil
                    self?.aggregateEventTaskId = nil
                }
            }
            var backoff = AggregateEventStreamBackoff()
            var deadline = self?.listStreamFirstDeadline ?? 0
            while !Task.isCancelled {
                guard let self, self.apiGeneration == generation, self.isForeground else { return }
                if !self.connectivity.isOnline {
                    try? await Task.sleep(for: .seconds(30))
                    continue
                }
                let (listArrived, failure) = await self.readListStream(
                    api: api, generation: generation, within: deadline, attempt: taskId)
                if Task.isCancelled { return }
                if !listArrived, let failure { self.listStore.recordListFailure(failure) }
                self.endListAttempt(taskId)
                switch failure {
                case let error as APIError where error.isPermanentStreamAuthenticationFailure:
                    return
                case let error as APIError where !error.isRetryableAggregateReconciliationFailure:
                    return
                default:
                    break
                }
                if listArrived {
                    deadline = self.listStreamFirstDeadline
                } else {
                    deadline = min(deadline * 2, Self.listStreamMaximumDeadline)
                }
                let retryDelay = backoff.delayAfterDisconnect(
                    streamWasHealthy: listArrived,
                    jitterFraction: Double.random(in: 0...1))
                try? await Task.sleep(for: .seconds(retryDelay))
            }
        }
    }

    /// One connection of the list stream. `URLSession.bytes` returns with the first
    /// byte of the body, which is the list's: the attempt ends if none has come
    /// within `deadline`.
    private func readListStream(
        api: PhoenixAPI,
        generation: Int,
        within deadline: TimeInterval,
        attempt taskId: UUID
    ) async -> (listArrived: Bool, failure: Error?) {
        var listArrived = false
        do {
            let bytes = try await api.openProductConversationEventStream(within: deadline)
            defer { bytes.task.cancel() }
            var parser = SSEParser()
            var lastSequence: Int64?
            for try await byte in bytes {
                if Task.isCancelled { return (listArrived, CancellationError()) }
                guard let frame = parser.consume(byte) else { continue }
                if let deletion = ProductConversationDeletionEvent.decode(frame: frame) {
                    await handleAggregateHardDeleted(deletion, generation: generation)
                    continue
                }
                guard let snapshot = ProductConversationsSnapshotEvent.decode(frame: frame) else {
                    continue
                }
                if let lastSequence, snapshot.sequence_id <= lastSequence { continue }
                let isFirst = lastSequence == nil
                lastSequence = snapshot.sequence_id
                if isFirst { listArrived = true }
                let applied = await applyStreamList(
                    api.conversationListPage(snapshot.list),
                    generation: generation,
                    isFirst: isFirst)
                if isFirst { endListAttempt(taskId) }
                guard applied else { return (listArrived, AggregateReconciliationIncomplete()) }
            }
            // Closed before its list: as unanswered as a refused one.
            return (listArrived, listArrived ? nil : APIError.transport(underlying: URLError(.networkConnectionLost)))
        } catch {
            return (listArrived, error)
        }
    }

    /// A connection's first list is reconciled with what is kept here, and
    /// delivery waits for it; a later one is applied as it comes.
    private func applyStreamList(
        _ page: PhoenixAPI.ConversationListPage,
        generation: Int,
        isFirst: Bool
    ) async -> Bool {
        guard apiGeneration == generation, isForeground else { return false }
        if isFirst { holdDeliveryForList() }
        let id = UUID()
        aggregateReconciliationId = id
        #if DEBUG
        aggregateReconciliationStartsForTesting += 1
        #endif
        let reconciled = await reconcileList(page, reconciliationId: id, resumingDelivery: isFirst)
        guard aggregateReconciliationId == id else { return false }
        aggregateReconciliationId = nil
        if reconciled, isFirst { deliveryAwaitsList = false }
        if reconciled { lookUpDraftRelations() }
        return reconciled
    }

    /// REQ-IOS-026: while online, each row whose draft has content and no server relation
    /// is looked up by its row id, never Ember's. A failure or not-found changes nothing,
    /// and a result from an earlier sign-in or cleared cache is ignored.
    /// The queued sends of a ProductConversation's other known rows (REQ-IOS-026): rows of
    /// its list entry, its cached History, and its drafts. Read from each row's open
    /// session if it has one, else from its stored queue: listing opens no row.
    struct QueuedRows {
        struct Row {
            let rowId: String
            let entries: [OutboxEntry]
        }
        var rows: [Row] = []
        /// Rows whose stored queue cannot be read.
        var unreadable: [String] = []
    }

    func otherQueuedRows(of productConversationId: String, excluding rowId: String?) -> QueuedRows {
        let history = cachedProductHistory(productConversationId: productConversationId)?.snapshot.segments ?? []
        var rows = Set(listStore.transcriptRowIds(forAggregateId: productConversationId))
        rows.formUnion(history.map(\.transcript_row_id))
        rows.formUnion(ComposerDraft.rows(in: productConversationId))
        if let rowId { rows.remove(rowId) }
        var queued = QueuedRows()
        for row in rows.sorted() {
            let entries: [OutboxEntry]?
            if let owner = sessions[row] ?? drainSessions[row] {
                // An open queue that could not be read shows nothing: it is named, not empty.
                entries = owner.outbox.isReadable ? owner.outbox.visibleEntries : nil
            } else {
                entries = Outbox.storedVisibleEntries(conversationId: row)
            }
            guard let stored = entries else { queued.unreadable.append(row); continue }
            let shown = Self.undelivered(stored, row: row, history: history)
            if !shown.isEmpty { queued.rows.append(.init(rowId: row, entries: shown)) }
        }
        return queued
    }

    /// The entries of `row` whose message is not in the row's loaded history: History
    /// shows those messages, and the row reconciles its queue when it is next opened.
    static func undelivered(_ entries: [OutboxEntry], row: String, history: [ProductConversationSegment]) -> [OutboxEntry] {
        let delivered = Set(history.filter { $0.transcript_row_id == row }.flatMap { $0.messages.map(\.message_id) })
        return delivered.isEmpty ? entries : entries.filter { !$0.isReflected(in: delivered) }
    }

    /// Why another row's entry is withheld: from the row's draft, open or not.
    func withheldReason(row: String, entry: OutboxEntry) -> String? {
        let draft = (sessions[row] ?? drainSessions[row])?.draft ?? ComposerDraft.shared(rowId: row)
        return ConversationSession.withheldReason(for: entry, draft: draft)
    }

    /// Retry on another row's failed entry: the row is opened now, as its own composer
    /// would retry it, and the drafts and queues shown are read again.
    func retryQueued(row: String, localId: String) {
        session(for: row)?.retryEntry(localId)
        DraftRelations.shared.changed()
    }

    func discardQueued(row: String, localId: String) async {
        await session(for: row)?.dismissEntry(localId)
        DraftRelations.shared.changed()
    }

    #if DEBUG
    var sessionCountForTesting: Int { sessions.count }
    #endif

    /// The rows whose stored queue holds something to send or to act on.
    static func storedQueueRows() -> [String] {
        let prefix = "outbox-"
        return DiskStore.names(withPrefix: prefix).map { String($0.dropFirst(prefix.count)) }
            .filter { Outbox.storedContents(conversationId: $0) == .hasVisibleEntries }
    }

    func lookUpDraftRelations() {
        guard let api, connectivity.isOnline, draftLookupTask == nil else { return }
        let coordinator = coordinatorConversationId
        // Rows with a draft, and rows known only by a stored queue (a sent draft leaves
        // none), whose ProductConversation is not known: the lookup places them.
        let queueOnly = Self.storedQueueRows().filter {
            listStore.serverAggregateId(forTranscriptRowId: $0) == nil && !ComposerDraft.knowsRelation(rowId: $0)
        }
        var seen: Set<String> = []
        let rows = (ComposerDraft.rowsWithoutRelation() + queueOnly)
            .filter { $0 != coordinator && seen.insert($0).inserted }
        guard !rows.isEmpty else { return }
        let generation = apiGeneration
        draftLookupTask = Task { [weak self] in
            for row in rows {
                let found = try? await api.getProductConversation(reference: row, messageLimit: 1)
                guard let self, !Task.isCancelled, self.apiGeneration == generation else { break }
                if let found {
                    ComposerDraft.supply([row: found.product_conversation_id], source: .lookup)
                }
            }
            self?.draftLookupTask = nil
        }
    }

    private func handleAggregateHardDeleted(
        _ deletion: ProductConversationDeletionEvent,
        generation: Int
    ) async {
        guard apiGeneration == generation else { return }
        let aggregateId = deletion.conversation_id
        let cachedIds = cachedProductHistory(productConversationId: aggregateId)?
            .snapshot.segments.map(\.transcript_row_id) ?? []
        let transcriptIds = Set(
            deletion.deleted_conversation_ids
                + listStore.transcriptRowIds(forAggregateId: aggregateId)
                + cachedIds)
        _ = await removeProductHistoryLocally(
            productConversationId: aggregateId,
            transcriptIds: transcriptIds,
            startedGeneration: generation)
    }

    /// Pull to refresh and Retry: the list stream connected anew, a request by the
    /// user; returns once that connection's first list is applied or it ends without.
    func refreshList() async {
        guard let api, isForeground, connectivity.isOnline else { return }
        aggregateEventTask?.cancel()
        aggregateEventTask = nil
        aggregateEventTaskId = nil
        cancelAggregateReconciliation()
        startAggregateEventStream(api: api, generation: apiGeneration)
        guard let taskId = aggregateEventTaskId else { return }
        await withCheckedContinuation { listAttemptWaiters[taskId, default: []].append($0) }
    }

    /// While a pull to refresh or Retry waits for its list.
    var isReconnectingList: Bool {
        aggregateEventTaskId.map { listAttemptWaiters[$0] != nil } ?? false
    }

    private func endListAttempt(_ taskId: UUID) {
        for waiter in listAttemptWaiters.removeValue(forKey: taskId) ?? [] { waiter.resume() }
    }

    private func sessionBelongsToAggregate(
        _ session: ConversationSession,
        transcriptId: String,
        productConversationId: String
    ) -> Bool {
        aggregateIdentity(forTranscriptRowId: transcriptId) == productConversationId
            || session.conversation?.product_conversation_id == productConversationId
            || ConversationSession.cachedConversation(conversationId: transcriptId)?
                .product_conversation_id == productConversationId
    }

    private func recordCloseConfirmationRequired(productConversationId: String) {
        setProductCloseAdmissionFence(
            productConversationId: productConversationId,
            fenced: true)
        closeConfirmationReconciliationProductConversationIds.insert(productConversationId)
    }

    private func completeCloseConfirmationReconciliation(
        _ snapshot: ProductConversationSnapshot,
        productConversationId: String
    ) {
        closeConfirmationReconciliationProductConversationIds.remove(productConversationId)
        reconcileAuthoritativeClose(
            snapshot,
            productConversationId: productConversationId)
    }

    private func reconcileAuthoritativeClose(
        _ snapshot: ProductConversationSnapshot,
        productConversationId: String
    ) {
        if let refreshed = PendingProductCloseConfirmation(snapshot: snapshot) {
            pendingProductCloseConfirmation = refreshed
            setProductCloseAdmissionFence(
                productConversationId: productConversationId,
                fenced: true)
        } else if snapshot.close != nil && !PendingProductCloseConfirmation.isCompleted(snapshot: snapshot) {
            pendingProductCloseConfirmation = nil
            setProductCloseAdmissionFence(
                productConversationId: productConversationId,
                fenced: true)
        } else {
            pendingProductCloseConfirmation = nil
            setProductCloseAdmissionFence(
                productConversationId: productConversationId,
                fenced: false)
        }
    }

    private func setProductCloseAdmissionFence(
        productConversationId: String,
        fenced: Bool
    ) {
        let matchingOpenIds = Set(sessions.compactMap { transcriptId, session in
            sessionBelongsToAggregate(
                session,
                transcriptId: transcriptId,
                productConversationId: productConversationId) ? transcriptId : nil
        })
        let matchingDrainIds = Set(drainSessions.compactMap { transcriptId, session in
            sessionBelongsToAggregate(
                session,
                transcriptId: transcriptId,
                productConversationId: productConversationId) ? transcriptId : nil
        })
        let matchingTranscriptIds = matchingOpenIds.union(matchingDrainIds)
        if fenced {
            closeAdmissionFencedProductConversationIds.insert(productConversationId)
            closeAdmissionFencedTranscriptIds[productConversationId, default: []]
                .formUnion(matchingTranscriptIds)
        } else {
            closeAdmissionFencedProductConversationIds.remove(productConversationId)
        }
        let affectedTranscriptIds = matchingTranscriptIds.union(
            closeAdmissionFencedTranscriptIds[productConversationId] ?? [])
        for transcriptId in affectedTranscriptIds {
            sessions[transcriptId]?.setCloseAdmissionFenced(fenced)
            drainSessions[transcriptId]?.setCloseAdmissionFenced(fenced)
        }
        if !fenced {
            closeAdmissionFencedTranscriptIds.removeValue(forKey: productConversationId)
        }
    }

    private func rehydratePendingProductCloseConfirmation(api: PhoenixAPI) async {
        await rehydratePendingProductCloseConfirmation { productConversationId in
            try await api.getProductConversation(reference: productConversationId)
        }
    }

    private func rehydratePendingProductCloseConfirmation(
        fetch: (String) async throws -> ProductConversationSnapshot
    ) async {
        let activeCloseIds = Set(listStore.conversations.compactMap { row in
            row.product_close_action == .unavailable(reason: .active_close_attempt)
                ? row.aggregateIdentity : nil
        })
        let inactiveCloseIds = closeAdmissionFencedProductConversationIds
            .union(closeConfirmationReconciliationProductConversationIds)
            .subtracting(activeCloseIds)
        for productConversationId in inactiveCloseIds {
            closeConfirmationReconciliationProductConversationIds.remove(productConversationId)
            setProductCloseAdmissionFence(
                productConversationId: productConversationId,
                fenced: false)
        }
        if let pendingProductCloseConfirmation,
           !activeCloseIds.contains(pendingProductCloseConfirmation.productConversationId)
        {
            self.pendingProductCloseConfirmation = nil
            pendingProductCloseResolution.reset()
        }
        for productConversationId in activeCloseIds {
            setProductCloseAdmissionFence(
                productConversationId: productConversationId,
                fenced: true)
        }
        guard pendingProductCloseConfirmation == nil else { return }

        let fenceIdentity = "pending-close-confirmation"
        let rehydrationGeneration = confirmationRehydrationGenerations.begin(
            productConversationId: fenceIdentity)
        let startedGeneration = apiGeneration
        var selectedConfirmation: PendingProductCloseConfirmation?
        for productConversationId in activeCloseIds.sorted() {
            guard let snapshot = try? await fetch(productConversationId),
                  !Task.isCancelled,
                  apiGeneration == startedGeneration,
                  pendingProductCloseConfirmation == nil,
                  confirmationRehydrationGenerations.isCurrent(
                    rehydrationGeneration, productConversationId: fenceIdentity)
            else { continue }

            closeConfirmationReconciliationProductConversationIds.remove(productConversationId)
            if let confirmation = PendingProductCloseConfirmation(snapshot: snapshot) {
                selectedConfirmation = selectedConfirmation ?? confirmation
                setProductCloseAdmissionFence(
                    productConversationId: productConversationId,
                    fenced: true)
            } else if snapshot.close != nil
                        && !PendingProductCloseConfirmation.isCompleted(snapshot: snapshot)
            {
                setProductCloseAdmissionFence(
                    productConversationId: productConversationId,
                    fenced: true)
            } else {
                setProductCloseAdmissionFence(
                    productConversationId: productConversationId,
                    fenced: false)
            }
        }
        guard !Task.isCancelled,
              apiGeneration == startedGeneration,
              pendingProductCloseConfirmation == nil,
              confirmationRehydrationGenerations.isCurrent(
                rehydrationGeneration, productConversationId: fenceIdentity)
        else { return }
        pendingProductCloseConfirmation = selectedConfirmation
    }

    // MARK: - Needs-attention nudges

    let attention: AttentionMonitor
    private let notificationRouter = NotificationRouter()
    private static let nudgesEnabledKey = "phoenix.backgroundNudges"
    private var nudgePreferenceGeneration = 0
    private var attentionEvidenceGeneration = 0

    private(set) var backgroundNudgesEnabled =
        UserDefaults.standard.bool(forKey: AppModel.nudgesEnabledKey)
    private(set) var nudgeAuthorizationHint: String?
    /// Set by a notification tap; the list view navigates and clears it.
    var pendingOpenConversationId: String?
    /// The message a followed link opens its transcript at; the transcript's view takes it.
    var linkedMessage: LinkedMessage?
    /// An open conversation was continued in another transcript: the list view puts the
    /// continuation in place of the route that showed it, and clears this.
    var continuationToFollow: ContinuationFollow?
    /// How often a notification tap opened each conversation: a view that stays
    /// on screen through one learns of it here.
    private(set) var notificationOpens: [String: Int] = [:]

    func noteNotificationOpen(_ conversationId: String) {
        notificationOpens[conversationId, default: 0] += 1
    }

    func resolvedNavigationConversationId(
        aggregateId: String?,
        latestTranscriptRowId: String
    ) -> String {
        if connectivity.isOnline {
            return latestTranscriptRowId
        }
        guard let aggregateId else { return latestTranscriptRowId }
        return listStore.cachedNavigationTranscriptRowId(
            forAggregateId: aggregateId,
            latestTranscriptRowId: latestTranscriptRowId)
    }

    /// A cached Product History, as it is shown: drafts of its rows that have no
    /// relation take the one it supplies (REQ-IOS-026).
    func shownCachedProductHistory(productConversationId: String) -> CachedProductHistory? {
        let cached = cachedProductHistory(productConversationId: productConversationId)
        if let cached { Self.supplyRelations(from: cached, productConversationId: productConversationId, onlyWhereMissing: true) }
        return cached
    }

    static func supplyRelations(
        from history: CachedProductHistory, productConversationId: String, onlyWhereMissing: Bool
    ) {
        ComposerDraft.supply(
            Dictionary(history.snapshot.segments.map { ($0.transcript_row_id, productConversationId) },
                       uniquingKeysWith: { first, _ in first }),
            source: .productHistory, onlyWhereMissing: onlyWhereMissing)
    }

    func cachedProductHistory(productConversationId: String) -> CachedProductHistory? {
        ProductHistorySnapshotStore.load(productConversationId: productConversationId)
    }

    func notificationNavigationId(for notifiedId: String) -> String {
        guard let aggregateId = listStore.aggregateId(forTranscriptRowId: notifiedId) else {
            return notifiedId
        }
        if listStore.conversations.contains(where: {
            $0.aggregateIdentity == aggregateId && $0.archived == true
        }) {
            return aggregateId
        }
        return resolvedNavigationConversationId(
            aggregateId: aggregateId,
            latestTranscriptRowId: notifiedId)
    }

    func loadProductHistory(productConversationId: String) async throws -> CachedProductHistory {
        guard let api, connectivity.isOnline else {
            if let cached = shownCachedProductHistory(productConversationId: productConversationId) {
                return cached
            }
            throw APIError.transport(underlying: URLError(.notConnectedToInternet))
        }
        let startedGeneration = apiGeneration
        let writer = ProductHistorySnapshotStore.writer(productConversationId: productConversationId)
        let startedHistoryGeneration = productHistoryGenerations.begin(
            productConversationId: productConversationId)
        let revision = writer.reserveRevision()
        var snapshot: ProductConversationSnapshot?
        var before: String?
        var seenCursors: Set<String> = []
        do {
            repeat {
                let page = try await api.getProductConversation(
                    reference: productConversationId,
                    before: before)
                guard !Task.isCancelled,
                      apiGeneration == startedGeneration,
                      productHistoryGenerations.isCurrent(
                          startedHistoryGeneration,
                          productConversationId: productConversationId)
                else {
                    throw ProductHistoryLoadError.staleServerGeneration
                }
                guard page.product_conversation_id == productConversationId else {
                    throw ProductHistoryLoadError.aggregateIdentityChanged
                }
                snapshot = try await Task.detached(priority: .userInitiated) {
                    try ProductHistorySnapshotStore.merging(snapshot, page: page)
                }.value
                guard page.has_older else { break }
                guard let next = page.before, !next.isEmpty else {
                    throw ProductHistoryLoadError.missingCursor
                }
                guard seenCursors.insert(next).inserted else {
                    throw ProductHistoryLoadError.repeatedCursor
                }
                before = next
            } while true
        } catch let error as APIError where error.isNotFound {
            throw ProductHistoryLoadError.notFound
        }

        guard !Task.isCancelled,
              apiGeneration == startedGeneration,
              productHistoryGenerations.isCurrent(
                  startedHistoryGeneration,
                  productConversationId: productConversationId),
              let snapshot
        else {
            throw ProductHistoryLoadError.staleServerGeneration
        }
        let cached = CachedProductHistory(snapshot: snapshot, fetchedAt: Date())
        guard await writer.save(cached, revision: revision),
              !Task.isCancelled,
              apiGeneration == startedGeneration,
              productHistoryGenerations.isCurrent(
                  startedHistoryGeneration,
                  productConversationId: productConversationId)
        else {
            throw ProductHistoryLoadError.staleServerGeneration
        }
        deletedProductHistoryIds.remove(productConversationId)
        Self.supplyRelations(from: cached, productConversationId: productConversationId, onlyWhereMissing: false)
        return cached
    }

    /// Where a link's conversation opens: the list's row it names, by transcript id,
    /// Product Conversation or slug, resolved as a list tap is. A reference the list does
    /// not have is resolved by the server, as the web's route is; failing that, the
    /// reference itself is opened, and shows as unavailable.
    func navigationId(forLinkedConversation reference: String) async -> String {
        let rows = listStore.conversations
        if let row = rows.first(where: { $0.id == reference })
            ?? rows.first(where: { $0.aggregateIdentity == reference })
            ?? rows.first(where: { $0.slug == reference })
        {
            return row.archived == true ? row.aggregateIdentity : navigationConversationId(for: row)
        }
        // An earlier transcript of a conversation the list has: its current row.
        if let aggregate = listStore.aggregateId(forTranscriptRowId: reference),
           let row = rows.first(where: { $0.aggregateIdentity == aggregate })
        {
            return row.archived == true ? row.aggregateIdentity : navigationConversationId(for: row)
        }
        if listStore.aggregateId(forTranscriptRowId: reference) == nil, let api, connectivity.isOnline,
           let snapshot = try? await api.getProductConversation(reference: reference, messageLimit: 1)
        {
            return snapshot.latest_transcript_row_id
        }
        return notificationNavigationId(for: reference)
    }

    func navigationConversationId(for conversation: Conversation) -> String {
        resolvedNavigationConversationId(
            aggregateId: conversation.product_conversation_id,
            latestTranscriptRowId: conversation.transcriptRowIdentity)
    }

    func setBackgroundNudges(_ enabled: Bool) async {
        nudgePreferenceGeneration &+= 1
        let generation = nudgePreferenceGeneration
        nudgeAuthorizationHint = nil
        if enabled {
            guard await AttentionMonitor.requestAuthorization() else {
                guard generation == nudgePreferenceGeneration else { return }
                nudgeAuthorizationHint =
                    "Notifications are off for Phoenix in iOS Settings — enable them there first."
                backgroundNudgesEnabled = false
                UserDefaults.standard.set(false, forKey: Self.nudgesEnabledKey)
                return
            }
        }
        guard generation == nudgePreferenceGeneration else { return }
        backgroundNudgesEnabled = enabled
        UserDefaults.standard.set(enabled, forKey: Self.nudgesEnabledKey)
        if enabled {
            BackgroundRefresh.scheduleNext()
        } else {
            BackgroundRefresh.cancelPending()
        }
    }

    /// One background-fetch cycle: fetch the list, notify on attention
    /// transitions, and opportunistically freshen the cached list so the
    /// next cold open is newer. Returns success for BGTask accounting.
    func runBackgroundAttentionCheck() async -> Bool {
        guard backgroundNudgesEnabled, let api else { return false }
        let startedGeneration = apiGeneration
        let startedNudgeGeneration = nudgePreferenceGeneration
        let startedEvidenceGeneration = attentionEvidenceGeneration
        let listToken = listStore.externalRefreshToken()
        guard let page = try? await api.listConversationPage() else { return false }
        let fresh = page.conversations
        let provisioningShells = await listStore.confirmedMissingProvisioningShellRows(
            api: api,
            fresh: fresh)
        guard !Task.isCancelled,
              backgroundNudgesEnabled,
              apiGeneration == startedGeneration,
              nudgePreferenceGeneration == startedNudgeGeneration,
              attentionEvidenceGeneration == startedEvidenceGeneration,
              listStore.applyExternal(
                fresh,
                preserving: provisioningShells,
                annotations: page,
                startedAt: listToken)
        else { return false }
        let isCurrent: @MainActor () -> Bool = { [weak self] in
            guard let self else { return false }
            return self.backgroundNudgesEnabled
                && self.apiGeneration == startedGeneration
                && self.nudgePreferenceGeneration == startedNudgeGeneration
                && self.attentionEvidenceGeneration == startedEvidenceGeneration
                && !Task.isCancelled
        }
        await attention.refreshOrdinaryAndNotifyIfNeeded(
            from: fresh,
            preservingAggregateIds: rememberedCoordinatorAggregateIds(),
            isCurrent: isCurrent)
        guard isCurrent() else { return false }

        let coordinator = await Self.coordinatorAttentionEvidence(
            rememberedId: coordinatorConversationId,
            fetch: { _ in try await api.getCoordinatorProjection() },
            cached: { ConversationSession.cachedConversation(conversationId: $0) })
        guard isCurrent() else { return false }
        if let coordinator {
            await attention.refreshAdditionalEvidenceAndNotifyIfNeeded(
                from: [coordinator],
                isCurrent: isCurrent)
        }
        return isCurrent()
    }

    static func coordinatorAttentionEvidence(
        rememberedId: String?,
        fetch: (String) async throws -> Conversation,
        cached: (String) -> Conversation?
    ) async -> Conversation? {
        try? await coordinatorForAttention(
            rememberedId: rememberedId,
            fetch: fetch,
            cached: cached)
    }

    static func coordinatorForAttention(
        rememberedId: String?,
        fetch: (String) async throws -> Conversation,
        cached: (String) -> Conversation?
    ) async throws -> Conversation? {
        guard let rememberedId else { return nil }
        do {
            return try await fetch(rememberedId)
        } catch let error as APIError where error.isTransport {
            guard let cached = cached(rememberedId) else { throw error }
            return cached
        }
    }

    nonisolated static func attentionConversations(
        ordinary: [Conversation],
        coordinator: Conversation?
    ) -> [Conversation] {
        guard let coordinator else { return ordinary }
        return ordinary.filter { $0.aggregateIdentity != coordinator.aggregateIdentity } + [coordinator]
    }

    private func rememberedCoordinatorAggregateIds() -> Set<String> {
        guard let coordinatorConversationId else { return [] }
        let aggregateId = listStore.aggregateId(forTranscriptRowId: coordinatorConversationId)
            ?? ConversationSession.cachedConversation(conversationId: coordinatorConversationId)?
                .aggregateIdentity
            ?? coordinatorConversationId
        return [aggregateId]
    }

    // MARK: - Coordinator

    /// The fleet Coordinator's conversation id, remembered across launches
    /// so its cached transcript opens offline and its list row is badged.
    /// Per-server state — cleared on sign-out.
    private(set) var coordinatorConversationId: String? =
        UserDefaults.standard.string(forKey: AppModel.coordinatorIdKey)

    var coordinatorAvailableOffline: Bool {
        guard let id = coordinatorConversationId else { return false }
        return ConversationSession.hasCachedSnapshot(conversationId: id)
    }


    /// Resolve the Coordinator conversation to open. Online: get-or-create
    /// on the server (it's an ordinary conversation; everything downstream
    /// is the normal conversation surface). Offline: fall back to the
    /// remembered id so the cached transcript still opens — asking new
    /// questions then queues through the outbox like any conversation.
    func openCoordinator() async -> String? {
        if let api, connectivity.isOnline {
            let startedGeneration = apiGeneration
            do {
                let conversation = try await api.ensureCoordinator()
                guard apiGeneration == startedGeneration, connectivity.isOnline else {
                    return nil
                }
                coordinatorConversationId = conversation.id
                UserDefaults.standard.set(conversation.id, forKey: Self.coordinatorIdKey)
                ComposerDraft.shared(rowId: conversation.id).markCoordinator()
                listStore.upsert(conversation)
                return conversation.id
            } catch {
                guard !Task.isCancelled, apiGeneration == startedGeneration else { return nil }
                if let apiError = error as? APIError,
                   apiError.isTransport,
                   let cached = coordinatorConversationId,
                   ConversationSession.hasCachedSnapshot(conversationId: cached) {
                    return cached
                }
                lastActionError = (error as? APIError)?.errorDescription
                    ?? error.localizedDescription
                return nil
            }
        }
        if let cached = coordinatorConversationId,
           ConversationSession.hasCachedSnapshot(conversationId: cached) {
            return cached
        }
        lastActionError = "Opening the Coordinator offline needs a cached conversation."
        return nil
    }

    /// Online-only archive. Returns false with `lastActionError` on failure.
    var lastActionError: String?

    private func requireEmptyAggregateOutboxes(transcriptIds: Set<String>) async -> Bool {
        let hasVisibleMessages = transcriptIds.contains {
            sessions[$0]?.outbox.visibleEntries.isEmpty == false
        }
        guard !hasVisibleMessages else {
            lastActionError = "This conversation has queued or unconfirmed messages. Retry or discard them before closing."
            return false
        }
        // A send being handed from a draft to its queue is a queued message too.
        guard !transcriptIds.contains(where: { ComposerDraft.shared(rowId: $0).submission != nil }) else {
            lastActionError = "A message is still being queued. Wait for it to finish before closing."
            return false
        }
        for transcriptId in transcriptIds {
            if let session = sessions[transcriptId] {
                _ = await session.outbox.flushPersistence()
            }
        }
        guard transcriptIds.allSatisfy({
            if case .empty = Outbox.storedContents(conversationId: $0) { return true }
            return false
        }) else {
            lastActionError = "This conversation has queued or unreadable messages. Resolve them before closing."
            return false
        }
        return true
    }

    /// Advance the read cursor of the conversation whose row is on screen.
    /// Conversation payloads carry no ProductConversation identity, and the
    /// server advances through the latest message of the newest row. So each
    /// attempt fetches the list, and sends only if it names this row as that
    /// one and the caller cancelled nothing and still shows its latest message.
    func advanceRead(
        viewing rowId: String,
        advance: ProductConversationReadAdvance,
        showsLatest: @MainActor () -> Bool
    ) async {
        guard let api, connectivity.isOnline else { return }
        let startedGeneration = apiGeneration
        guard let page = try? await api.listConversationPage() else { return }
        let identity: String?
        if rowId == coordinatorConversationId {
            // Its list entry names no row.
            guard let head = try? await api.getCoordinatorProjection(), head.id == rowId else { return }
            identity = page.coordinator?.product_conversation_id
        } else {
            identity = page.conversations.first { $0.transcriptRowIdentity == rowId }?.serverIdentity
        }
        guard let identity, !Task.isCancelled, apiGeneration == startedGeneration, showsLatest()
        else { return }
        await advanceRead(productConversationId: identity, advance: advance)
    }

    /// Advance the server read cursor for a conversation the user is looking
    /// at. Best-effort: a missed advance only leaves an unread dot until the
    /// next view.
    @discardableResult
    func advanceRead(productConversationId: String, advance: ProductConversationReadAdvance) async -> Bool {
        guard ClientOperation.readState.policy == .onlineOnly,
              let api, connectivity.isOnline else { return false }
        let startedGeneration = apiGeneration
        guard let state = try? await api.markProductConversationRead(
            productConversationId: productConversationId, advance: advance),
              apiGeneration == startedGeneration
        else { return false }
        listStore.setReadState(state, forAggregateId: productConversationId)
        return true
    }

    /// Explicit "mark unread to revisit later" / "mark read" from the list.
    func setUnread(_ unread: Bool, productConversationId: String) async {
        guard ClientOperation.readState.policy == .onlineOnly,
              let api, connectivity.isOnline
        else {
            lastActionError = "Changing read state needs a connection."
            return
        }
        let startedGeneration = apiGeneration
        do {
            let state = unread
                ? try await api.markProductConversationUnread(productConversationId: productConversationId)
                : try await api.markProductConversationRead(
                    productConversationId: productConversationId, advance: .acknowledged)
            guard apiGeneration == startedGeneration else { return }
            listStore.setReadState(state, forAggregateId: productConversationId)
        } catch {
            lastActionError = (error as? APIError)?.errorDescription ?? error.localizedDescription
        }
    }

    /// How a rename names the conversation.
    enum Rename: Equatable {
        case title(String)
        /// The server generates a name from the opening message.
        case generated
    }

    /// The server's answer is not put into the list: the list stream sends the renamed row,
    /// and this answer may be older than a list the stream has already sent.
    @discardableResult
    func renameProductConversation(_ conversation: Conversation, _ rename: Rename) async -> Bool {
        guard ClientOperation.rename.policy == .onlineOnly,
              let api, connectivity.isOnline
        else {
            lastActionError = "Renaming needs a connection."
            return false
        }
        let reference = conversation.aggregateIdentity
        do {
            switch rename {
            case .title(let title):
                _ = try await api.renameProductConversation(reference: reference, title: title)
            case .generated:
                _ = try await api.regenerateProductConversationName(reference: reference)
            }
            return true
        } catch {
            lastActionError = (error as? APIError)?.errorDescription ?? error.localizedDescription
            return false
        }
    }

    @discardableResult
    func closeProductConversation(_ conversation: Conversation) async -> Bool {
        _ = confirmationRehydrationGenerations.begin(
            productConversationId: "pending-close-confirmation")
        guard ClientOperation.close.policy == .onlineOnly else { return false }
        let conversationId = conversation.transcriptRowIdentity
        let transcriptIds = Set(
            listStore.transcriptRowIds(forAggregateId: conversation.aggregateIdentity)
                + [conversationId])
        let startedGeneration = apiGeneration
        guard let api, connectivity.isOnline else {
            lastActionError = "Closing needs a connection — it can't be queued."
            return false
        }
        guard closingProductConversationIds.insert(conversation.aggregateIdentity).inserted else {
            return false
        }
        let startedCloseActionGeneration = closeActionGenerations.begin(
            productConversationId: conversation.aggregateIdentity)
        defer {
            closingProductConversationIds.remove(conversation.aggregateIdentity)
            closeActionGenerations.end(
                startedCloseActionGeneration,
                productConversationId: conversation.aggregateIdentity)
        }
        guard await requireEmptyAggregateOutboxes(transcriptIds: transcriptIds) else {
            return false
        }
        guard apiGeneration == startedGeneration else { return false }
        let aggregateSessions = transcriptIds.compactMap { transcriptId in
            session(for: transcriptId).map { (transcriptId, $0) }
        }
        var fencedSessions: [ConversationSession] = []
        for (_, session) in aggregateSessions {
            guard session.beginArchiving() else {
                fencedSessions.forEach { $0.endArchiving() }
                lastActionError = "This conversation has queued or unconfirmed messages. Retry or discard them before closing."
                return false
            }
            fencedSessions.append(session)
        }
        var closed = false
        defer {
            if !closed,
               !closeAdmissionFencedProductConversationIds.contains(conversation.aggregateIdentity)
            {
                fencedSessions.forEach { $0.endArchiving() }
            }
        }
        do {
            try await api.closeProductConversation(reference: conversation.aggregateIdentity)
            guard apiGeneration == startedGeneration else { return false }
            closed = true
            return await finalizeProductCloseLocally(
                productConversationId: conversation.aggregateIdentity,
                transcriptIds: transcriptIds,
                startedGeneration: startedGeneration)
        } catch {
            guard apiGeneration == startedGeneration,
                  closeActionGenerations.isCurrent(
                      startedCloseActionGeneration,
                      productConversationId: conversation.aggregateIdentity)
            else { return false }
            if let apiError = error as? APIError,
               apiError.isCloseAlreadyHistory
            {
                closed = true
                return await finalizeProductCloseLocally(
                    productConversationId: conversation.aggregateIdentity,
                    transcriptIds: transcriptIds,
                    startedGeneration: startedGeneration)
            }
            if let apiError = error as? APIError,
               ["close_stop_work_confirmation_required", "close_loss_confirmation_required"]
                .contains(apiError.serverErrorType)
            {
                recordCloseConfirmationRequired(
                    productConversationId: conversation.aggregateIdentity)
                if let snapshot = try? await api.getProductConversation(
                    reference: conversation.aggregateIdentity),
                   apiGeneration == startedGeneration
                {
                    completeCloseConfirmationReconciliation(
                        snapshot,
                        productConversationId: conversation.aggregateIdentity)
                }
                return false
            }
            lastActionError = error.localizedDescription
            return false
        }
    }

    private func finalizeProductCloseLocally(
        productConversationId: String,
        transcriptIds: Set<String>,
        startedGeneration: Int
    ) async -> Bool {
        guard apiGeneration == startedGeneration else { return false }
        listStore.projectHistory(aggregateId: productConversationId)
        for transcriptId in transcriptIds {
            sessions.removeValue(forKey: transcriptId)?.stop()
            drainSessions.removeValue(forKey: transcriptId)?.stop()
        }
        _ = try? await loadProductHistory(productConversationId: productConversationId)
        guard apiGeneration == startedGeneration else { return false }
        listStore.projectHistory(aggregateId: productConversationId)
        removeAttentionNotifications(productConversationId: productConversationId)
        return true
    }

    func resolvePendingProductCloseConfirmation(confirm: Bool) async {
        _ = confirmationRehydrationGenerations.begin(
            productConversationId: "pending-close-confirmation")
        guard connectivity.isOnline else {
            lastActionError = "Resolving a Close confirmation needs a connection — reconnect and try again."
            return
        }
        guard let pending = pendingProductCloseConfirmation,
              let kind = pending.kind,
              let api
        else { return }
        if kind == .losses && confirm,
           (!ProductCloseLossInventory.isComplete(pending.close.losses)
               || pending.close.confirmation_snapshot == nil)
        {
            lastActionError = "Close confirmation is missing its exact retirement loss inventory."
            return
        }
        let startedGeneration = apiGeneration
        let transcriptIds = Set(
            listStore.transcriptRowIds(forAggregateId: pending.productConversationId)
                + [pending.transcriptRowId])
        if confirm {
            guard await requireEmptyAggregateOutboxes(transcriptIds: transcriptIds) else {
                return
            }
        }
        guard apiGeneration == startedGeneration else { return }
        guard let actionGeneration = pendingProductCloseResolution.begin(
            productConversationId: pending.productConversationId)
        else { return }
        defer {
            pendingProductCloseResolution.end(
                actionGeneration, productConversationId: pending.productConversationId)
        }
        do {
            if confirm {
                switch kind {
                case .stopWork:
                    try await api.confirmCloseStopWork(
                        conversationId: pending.transcriptRowId,
                        attemptId: pending.close.attempt_id)
                case .losses:
                    guard let inspection = pending.close.confirmation_snapshot else { return }
                    try await api.confirmCloseLossRetirement(
                        conversationId: pending.transcriptRowId,
                        attemptId: pending.close.attempt_id,
                        inspection: inspection)
                case .repair:
                    try await api.retryCloseRetirement(
                        conversationId: pending.transcriptRowId,
                        attemptId: pending.close.attempt_id)
                }
            } else if kind == .repair {
                pendingProductCloseConfirmation = nil
                return
            } else {
                try await api.cancelClose(
                    conversationId: pending.transcriptRowId,
                    attemptId: pending.close.attempt_id)
                guard isCurrentPendingCloseAction(
                    actionGeneration,
                    productConversationId: pending.productConversationId,
                    apiGeneration: startedGeneration)
                else { return }
                let snapshot = try await api.getProductConversation(
                    reference: pending.productConversationId)
                guard isCurrentPendingCloseAction(
                    actionGeneration,
                    productConversationId: pending.productConversationId,
                    apiGeneration: startedGeneration)
                else { return }
                reconcileAuthoritativeClose(
                    snapshot,
                    productConversationId: pending.productConversationId)
            }
            guard isCurrentPendingCloseAction(
                actionGeneration,
                productConversationId: pending.productConversationId,
                apiGeneration: startedGeneration)
            else { return }
            if confirm && kind == .repair {
                let snapshot = try await api.getProductConversation(
                    reference: pending.productConversationId)
                guard isCurrentPendingCloseAction(
                    actionGeneration,
                    productConversationId: pending.productConversationId,
                    apiGeneration: startedGeneration)
                else { return }
                if let refreshed = PendingProductCloseConfirmation(snapshot: snapshot) {
                    pendingProductCloseConfirmation = refreshed
                } else if PendingProductCloseConfirmation.isCompleted(snapshot: snapshot) {
                    let transcriptIds = Set(
                        listStore.transcriptRowIds(forAggregateId: pending.productConversationId)
                            + [snapshot.latest_transcript_row_id])
                    _ = await finalizeProductCloseLocally(
                        productConversationId: pending.productConversationId,
                        transcriptIds: transcriptIds,
                        startedGeneration: startedGeneration)
                } else {
                    pendingProductCloseConfirmation = nil
                    if snapshot.close?.phase == .completed || snapshot.close == nil {
                        setProductCloseAdmissionFence(
                            productConversationId: pending.productConversationId,
                            fenced: false)
                    }
                }
            } else if confirm {
                pendingProductCloseConfirmation = nil
                _ = await finalizeProductCloseLocally(
                    productConversationId: pending.productConversationId,
                    transcriptIds: transcriptIds,
                    startedGeneration: startedGeneration)
            }
        } catch {
            guard isCurrentPendingCloseAction(
                actionGeneration,
                productConversationId: pending.productConversationId,
                apiGeneration: startedGeneration)
            else { return }
            if let snapshot = try? await api.getProductConversation(
                reference: pending.productConversationId),
               isCurrentPendingCloseAction(
                   actionGeneration,
                   productConversationId: pending.productConversationId,
                   apiGeneration: startedGeneration)
            {
                if PendingProductCloseConfirmation.isCompleted(snapshot: snapshot) {
                    pendingProductCloseConfirmation = nil
                    let reconciledTranscriptIds = Set(
                        transcriptIds + [snapshot.latest_transcript_row_id])
                    _ = await finalizeProductCloseLocally(
                        productConversationId: pending.productConversationId,
                        transcriptIds: reconciledTranscriptIds,
                        startedGeneration: startedGeneration)
                    return
                } else {
                    pendingProductCloseConfirmation = PendingProductCloseConfirmation(snapshot: snapshot)
                }
            }
            guard isCurrentPendingCloseAction(
                actionGeneration,
                productConversationId: pending.productConversationId,
                apiGeneration: startedGeneration)
            else { return }
            lastActionError = error.localizedDescription
        }
    }

    private func isCurrentPendingCloseAction(
        _ actionGeneration: Int,
        productConversationId: String,
        apiGeneration startedGeneration: Int
    ) -> Bool {
        apiGeneration == startedGeneration
            && pendingProductCloseResolution.isCurrent(
                actionGeneration, productConversationId: productConversationId)
    }

    private func removeProductHistoryLocally(
        productConversationId: String,
        transcriptIds: Set<String>,
        protectedTranscriptIds: Set<String> = [],
        startedGeneration: Int,
        tombstonesInstalled: (() -> Void)? = nil
    ) async -> Bool {
        guard apiGeneration == startedGeneration else { return false }

        let retainedTranscriptIds = Set(sessions.compactMap { transcriptId, session in
            sessionBelongsToAggregate(
                session,
                transcriptId: transcriptId,
                productConversationId: productConversationId) ? transcriptId : nil
        }).union(drainSessions.compactMap { transcriptId, session in
            sessionBelongsToAggregate(
                session,
                transcriptId: transcriptId,
                productConversationId: productConversationId) ? transcriptId : nil
        })
        let allTranscriptIds = transcriptIds.union(retainedTranscriptIds)
            .subtracting(protectedTranscriptIds)
        deletedProductHistoryIds.insert(productConversationId)
        deletedProductHistoryIds.formUnion(allTranscriptIds)
        tombstonesInstalled?()
        // The drafts first: recorded for removal and removed before the history and the
        // conversation that would find them again are.
        _ = await ComposerDraft.removeDeleted(rowIds: allTranscriptIds, productConversationId: productConversationId)
        guard apiGeneration == startedGeneration else { return false }

        _ = productHistoryGenerations.begin(productConversationId: productConversationId)
        let historyWriter = ProductHistorySnapshotStore.writer(
            productConversationId: productConversationId)
        let revision = historyWriter.reserveRevision()
        await historyWriter.remove(revision: revision)
        guard apiGeneration == startedGeneration else { return false }

        for transcriptId in allTranscriptIds {
            guard apiGeneration == startedGeneration else { return false }
            let openOwner = sessions.removeValue(forKey: transcriptId)
            let drainOwner = drainSessions.removeValue(forKey: transcriptId)
            let owners = [openOwner, drainOwner].compactMap { $0 }
            owners.forEach { $0.markHardDeleted() }

            for session in owners {
                guard apiGeneration == startedGeneration else { return false }
                await session.clearCachedSnapshotAndWait()
                guard apiGeneration == startedGeneration else { return false }
                await session.outbox.clearAndWait()
                guard apiGeneration == startedGeneration else { return false }
            }
            DiskStore.remove(name: "conv-\(transcriptId)")
            DiskStore.remove(name: "outbox-\(transcriptId)")
        }

        guard apiGeneration == startedGeneration else { return false }
        listStore.remove(aggregateId: productConversationId)
        if pendingProductCloseConfirmation?.productConversationId == productConversationId {
            pendingProductCloseConfirmation = nil
            pendingProductCloseResolution.reset()
        }
        closingProductConversationIds.remove(productConversationId)
        setProductCloseAdmissionFence(productConversationId: productConversationId, fenced: false)
        _ = closeActionGenerations.begin(productConversationId: productConversationId)
        _ = confirmationRehydrationGenerations.begin(
            productConversationId: "pending-close-confirmation")
        closeConfirmationReconciliationProductConversationIds.remove(productConversationId)
        if pendingOpenConversationId == productConversationId
            || allTranscriptIds.contains(pendingOpenConversationId ?? "")
        {
            pendingOpenConversationId = nil
        }
        removeAttentionNotifications(productConversationId: productConversationId)
        return true
    }

    #if DEBUG
    func installAPIForTesting(
        baseURL: URL = URL(string: "http://127.0.0.1:1")!,
        configuration: URLSessionConfiguration = .default
    ) {
        apiGeneration &+= 1
        aggregateEventTask?.cancel()
        aggregateEventTask = nil
        aggregateEventTaskId = nil
        cancelAggregateReconciliation()
        api = PhoenixAPI(
            baseURL: baseURL, password: nil, allowSelfSigned: false, configuration: configuration)
    }

    var apiGenerationForTesting: Int { apiGeneration }

    func handleHardDeletedForTesting(_ conversationId: String, aggregateIdentity: String?) {
        handleHardDeleted(conversationId, aggregateIdentity: aggregateIdentity)
    }

    func prepareAggregateReconciliationForTesting() -> UUID {
        cancelAggregateReconciliation()
        let id = UUID()
        aggregateReconciliationId = id
        return id
    }

    func applyAggregateListForReconciliationForTesting(
        _ fresh: [Conversation],
        reconciliationId: UUID
    ) async -> Bool {
        await applyAggregateListForReconciliation(
            fresh,
            startedAt: listStore.externalRefreshToken(),
            startedGeneration: apiGeneration,
            reconciliationId: reconciliationId)
    }

    func rehydratePendingProductCloseConfirmationForTesting(
        fetch: (String) async throws -> ProductConversationSnapshot
    ) async {
        await rehydratePendingProductCloseConfirmation(fetch: fetch)
    }

    var attentionEvidenceGenerationForTesting: Int { attentionEvidenceGeneration }

    func seedForegroundAttentionForTesting() {
        seedForegroundAttention()
    }

    func cancelAggregateReconciliationForTesting() {
        cancelAggregateReconciliation()
    }

    func rebuildAPIForTesting() {
        rebuildAPI()
    }

    func drainSessionForTesting(_ conversationId: String) -> ConversationSession? {
        drainSessions[conversationId]
    }

    func setListStreamFirstDeadlineForTesting(_ deadline: TimeInterval) {
        listStreamFirstDeadline = deadline
    }

    var aggregateEventStreamOwnedForTesting: Bool {
        aggregateEventTask != nil
    }

    func startAggregateEventStreamForTesting() {
        guard let api else { return }
        startAggregateEventStream(api: api, generation: apiGeneration)
    }

    func fenceProductCloseForTesting(
        productConversationId: String,
        fenced: Bool
    ) {
        setProductCloseAdmissionFence(
            productConversationId: productConversationId,
            fenced: fenced)
    }

    func installPendingProductCloseConfirmationForTesting(
        _ pending: PendingProductCloseConfirmation,
        resolving: Bool = false
    ) {
        _ = confirmationRehydrationGenerations.begin(
            productConversationId: "pending-close-confirmation")
        pendingProductCloseConfirmation = pending
        setProductCloseAdmissionFence(
            productConversationId: pending.productConversationId,
            fenced: true)
        if resolving {
            _ = pendingProductCloseResolution.begin(
                productConversationId: pending.productConversationId)
        }
    }

    func locallyOwnedOrdinaryAggregatesForTesting() -> [String: Set<String>] {
        locallyOwnedOrdinaryAggregates()
    }

    func installDrainSessionForTesting(conversationId: String) -> ConversationSession? {
        guard let api else { return nil }
        let session = ConversationSession(
            conversationId: conversationId,
            api: api,
            connectivity: connectivity)
        drainSessions[conversationId] = session
        return session
    }

    var closeConfirmationReconciliationIdsForTesting: Set<String> {
        closeConfirmationReconciliationProductConversationIds
    }

    func recordCloseConfirmationRequiredForTesting(productConversationId: String) {
        recordCloseConfirmationRequired(productConversationId: productConversationId)
    }

    func completeCloseConfirmationReconciliationForTesting(
        _ snapshot: ProductConversationSnapshot,
        productConversationId: String
    ) {
        completeCloseConfirmationReconciliation(
            snapshot,
            productConversationId: productConversationId)
    }

    func reconcileAuthoritativeCloseForTesting(
        _ snapshot: ProductConversationSnapshot,
        productConversationId: String
    ) {
        reconcileAuthoritativeClose(
            snapshot,
            productConversationId: productConversationId)
    }

    func removeProductHistoryLocallyForTesting(
        productConversationId: String,
        transcriptIds: Set<String>,
        tombstonesInstalled: (() -> Void)? = nil
    ) async -> Bool {
        await removeProductHistoryLocally(
            productConversationId: productConversationId,
            transcriptIds: transcriptIds,
            startedGeneration: apiGeneration,
            tombstonesInstalled: tombstonesInstalled)
    }

    func handleAggregateHardDeletedForTesting(
        productConversationId: String,
        transcriptIds: [String]
    ) async {
        await handleAggregateHardDeleted(
            ProductConversationDeletionEvent(
                conversation_id: productConversationId,
                deleted_conversation_ids: transcriptIds),
            generation: apiGeneration)
    }
    #endif

    private func removeAttentionNotifications(productConversationId: String) {
        let identifier = "attention-\(productConversationId)"
        UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: [identifier])
        UNUserNotificationCenter.current().removePendingNotificationRequests(withIdentifiers: [identifier])
    }

    @discardableResult
    func archive(conversationId: String) async -> Bool {
        guard ClientOperation.archive.policy == .onlineOnly else { return false }
        let serverIdentifiesCoordinator = conversationId == coordinatorConversationId
            || listStore.conversations.first {
                $0.transcriptRowIdentity == conversationId
            }?.isCoordinator == true
        guard conversationId != coordinatorConversationId, !serverIdentifiesCoordinator else {
            lastActionError = "The Coordinator is a permanent fleet conversation and can't be archived."
            return false
        }
        guard let api, connectivity.isOnline else {
            lastActionError = "Archiving needs a connection — it can't be queued."
            return false
        }
        let hasInMemoryMessages = sessions[conversationId]?.outbox.visibleEntries.isEmpty == false
        guard !hasInMemoryMessages else {
            lastActionError =
                "This conversation has queued or unconfirmed messages. Retry or discard them before archiving."
            return false
        }
        if let session = sessions[conversationId] {
            _ = await session.outbox.flushPersistence()
        }
        switch Outbox.storedContents(conversationId: conversationId) {
        case .empty:
            break
        case .hasVisibleEntries:
            lastActionError =
                "This conversation has queued or unconfirmed messages. Retry or discard them before archiving."
            return false
        case .inaccessible:
            lastActionError =
                "This conversation's queued-message store can't be read by this app version. Upgrade or clear the cache before archiving."
            return false
        }
        guard let session = session(for: conversationId), session.beginArchiving() else {
            lastActionError =
                "This conversation has queued or unconfirmed messages. Retry or discard them before archiving."
            return false
        }
        var archived = false
        defer {
            if !archived { session.endArchiving() }
        }
        do {
            try await api.archive(conversationId: conversationId)
            archived = true
            session.stop()
            await session.clearCachedSnapshotAndWait()
            await session.outbox.clearAndWait()
            sessions[conversationId] = nil
            let aggregateId = listStore.aggregateId(forTranscriptRowId: conversationId)
            if let aggregateId {
                listStore.remove(aggregateId: aggregateId)
            }
            let notificationId = aggregateId ?? conversationId
            UNUserNotificationCenter.current().removeDeliveredNotifications(
                withIdentifiers: ["attention-\(notificationId)"])
            UNUserNotificationCenter.current().removePendingNotificationRequests(
                withIdentifiers: ["attention-\(notificationId)"])
            return true
        } catch {
            lastActionError = (error as? APIError)?.errorDescription
                ?? error.localizedDescription
            return false
        }
    }

    func foregrounded() {
        let returned = !isForeground
        isForeground = true
        if let api {
            if returned {
                holdDeliveryForList()
                api.abandonConnections()
                for session in sessions.values { session.resumeReading() }
            }
            startAggregateEventStream(api: api, generation: apiGeneration)
        }
    }

    private func locallyOwnedOrdinaryAggregates() -> [String: Set<String>] {
        var owned: [String: Set<String>] = [:]
        let coordinatorAggregateIds = rememberedCoordinatorAggregateIds()
        let rememberedCoordinatorTranscriptId = coordinatorConversationId
        func add(aggregateId: String, transcriptId: String?) {
            if let transcriptId { owned[aggregateId, default: []].insert(transcriptId) }
            else { owned[aggregateId, default: []] = owned[aggregateId, default: []] }
        }

        for row in listStore.conversations where !row.isCoordinator
            && row.transcriptRowIdentity != rememberedCoordinatorTranscriptId
            && !coordinatorAggregateIds.contains(row.aggregateIdentity)
        {
            guard let aggregateId = row.serverIdentity else { continue }
            add(aggregateId: aggregateId, transcriptId: row.transcriptRowIdentity)
            for transcriptId in listStore.transcriptRowIds(forAggregateId: aggregateId) {
                add(aggregateId: aggregateId, transcriptId: transcriptId)
            }
        }
        for name in DiskStore.listNames(prefix: "product-history-") {
            let aggregateId = String(name.dropFirst("product-history-".count))
            guard !coordinatorAggregateIds.contains(aggregateId),
                  let history = cachedProductHistory(productConversationId: aggregateId),
                  history.snapshot.ordinary_lifecycle != nil
            else { continue }
            for segment in history.snapshot.segments {
                add(aggregateId: aggregateId, transcriptId: segment.transcript_row_id)
            }
        }
        let ownedTranscriptIds = Set(sessions.keys)
            .union(drainSessions.keys)
            .union(DiskStore.listNames(prefix: "conv-").map {
                String($0.dropFirst("conv-".count))
            })
        for transcriptId in ownedTranscriptIds {
            let cached = ConversationSession.cachedConversation(conversationId: transcriptId)
            guard transcriptId != rememberedCoordinatorTranscriptId,
                  cached?.isCoordinator != true
            else { continue }
            let aggregateId = listStore.serverAggregateId(forTranscriptRowId: transcriptId)
                ?? cached?.serverIdentity
            if let aggregateId, !coordinatorAggregateIds.contains(aggregateId) {
                add(aggregateId: aggregateId, transcriptId: transcriptId)
            }
        }
        return owned
    }

    /// Rows that the applied list, or a known server relation, places in a
    /// conversation the list still has (REQ-IOS-005).
    private func rowsInSurvivingAggregates(_ fresh: [Conversation]) -> Set<String> {
        let placed = ConversationListStore.rowsPlaced(by: fresh)
        var rows = Set(placed.keys)
        for aggregateId in Set(placed.values) {
            rows.formUnion(listStore.transcriptRowIds(forAggregateId: aggregateId))
            rows.formUnion(
                cachedProductHistory(productConversationId: aggregateId)?
                    .snapshot.segments.map(\.transcript_row_id) ?? [])
        }
        return rows
    }

    nonisolated static func removedAggregateIds(
        authoritative: [Conversation],
        locallyOwned: Set<String>,
        preserving preservedIds: Set<String> = []
    ) -> Set<String> {
        let authoritativeIds = Set(authoritative.lazy.map(\.aggregateIdentity))
        return locallyOwned.subtracting(authoritativeIds).subtracting(preservedIds)
    }

    private func cancelAggregateReconciliation() {
        aggregateReconciliationId = nil
    }

    private func applyAggregateListForReconciliation(
        _ fresh: [Conversation],
        annotations page: PhoenixAPI.ConversationListPage? = nil,
        startedAt token: ConversationListStore.ExternalRefreshToken,
        startedGeneration: Int,
        reconciliationId: UUID
    ) async -> Bool {
        guard !Task.isCancelled,
              aggregateReconciliationId == reconciliationId,
              apiGeneration == startedGeneration,
              connectivity.isOnline,
              isForeground
        else { return false }
        guard let api else { return false }
        let provisioningShells = await listStore.confirmedMissingProvisioningShellRows(
            api: api,
            fresh: fresh)
        guard !Task.isCancelled,
              aggregateReconciliationId == reconciliationId,
              apiGeneration == startedGeneration,
              connectivity.isOnline,
              isForeground
        else { return false }
        return listStore.applyExternal(
            fresh,
            preserving: provisioningShells,
            annotations: page,
            startedAt: token)
    }

    private func seedForegroundAttention() {
        attentionEvidenceGeneration &+= 1
        attention.seedOrdinary(
            with: listStore.conversations,
            preservingAggregateIds: rememberedCoordinatorAggregateIds())
    }

    private func reconcileList(
        _ page: PhoenixAPI.ConversationListPage,
        reconciliationId: UUID,
        resumingDelivery: Bool
    ) async -> Bool {
        guard let api, connectivity.isOnline, isForeground else { return false }
        let startedGeneration = apiGeneration
        let fresh = page.conversations
        // Between a connection's lists, only a row that leaves the list can have
        // local data to remove; reading what is kept on disk waits for one.
        let freshIds = Set(fresh.map(\.aggregateIdentity))
        let leavesList = listStore.conversations.contains { row in
            row.serverIdentity.map { !freshIds.contains($0) } ?? false
        }
        let locallyOwned = resumingDelivery || leavesList ? locallyOwnedOrdinaryAggregates() : [:]
        guard await applyAggregateListForReconciliation(
            fresh,
            annotations: page,
            startedAt: listStore.externalRefreshToken(),
            startedGeneration: startedGeneration,
            reconciliationId: reconciliationId)
        else { return false }

        let removed = Self.removedAggregateIds(
            authoritative: fresh,
            locallyOwned: Set(locallyOwned.keys),
            preserving: Set(listStore.conversations.compactMap { row in
                ConversationState.parse(row.state).isProvisioningCreationShell
                    ? row.aggregateIdentity : nil
            }))
        let surviving = removed.isEmpty ? [] : rowsInSurvivingAggregates(fresh)
        for aggregateId in removed.sorted() where !surviving.contains(aggregateId) {
            // A list from the stream can be older than one read over HTTP since; only
            // the server's own answer that it has no such conversation removes it.
            do {
                _ = try await api.getProductConversation(reference: aggregateId, messageLimit: 1)
                continue
            } catch let error as APIError where error.isNotFound {
            } catch {
                return false
            }
            guard apiGeneration == startedGeneration, !Task.isCancelled else { return false }
            guard await removeProductHistoryLocally(
                productConversationId: aggregateId,
                transcriptIds: locallyOwned[aggregateId] ?? [],
                protectedTranscriptIds: surviving,
                startedGeneration: startedGeneration)
            else { return false }
        }
        guard !Task.isCancelled,
              apiGeneration == startedGeneration,
              connectivity.isOnline,
              isForeground
        else { return false }
        await rehydratePendingProductCloseConfirmation(api: api)
        guard !Task.isCancelled,
              aggregateReconciliationId == reconciliationId,
              apiGeneration == startedGeneration
        else { return false }
        seedForegroundAttention()
        guard resumingDelivery else { return true }
        for session in sessions.values { session.resyncAfterForeground() }
        for session in drainSessions.values { session.resyncAfterForeground() }
        drainPersistedOutboxes()
        return true
    }

    func integrateBackgroundConversationUpdate(existing: Conversation, update: Conversation) -> Conversation {
        if existing.product_conversation_id != nil {
            return existing.projecting(update)
        }
        return update
    }

    /// Deliver queued messages for conversations the user hasn't reopened.
    /// After a cold restart `sessions` is empty, so without this sweep an
    /// outbox persisted under `outbox-<id>.json` would sit on disk until
    /// its conversation was opened manually — breaking the restart-survival
    /// half of the offline queue. Sessions created here don't start an SSE
    /// stream; they exist to drain (their outbox reconciles on next open).
    private func drainPersistedOutboxes() {
        guard let api else { return }
        var rows: [String] = []
        for name in DiskStore.names(withPrefix: "outbox-") {
            let conversationId = String(name.dropFirst("outbox-".count))
            guard let entries = DiskStore.loadVersioned(
                [OutboxEntry].self, name: name, version: Outbox.schemaVersion),
                  entries.contains(where: { $0.status == .pending && !$0.acceptedByServer })
            else { continue }
            rows.append(conversationId)
        }
        // A send whose handoff a relaunch interrupted is finished, or its words
        // returned to the draft, whatever the outbox holds.
        for name in DiskStore.names(withPrefix: "draft-") {
            let conversationId = String(name.dropFirst("draft-".count))
            switch ComposerDraft.load(name: name) {
            case .missing:
                continue
            case .value(let draft):
                if draft.submission != nil { rows.append(conversationId) }
            case .incompatible, .unreadable:
                // Its marked entries wait, and the rest go out.
                rows.append(conversationId)
            }
        }
        for conversationId in Set(rows) {
            guard !conversationId.isEmpty, sessions[conversationId] == nil else {
                // Open sessions already drain via their own triggers.
                continue
            }
            let drainSession: ConversationSession
            if let existing = drainSessions[conversationId] {
                drainSession = existing
            } else {
                drainSession = ConversationSession(
                    conversationId: conversationId, api: api, connectivity: connectivity)
                drainSessions[conversationId] = drainSession
                for aggregateId in closeAdmissionFencedProductConversationIds where sessionBelongsToAggregate(
                    drainSession,
                    transcriptId: conversationId,
                    productConversationId: aggregateId)
                {
                    drainSession.setCloseAdmissionFenced(true)
                }
            }
            drainSession.drainOutbox()
        }
    }

    func backgrounded() {
        isForeground = false
        cancelAggregateReconciliation()
        aggregateEventTask?.cancel()
        aggregateEventTask = nil
        aggregateEventTaskId = nil
        // Streams die in the background anyway; stop them cleanly and
        // persist snapshots. Outboxes are already disk-backed.
        for session in sessions.values { session.pauseForBackground() }
        Task { await ComposerDraft.savePending() }
        if backgroundNudgesEnabled {
            BackgroundRefresh.scheduleNext()
        }
    }

    /// Sign-out also clears all cached data: conversations, the last-used
    /// working directory, and the pinned certificate are per-server state
    /// and must not leak across a server/account switch.
    func signOut() async {
        nudgePreferenceGeneration &+= 1
        backgroundNudgesEnabled = false
        nudgeAuthorizationHint = nil
        UserDefaults.standard.removeObject(forKey: Self.nudgesEnabledKey)
        BackgroundRefresh.cancelPending()
        await clearCache()
        pendingOpenConversationId = nil
        let notificationCenter = UNUserNotificationCenter.current()
        notificationCenter.removeAllDeliveredNotifications()
        notificationCenter.removeAllPendingNotificationRequests()
        UserDefaults.standard.removeObject(forKey: Self.lastCwdKey)
        UserDefaults.standard.removeObject(forKey: Self.coordinatorIdKey)
        coordinatorConversationId = nil
        CertPinStore.forget()
        password = ""
        UserDefaults.standard.removeObject(forKey: ComposerDictation.preferenceKey)
        Keychain.deletePassword(account: Self.passwordAccount)
        serverURLString = ""
    }

    func clearCache() async {
        apiGeneration += 1
        cancelAggregateReconciliation()
        aggregateEventTask?.cancel()
        aggregateEventTask = nil
        aggregateEventTaskId = nil
        let ownedSessions = Array(sessions.values) + Array(drainSessions.values)
        for session in ownedSessions { session.stop() }
        for session in ownedSessions { await session.clearCachedSnapshotAndWait() }
        for session in ownedSessions { await session.outbox.clearAndWait() }
        sessions.removeAll()
        drainSessions.removeAll()
        pendingProductCloseConfirmation = nil
        pendingProductCloseResolution.reset()
        closeActionGenerations.reset()
        productHistoryGenerations.reset()
        confirmationRehydrationGenerations.reset()
        closingProductConversationIds.removeAll()
        closeAdmissionFencedProductConversationIds.removeAll()
        closeAdmissionFencedTranscriptIds.removeAll()
        closeConfirmationReconciliationProductConversationIds.removeAll()
        // Before the files go: a draft opened earlier must not write them back.
        draftLookupTask?.cancel()
        draftLookupTask = nil
        ComposerDraft.retireAll()
        await DiskStore.removeAllAndWait()
        listStore.reset()
        MarkdownExpansion.shared.removeAll()
        deletedProductHistoryIds.removeAll()
        attention.reset()
        UserDefaults.standard.removeObject(forKey: Self.coordinatorIdKey)
        coordinatorConversationId = nil
    }

    #if DEBUG
    static func resetPersistentStateForUITesting() {
        if let bundleIdentifier = Bundle.main.bundleIdentifier {
            UserDefaults.standard.removePersistentDomain(forName: bundleIdentifier)
        }
        UserDefaults.standard.removeObject(forKey: ComposerDictation.preferenceKey)
        Keychain.deletePassword(account: Self.passwordAccount)
        DiskStore.removeAll()
        let center = UNUserNotificationCenter.current()
        center.removeAllDeliveredNotifications()
        center.removeAllPendingNotificationRequests()
    }
    #endif
}

/// Routes notification taps into the app (deep link to the conversation)
/// and suppresses banners while the app is foregrounded — the user is
/// already looking at live state.
final class NotificationRouter: NSObject, UNUserNotificationCenterDelegate {
    weak var model: AppModel?

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let conversationId =
            response.notification.request.content.userInfo["conversationId"] as? String
        Task { @MainActor [weak model] in
            if let conversationId {
                model?.pendingOpenConversationId = conversationId
            }
            completionHandler()
        }
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([])
    }
}

/// A route whose conversation continued, and the route of its continuation.
struct ContinuationFollow: Equatable {
    let from: ConversationRoute
    let to: ConversationRoute
}
