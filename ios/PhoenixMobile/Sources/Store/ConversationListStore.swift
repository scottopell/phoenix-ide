import Foundation
import Observation

/// Read-through cache of the conversation list. The cached copy renders
/// instantly (including with no connectivity); a refresh replaces it when
/// the server answers.
@MainActor
@Observable
final class ConversationListStore {
    private(set) var conversations: [Conversation] = []
    private(set) var lastRefreshed: Date?
    var isRefreshing: Bool { refreshToken != nil }
    private(set) var lastError: String?
    /// Read state per aggregate identity, from the last successful refresh
    /// plus local optimistic changes. Not persisted: offline rows show no
    /// unread indicator rather than a stale one.
    private(set) var readStates: [String: ProductConversationReadState] = [:]
    /// Cached PR per aggregate identity from the last successful refresh.
    /// Not persisted, like `readStates`.
    private(set) var cachedPrs: [String: ProductConversationPr] = [:]
    private(set) var coordinatorReadState: CoordinatorListEntry?

    private static let cacheName = "conversations"
    private static let schemaVersion = 2

    private struct CacheV1: Codable {
        var conversations: [Conversation]
        var lastRefreshed: Date
    }

    private struct Cache: Codable {
        var conversations: [Conversation]
        var transcriptToAggregate: [String: String]
        var aggregateToCachedTranscript: [String: String]
        var lastRefreshed: Date
    }

    private struct SnapshotMetadata: Decodable {
        var conversation: Conversation?
    }

    private(set) var transcriptToAggregate: [String: String] = [:]
    private(set) var aggregateToCachedTranscript: [String: String] = [:]

    /// Reset invalidates an in-flight refresh. Row-level changes are folded
    /// into its result so the refresh can still update unrelated rows.
    private var generation = 0
    private var refreshToken: UUID?
    /// Changes on every list mutation, including non-destructive upserts.
    /// Background fetches use this separately from foreground refresh merging.
    private var externalMutationGeneration = 0
    /// Updates of rows that were there already, by aggregate: an open conversation sends
    /// them at any time, also while a list is read. They do not make that list stale.
    private var liveUpdateGeneration = 0
    private var liveUpdatedAt: [String: Int] = [:]
    /// Server-pushed rows received after the current full refresh began,
    /// keyed by ProductConversation aggregate identity.
    private var upsertsDuringRefresh: [String: Conversation] = [:]
    /// Aggregate identities removed or archived after the current full refresh began.
    private var exclusionsDuringRefresh: Set<String> = []
    /// Read-state changes applied after the current full refresh began,
    /// keyed by aggregate identity; they win over the refresh's older values.
    private var readStatesDuringRefresh: [String: ProductConversationReadState] = [:]
    /// Bumped by every local read-state change; an external page fetched
    /// before a change keeps that aggregate's local value.
    private var readStateGeneration = 0
    private var readStateChangedAt: [String: Int] = [:]

    init() {
        if let cache = DiskStore.loadVersioned(
            Cache.self, name: Self.cacheName, version: Self.schemaVersion)
        {
            conversations = Self.sortedByUpdatedAt(Self.merging(cache.conversations, preserving: [:]))
            lastRefreshed = cache.lastRefreshed
            rebuildIndexes(from: cache)
            return
        }
        if let legacy = DiskStore.loadVersioned(
            CacheV1.self, name: Self.cacheName, version: 1)
        {
            conversations = Self.sortedByUpdatedAt(Self.merging(legacy.conversations, preserving: [:]))
            lastRefreshed = legacy.lastRefreshed
            rebuildIndexesFromConversations()
            hydrateIndexesFromSnapshots()
            persistCache()
        }
    }

    func refresh(api: PhoenixAPI) async {
        guard refreshToken == nil else { return }
        externalMutationGeneration += 1
        let token = UUID()
        refreshToken = token
        defer {
            if refreshToken == token {
                refreshToken = nil
                upsertsDuringRefresh.removeAll()
                exclusionsDuringRefresh.removeAll()
                readStatesDuringRefresh.removeAll()
            }
        }
        let startedGeneration = generation
        do {
            let page = try await api.listConversationPage()
            let fresh = page.conversations
            guard generation == startedGeneration else { return }
            externalMutationGeneration += 1
            let missingProvisioningShells = await confirmedMissingProvisioningShells(
                api: api,
                fresh: fresh + Array(upsertsDuringRefresh.values))
            guard generation == startedGeneration,
                  !Task.isCancelled,
                  refreshToken == token
            else { return }
            apply(Self.merging(
                fresh,
                preserving: missingProvisioningShells.merging(upsertsDuringRefresh) { _, upsert in upsert },
                excluding: exclusionsDuringRefresh))
            adoptAnnotations(from: page)
            for (aggregateId, state) in readStatesDuringRefresh {
                setReadState(state, forAggregateId: aggregateId)
            }
            lastError = nil
        } catch {
            guard generation == startedGeneration else { return }
            lastError = (error as? APIError)?.errorDescription ?? error.localizedDescription
        }
    }

    private func provisioningShells() -> [String: Conversation] {
        Dictionary(uniqueKeysWithValues: conversations.compactMap { conversation in
            guard ConversationState.parse(conversation.state).isProvisioningCreationShell else {
                return nil
            }
            return (conversation.aggregateIdentity, conversation)
        })
    }

    func confirmedMissingProvisioningShellRows(
        api: PhoenixAPI,
        fresh: [Conversation]
    ) async -> [Conversation] {
        Array(await confirmedMissingProvisioningShells(api: api, fresh: fresh).values)
    }

    private func confirmedMissingProvisioningShells(
        api: PhoenixAPI,
        fresh: [Conversation]
    ) async -> [String: Conversation] {
        let candidates = Self.preservingMissing(provisioningShells(), in: fresh)
        var confirmed: [String: Conversation] = [:]
        for (aggregateId, conversation) in candidates {
            do {
                _ = try await api.getProductConversation(reference: aggregateId)
                confirmed[aggregateId] = conversation
            } catch APIError.http(status: 404, body: _) {
                continue
            } catch {
                confirmed[aggregateId] = conversation
            }
        }
        return confirmed
    }

    nonisolated static func preservingMissing(
        _ preserved: [String: Conversation],
        in fresh: [Conversation]
    ) -> [String: Conversation] {
        let freshAggregates = Set(fresh.map(\.aggregateIdentity))
        let placed = rowsPlaced(by: fresh)
        return preserved.filter { aggregateIdentity, conversation in
            !freshAggregates.contains(aggregateIdentity)
                && (conversation.serverIdentity != nil || placed[conversation.id] == nil)
                && ConversationState.parse(conversation.state).isProvisioningCreationShell
        }
    }

    nonisolated static func merging(
        _ fresh: [Conversation],
        preserving upserts: [String: Conversation],
        excluding exclusions: Set<String> = []
    ) -> [Conversation] {
        var byId = Dictionary(uniqueKeysWithValues: fresh
            .filter { !exclusions.contains($0.aggregateIdentity) }
            .map { ($0.aggregateIdentity, $0) })
        let placed = rowsPlaced(by: fresh)
        for (id, conversation) in upserts where !exclusions.contains(id) {
            if conversation.serverIdentity == nil, let identity = placed[conversation.id] {
                // The list names this row's conversation, so a stand-in must
                // not add it a second time.
                guard identity == id else { continue }
                byId[id] = conversation.adopting(identity, source: byId[id]?.identity_source)
            } else {
                byId[id] = conversation
            }
        }
        return byId.values.map(Self.terminalizingHistory)
    }

    /// Rows a list names, with the ProductConversation it places them in.
    nonisolated static func rowsPlaced(by fresh: [Conversation]) -> [String: String] {
        var placed: [String: String] = [:]
        for conversation in fresh {
            guard let identity = conversation.serverIdentity else { continue }
            placed[conversation.id] = identity
            if let root = conversation.chain_root_id { placed[root] = identity }
        }
        return placed
    }

    /// The ProductConversation a server response placed this row in.
    func serverAggregateId(forTranscriptRowId transcriptRowId: String) -> String? {
        guard let aggregateId = transcriptToAggregate[transcriptRowId] else { return nil }
        return conversations.first { $0.aggregateIdentity == aggregateId }?.serverIdentity
    }

    private func rebuildIndexes(from cache: Cache) {
        rebuildIndexesFromConversations()
        for (transcriptId, aggregateId) in cache.transcriptToAggregate where aggregateExists(aggregateId) {
            transcriptToAggregate[transcriptId] = aggregateId
        }
        for (aggregateId, transcriptId) in cache.aggregateToCachedTranscript where aggregateExists(aggregateId) {
            aggregateToCachedTranscript[aggregateId] = transcriptId
        }
    }

    private func rebuildIndexesFromConversations() {
        transcriptToAggregate.removeAll(keepingCapacity: true)
        aggregateToCachedTranscript.removeAll(keepingCapacity: true)
        for conversation in conversations {
            if conversation.identity_source != nil, let root = conversation.chain_root_id {
                transcriptToAggregate[root] = conversation.aggregateIdentity
            }
        }
        for conversation in conversations {
            transcriptToAggregate[conversation.transcriptRowIdentity] = conversation.aggregateIdentity
            aggregateToCachedTranscript[conversation.aggregateIdentity] = conversation.transcriptRowIdentity
        }
    }

    private func aggregateExists(_ aggregateId: String) -> Bool {
        conversations.contains { $0.aggregateIdentity == aggregateId }
    }

    private func hydrateIndexesFromSnapshots() {
        for name in DiskStore.listNames(prefix: "conv-") {

            guard let snapshot = DiskStore.loadVersioned(
                SnapshotMetadata.self,
                name: name,
                version: 1),
                let conversation = snapshot.conversation,
                let aggregateId = conversation.product_conversation_id,
                aggregateExists(aggregateId)
            else { continue }
            transcriptToAggregate[conversation.transcriptRowIdentity] = aggregateId
            if ConversationSession.hasCachedSnapshot(conversationId: conversation.transcriptRowIdentity) {
                aggregateToCachedTranscript[aggregateId] = conversation.transcriptRowIdentity
            }
        }
    }

    private func mergeCanonicalMetadata(into fresh: [Conversation]) -> [Conversation] {
        let existingByAggregate = Dictionary(uniqueKeysWithValues: conversations.map {
            ($0.aggregateIdentity, $0)
        })
        return fresh.map { incoming in
            guard let existing = existingByAggregate[incoming.aggregateIdentity] else {
                return Self.terminalizingHistory(incoming)
            }
            return Self.terminalizingHistory(Conversation(
                id: incoming.id,
                product_conversation_id: incoming.product_conversation_id,
                chain_root_id: incoming.chain_root_id,
                slug: incoming.slug,
                title: incoming.title,
                model: incoming.model,
                cwd: incoming.cwd,
                created_at: incoming.created_at,
                updated_at: incoming.updated_at,
                message_count: incoming.message_count,
                state: incoming.state,
                state_updated_at: incoming.state_updated_at,
                branch_name: incoming.branch_name,
                task_title: existing.task_title,
                archived: incoming.archived,
                product_close_action: incoming.product_close_action,
                project_name: incoming.project_name,
                conv_mode_label: incoming.conv_mode_label,
                presentation_mode: incoming.presentation_mode,
                requires_action: incoming.requires_action,
                transcript_generation: incoming.transcript_generation,
                runtime_role: incoming.runtime_role,
                identity_source: incoming.identity_source))
        }
    }

    nonisolated static func terminalizingHistory(_ conversation: Conversation) -> Conversation {
        guard conversation.archived == true else { return conversation }
        var history = conversation
        history.presentation_mode = "done"
        history.requires_action = false
        return history
    }

    private func apply(_ fresh: [Conversation]) {
        let priorAliases = transcriptToAggregate
        let priorCached = aggregateToCachedTranscript
        conversations = Self.sortedByUpdatedAt(mergeCanonicalMetadata(into: fresh))
        rebuildIndexesFromConversations()
        for (transcriptId, aggregateId) in priorAliases where aggregateExists(aggregateId) {
            transcriptToAggregate[transcriptId] = aggregateId
        }
        for (aggregateId, cachedTranscriptId) in priorCached where aggregateExists(aggregateId) {
            if ConversationSession.hasCachedSnapshot(conversationId: cachedTranscriptId) {
                aggregateToCachedTranscript[aggregateId] = cachedTranscriptId
            }
        }
        lastRefreshed = Date()
        persistCache()
    }

    /// Apply an externally fetched list (background attention check) so a
    /// cold open renders fresher data. Skipped while a foreground refresh
    /// is in flight; the generation guard semantics match refresh().
    /// The list stream ended an attempt without a list.
    func recordListFailure(_ error: Error) {
        lastError = (error as? APIError)?.errorDescription ?? error.localizedDescription
    }

    struct ExternalRefreshToken: Equatable {
        fileprivate let generation: Int
        fileprivate let readStateGeneration: Int
        fileprivate let liveUpdateGeneration: Int
    }

    func externalRefreshToken() -> ExternalRefreshToken {
        ExternalRefreshToken(
            generation: externalMutationGeneration,
            readStateGeneration: readStateGeneration,
            liveUpdateGeneration: liveUpdateGeneration)
    }

    func canApplyExternal(startedAt token: ExternalRefreshToken) -> Bool {
        !isRefreshing && token.generation == externalMutationGeneration
    }

    /// A list read before an applied one cannot replace it. `supersedingRefresh`:
    /// the list stream's, which a refresh under way does not hold back; that
    /// refresh's answer is dropped instead.
    @discardableResult
    func applyExternal(
        _ fresh: [Conversation],
        preserving localRows: [Conversation] = [],
        annotations page: PhoenixAPI.ConversationListPage? = nil,
        startedAt token: ExternalRefreshToken,
        supersedingRefresh: Bool = false
    ) -> Bool {
        guard supersedingRefresh
            ? token.generation == externalMutationGeneration
            : canApplyExternal(startedAt: token)
        else { return false }
        if supersedingRefresh, isRefreshing {
            generation += 1
            refreshToken = nil
            upsertsDuringRefresh.removeAll()
            exclusionsDuringRefresh.removeAll()
            readStatesDuringRefresh.removeAll()
        }
        externalMutationGeneration += 1
        var preservedByAggregate = Dictionary(uniqueKeysWithValues: localRows.map {
            ($0.aggregateIdentity, $0)
        })
        for row in conversations
            where liveUpdatedAt[row.aggregateIdentity, default: 0] > token.liveUpdateGeneration
        {
            if row.serverIdentity == nil,
               !fresh.contains(where: { $0.aggregateIdentity == row.aggregateIdentity })
            {
                // Nothing a list could lack.
                preservedByAggregate[row.aggregateIdentity] = row
                continue
            }
            // Continued into another row, closed, or gone: read again.
            guard let listed = fresh.first(where: { $0.aggregateIdentity == row.aggregateIdentity }),
                  listed.id == row.id, (listed.archived ?? false) == (row.archived ?? false)
            else { return false }
            preservedByAggregate[row.aggregateIdentity] = listed.projecting(row)
        }
        apply(Self.merging(fresh, preserving: preservedByAggregate))
        if let page {
            let localChanges = readStateChangedAt
                .filter { $0.value > token.readStateGeneration }
                .map { ($0.key, readState(forAggregateId: $0.key)) }
            adoptAnnotations(from: page)
            for (aggregateId, state) in localChanges {
                setReadState(state, forAggregateId: aggregateId)
            }
        }
        lastError = nil
        return true
    }

    /// Server-derived per-row state (read state, cached PR) that travels with
    /// a list page but is not part of the persisted `Conversation` cache.
    private func adoptAnnotations(from page: PhoenixAPI.ConversationListPage) {
        readStates = page.readStates
        cachedPrs = page.cachedPrs
        coordinatorReadState = page.coordinator
    }

    /// Merge a single updated conversation (e.g. after creation or an SSE
    /// update in an open session) without waiting for a full refresh.
    func upsert(_ conversation: Conversation) {
        var conversation = Self.terminalizingHistory(conversation)
        if conversation.serverIdentity == nil,
           let identity = serverAggregateId(forTranscriptRowId: conversation.id)
        {
            let existing = conversations.first { $0.aggregateIdentity == identity }
            // An earlier row of a continued conversation; the list's row is newer.
            if let existing, existing.chain_root_id == conversation.id { return }
            conversation = conversation.adopting(identity, source: existing?.identity_source)
        }
        if lastRefreshed == nil { lastRefreshed = Date() }
        let aggregateIdentity = conversation.aggregateIdentity
        // No list has Ember's row, so none can be made stale by it.
        if conversation.isCoordinator || conversations.contains(where: {
            $0.aggregateIdentity == aggregateIdentity && $0.id == conversation.id
                && ($0.archived ?? false) == (conversation.archived ?? false)
        }) {
            liveUpdateGeneration += 1
            liveUpdatedAt[aggregateIdentity] = liveUpdateGeneration
        } else {
            externalMutationGeneration += 1
        }
        if isRefreshing {
            exclusionsDuringRefresh.remove(aggregateIdentity)
            upsertsDuringRefresh[aggregateIdentity] = conversation
        }
        transcriptToAggregate[conversation.transcriptRowIdentity] = aggregateIdentity
        if ConversationSession.hasCachedSnapshot(conversationId: conversation.transcriptRowIdentity)
            || aggregateToCachedTranscript[aggregateIdentity] == nil
        {
            aggregateToCachedTranscript[aggregateIdentity] = conversation.transcriptRowIdentity
        }
        if let idx = conversations.firstIndex(where: { $0.aggregateIdentity == aggregateIdentity }) {
            conversations[idx] = conversation
        } else {
            conversations.insert(conversation, at: 0)
        }
        conversations = Self.sortedByUpdatedAt(conversations)
        persistCache()
    }

    nonisolated static func sortedByUpdatedAt(_ conversations: [Conversation]) -> [Conversation] {
        conversations
            .map { (conversation: $0, updatedAt: $0.updatedAtDate ?? .distantPast) }
            .sorted { $0.updatedAt > $1.updatedAt }
            .map(\.conversation)
    }

    func projectHistory(aggregateId: String) {
        guard let index = conversations.firstIndex(where: { $0.aggregateIdentity == aggregateId }) else {
            return
        }
        let existing = conversations[index]
        upsert(Conversation(
            id: existing.id,
            product_conversation_id: existing.product_conversation_id,
            chain_root_id: existing.chain_root_id,
            slug: existing.slug,
            title: existing.title,
            model: existing.model,
            cwd: existing.cwd,
            created_at: existing.created_at,
            updated_at: existing.updated_at,
            message_count: existing.message_count,
            state: existing.state,
            state_updated_at: existing.state_updated_at,
            branch_name: existing.branch_name,
            task_title: existing.task_title,
            archived: true,
            product_close_action: nil,
            project_name: existing.project_name,
            conv_mode_label: existing.conv_mode_label,
            presentation_mode: "done",
            requires_action: false,
            transcript_generation: existing.transcript_generation,
            runtime_role: existing.runtime_role,
            identity_source: existing.identity_source))
    }

    func remove(aggregateId: String) {
        externalMutationGeneration += 1
        upsertsDuringRefresh[aggregateId] = nil
        if isRefreshing {
            exclusionsDuringRefresh.insert(aggregateId)
        }
        conversations.removeAll { $0.aggregateIdentity == aggregateId }
        transcriptToAggregate = transcriptToAggregate.filter { $0.value != aggregateId }
        aggregateToCachedTranscript[aggregateId] = nil
        persistCache()
    }

    func aggregateId(forTranscriptRowId transcriptRowId: String) -> String? {
        transcriptToAggregate[transcriptRowId]
    }

    func transcriptRowIds(forAggregateId aggregateId: String) -> [String] {
        transcriptToAggregate.compactMap { transcriptId, mappedAggregateId in
            mappedAggregateId == aggregateId ? transcriptId : nil
        }
    }

    func cachedTranscriptRowId(forAggregateId aggregateId: String) -> String? {
        aggregateToCachedTranscript[aggregateId]
    }

    func cachedNavigationTranscriptRowId(forAggregateId aggregateId: String, latestTranscriptRowId: String) -> String {
        if ConversationSession.hasCachedSnapshot(conversationId: latestTranscriptRowId) {
            return latestTranscriptRowId
        }
        if let cached = aggregateToCachedTranscript[aggregateId],
           ConversationSession.hasCachedSnapshot(conversationId: cached)
        {
            return cached
        }
        for (transcriptId, mappedAggregateId) in transcriptToAggregate where mappedAggregateId == aggregateId {
            if ConversationSession.hasCachedSnapshot(conversationId: transcriptId) {
                return transcriptId
            }
        }
        return latestTranscriptRowId
    }

    func removeByTranscriptRowId(_ transcriptRowId: String) {
        guard let aggregateId = aggregateId(forTranscriptRowId: transcriptRowId) else {
            return
        }
        remove(aggregateId: aggregateId)
    }

    func reset() {
        generation += 1
        refreshToken = nil
        externalMutationGeneration += 1
        liveUpdatedAt.removeAll()
        upsertsDuringRefresh.removeAll()
        exclusionsDuringRefresh.removeAll()
        readStatesDuringRefresh.removeAll()
        conversations = []
        transcriptToAggregate = [:]
        aggregateToCachedTranscript = [:]
        lastRefreshed = nil
        lastError = nil
        readStates = [:]
        cachedPrs = [:]
        coordinatorReadState = nil
        readStateChangedAt = [:]
    }

    func cachedPr(forAggregateId aggregateId: String) -> ProductConversationPr? {
        cachedPrs[aggregateId]
    }

    func readState(forAggregateId aggregateId: String) -> ProductConversationReadState {
        if coordinatorReadState?.product_conversation_id == aggregateId {
            return coordinatorReadState?.read_state ?? .read
        }
        return readStates[aggregateId] ?? .read
    }

    func setReadState(_ state: ProductConversationReadState, forAggregateId aggregateId: String) {
        if isRefreshing { readStatesDuringRefresh[aggregateId] = state }
        readStateGeneration += 1
        readStateChangedAt[aggregateId] = readStateGeneration
        if coordinatorReadState?.product_conversation_id == aggregateId {
            coordinatorReadState?.read_state = state
        } else {
            readStates[aggregateId] = state
        }
    }

    private func persistCache() {
        guard let lastRefreshed else { return }
        DiskStore.saveVersioned(
            Cache(
                conversations: conversations,
                transcriptToAggregate: transcriptToAggregate,
                aggregateToCachedTranscript: aggregateToCachedTranscript,
                lastRefreshed: lastRefreshed),
            name: Self.cacheName,
            version: Self.schemaVersion)
    }
}

extension Conversation {
    /// This row of a list, with what its open conversation says about itself. Which
    /// conversation it is, its title, and whether it is closed or can be, are the list's.
    func projecting(_ liveUpdate: Conversation) -> Conversation {
        Conversation(
            id: self.id == liveUpdate.id ? liveUpdate.id : self.id,
            product_conversation_id: self.product_conversation_id,
            chain_root_id: self.chain_root_id,
            slug: self.slug,
            title: self.title,
            model: liveUpdate.model,
            cwd: liveUpdate.cwd,
            created_at: liveUpdate.created_at,
            updated_at: liveUpdate.updated_at,
            message_count: liveUpdate.message_count,
            state: liveUpdate.state,
            state_updated_at: liveUpdate.state_updated_at,
            branch_name: liveUpdate.branch_name,
            task_title: self.task_title,
            archived: self.archived,
            product_close_action: self.product_close_action,
            project_name: liveUpdate.project_name,
            conv_mode_label: liveUpdate.conv_mode_label,
            presentation_mode: liveUpdate.presentation_mode,
            requires_action: liveUpdate.requires_action,
            transcript_generation: liveUpdate.transcript_generation,
            runtime_role: self.runtime_role ?? liveUpdate.runtime_role,
            identity_source: self.identity_source)
    }
}
