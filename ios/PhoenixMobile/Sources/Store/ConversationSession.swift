import Foundation
import Observation

/// Live model for one open conversation: cached snapshot + SSE reducer +
/// outbox. Owns the stream lifecycle (connect, reconnect with backoff,
/// resync via init snapshots) and drains the outbox whenever sending might
/// newly succeed (connectivity restored, stream reconnected, app foregrounded).
@MainActor
@Observable
final class ConversationSession {
    enum ConnectionState: Equatable {
        case idle
        case connecting
        case live
        /// Disconnected; next attempt at the associated time.
        case waitingToRetry(nextAttempt: Date)
        case offline
    }

    let conversationId: String
    let outbox: Outbox
    /// This row's composer draft (REQ-IOS-026), loaded when first needed.
    @ObservationIgnored private(set) lazy var draft = ComposerDraft.shared(rowId: conversationId)

    private(set) var conversation: Conversation?
    private(set) var messages: [Message] = []
    private(set) var agentWorking = false
    private(set) var presentationMode: String?
    var convState: JSONValue? { conversation?.state }
    var typedState: ConversationState { ConversationState.parse(conversation?.state) }
    private(set) var connection: ConnectionState = .idle {
        didSet { if connection != .live { hasStreamSnapshot = false } }
    }
    private var hasStreamSnapshot = false
    /// The transcript is the server's, not a cache that newer messages are missing from.
    var showsLatest: Bool { connection == .live && hasStreamSnapshot }
    /// Counts the stream snapshots received, so a token from an earlier one is refused.
    private var snapshotCount = 0
    /// The state shown is the server's current one and actions are accepted: what an
    /// action needs to be performed. Nil while a cached state awaits the snapshot.
    var current: CurrentState? {
        showsLatest && acceptsConversationActions ? CurrentState(snapshot: snapshotCount) : nil
    }
    var actionReadiness: ActionReadiness {
        !acceptsConversationActions ? .closed : showsLatest ? .ready : .confirming
    }

    #if DEBUG
    /// The stream's state, for a test's failure message: whether it connected, whether
    /// its snapshot came, and the last event it applied.
    var streamStateForTesting: String {
        "connection \(connection), snapshot \(hasStreamSnapshot ? "received" : "not received"), last sequence \(lastSequenceId)"
    }
    #endif
    /// In-flight LLM text accumulated from token events; cleared when the
    /// finalized message arrives or the turn ends.
    private(set) var streamingText = ""
    /// While a reply streams: the sequence of its first token. Messages after it, which
    /// do not end the reply, are drawn below it until it ends (REQ-IOS-028).
    private(set) var streamStartSequence: Int64?
    /// Live status of pending sub-agent runs, keyed by run id. Init replaces
    /// it, `sub_agent_activity` upserts, and the turn's end clears it.
    private(set) var subAgentActivity: [String: SubAgentActivity] = [:]
    private(set) var lastErrorToast: String?
    private(set) var isHardDeleted = false
    /// The server answered the last attempt that it has no such conversation. That is
    /// not a deletion: only its event, or a list without it, is.
    private(set) var isUnavailable = false
    private(set) var isArchiving = false
    var acceptsChatMessage: Bool {
        acceptsConversationActions && typedState.acceptsChatMessage
    }
    var acceptsConversationActions: Bool {
        !isHardDeleted && !isArchiving && conversation?.archived != true
    }
    /// tool_use_id -> the invoking block's tool name + input. Lets a tool
    /// result message (which carries only `tool_use_id`) find its native
    /// renderer. Rebuilt on message changes, not per render.
    private(set) var toolUseIndex: [String: ToolUseRef] = [:]
    /// How the transcript's structured questions were settled, rebuilt with the tool index.
    private(set) var questionSettlements = QuestionSettlements.none

    private var lastSequenceId: Int64 = 0
    private(set) var streamingRequestId: String?
    private var api: PhoenixAPI
    private let connectivity: ConnectivityMonitor
    private var connectivityToken: UUID?
    private var streamTask: Task<Void, Never>?
    private var drainTask: Task<Void, Never>?
    private var staleCheckTask: Task<Void, Never>?
    private var cancelNeedsAgentDoneFallback = false
    /// localIds with a POST in flight — prevents duplicate concurrent sends
    /// of one entry (resending a *different* entry is always safe).
    private var inFlight: Set<String> = []
    private var retryDelay: TimeInterval = 1
    /// How long an attempt may take until the first byte of its snapshot, which the
    /// server sends when it has read the transcript: until then a slow snapshot and a
    /// dead network look the same. The first attempt after a return, a move or a tap
    /// is short, since what it left may have been dead. Those after it use the grown
    /// deadline, which only a snapshot resets, so that a slow one is reached.
    static let firstOpenDeadline: TimeInterval = 20
    private var firstDeadline = ConversationSession.firstOpenDeadline
    private(set) var grownDeadline = ConversationSession.firstOpenDeadline * 2
    private var onConversationUpdate: ((Conversation) -> Void)?
    private var onHardDeleted: (String) -> Void
    private var viewIsActive = false
    private var isInBackground = false
    private var replayFromPendingAnchor = false
    private var streamBlockedUntilConfigurationChange = false
    private let snapshotWriter: VersionedDiskWriter
    private var latestSnapshotRevision = 0
    private var pendingAuthoritativeSyncedAt: Date?
    private var snapshotPersistenceEnabled = true
    private var snapshotNeedsOutboxReconciliation = false
    private var snapshotNeedsOutboxDrain = false
    /// Init's persisted-message anchor. Live messages above it may be eager
    /// assistant output, so snapshot persistence excludes them until resync.
    private var durableMessageSequenceCeiling: Int64 = 0

    private struct PendingMessagePatch {
        var content: JSONValue?
        var displayData: JSONValue?
        var durationMs: Double?
    }

    /// `message_updated` can precede its eager `message` during replay.
    /// Retain the newest fields until the identity-bearing message arrives.
    private var pendingMessagePatches: [String: PendingMessagePatch] = [:]

    private var snapshotName: String { "conv-\(conversationId)" }

    /// Bump when Snapshot's persisted shape changes incompatibly (DiskStore
    /// versioning rule). Additive-optional fields (syncedAt) need no bump.
    private static let snapshotSchemaVersion = 3

    private struct Snapshot: Codable, Sendable {
        var conversation: Conversation?
        var messages: [Message]
        var lastSequenceId: Int64
        /// Missing only in snapshots written before transcript generations
        /// were part of the iOS cache; nil forces replacement on next init.
        var transcriptGeneration: Int64?
        /// Missing in snapshots written before cache freshness was tracked.
        var syncedAt: Date?
    }

    private struct PriorSnapshotEnvelope: Decodable {
        var payload: Snapshot
    }

    private static func loadSnapshot(name: String) -> Snapshot? {
        DiskStore.loadVersioned(Snapshot.self, name: name, version: snapshotSchemaVersion) { version, data in
            guard version == 1 || version == 2 else { return nil }
            return try? JSONDecoder().decode(PriorSnapshotEnvelope.self, from: data).payload
        }
    }

    #if DEBUG
    /// UI tests: the cache as a session leaves it after a sync, without a server.
    static func seedForUITesting(conversation: Conversation, messages: [Message]) {
        DiskStore.saveVersioned(
            Snapshot(
                conversation: conversation, messages: messages,
                lastSequenceId: messages.last?.sequence_id ?? 0,
                transcriptGeneration: conversation.transcript_generation ?? 1, syncedAt: Date()),
            name: "conv-\(conversation.id)", version: snapshotSchemaVersion)
    }
    #endif

    static func hasCachedSnapshot(conversationId: String) -> Bool {
        guard let snapshot = loadSnapshot(name: "conv-\(conversationId)")
        else { return false }
        return snapshot.conversation != nil && snapshot.syncedAt != nil
    }

    static func cachedConversation(conversationId: String) -> Conversation? {
        guard let snapshot = loadSnapshot(name: "conv-\(conversationId)"),
              snapshot.syncedAt != nil
        else { return nil }
        return snapshot.conversation
    }

    private var transcriptGeneration: Int64?
    /// Whether the server has messages before the first one here, and their load's state.
    private(set) var olderMessages = OlderMessages.none
    /// Which loaded window an older-messages load belongs to: each snapshot starts another.
    private var olderWindow = 0
    /// The transcript here is known to reach the conversation's first message.
    private var olderExhausted = false
    private var deliveryAllowed = true
    private(set) var snapshotSyncedAt: Date?

    init(
        conversationId: String,
        api: PhoenixAPI,
        connectivity: ConnectivityMonitor,
        onConversationUpdate: ((Conversation) -> Void)? = nil,
        onHardDeleted: @escaping (String) -> Void = { _ in }
    ) {
        self.conversationId = conversationId
        self.api = api
        self.connectivity = connectivity
        self.onConversationUpdate = onConversationUpdate
        self.onHardDeleted = onHardDeleted
        self.outbox = Outbox(conversationId: conversationId)
        self.snapshotWriter = DiskStore.versionedWriter(
            name: "conv-\(conversationId)", version: Self.snapshotSchemaVersion)

        // Cached snapshot renders immediately; the stream refreshes it.
        if let snap = Self.loadSnapshot(name: snapshotName)
        {
            conversation = snap.conversation
            messages = snap.messages
            durableMessageSequenceCeiling = snap.messages.map(\.sequence_id).max() ?? 0
            lastSequenceId = snap.lastSequenceId
            transcriptGeneration = snap.transcriptGeneration
            snapshotSyncedAt = snap.syncedAt
            replayFromPendingAnchor = true
            presentationMode = snap.conversation?.presentation_mode
            // Busy flag follows the cached mode the same way live
            // state_change events derive it — a snapshot taken mid-turn
            // must not open looking idle.
            agentWorking = presentationMode == "working"
            rebuildToolUseIndex()
            // A prior crash can leave the authoritative snapshot durable but
            // the matching outbox row not yet pruned. Reconcile at load so the
            // same user message never renders twice while offline.
            reconcileOutbox()
        }
    }

    func start() {
        guard !isHardDeleted else { return }
        viewIsActive = true
        #if DEBUG
        if isFixtureWithoutServer { return }
        #endif
        if connectivityToken == nil {
            connectivityToken = connectivity.addPathObserver(
                onRestore: { [weak self] in self?.connectivityRestored() },
                onLoss: { [weak self] in self?.connectivityLost() })
        }
        resumeLiveTasks()
    }

    func replaceAPI(_ api: PhoenixAPI) {
        self.api = api
        streamBlockedUntilConfigurationChange = false
        isUnavailable = false
        if viewIsActive {
            streamTask?.cancel()
            streamTask = nil
            connection = .idle
            resumeLiveTasks()
        }
        drainOutbox()
    }

    func adoptOpenOwnership(
        onConversationUpdate: @escaping (Conversation) -> Void,
        onHardDeleted: @escaping (String) -> Void
    ) {
        self.onConversationUpdate = onConversationUpdate
        self.onHardDeleted = onHardDeleted
    }

    func stop() {
        viewIsActive = false
        pauseLiveTasks()
        drainTask?.cancel()
        drainTask = nil
        if let token = connectivityToken {
            connectivity.removePathObserver(token)
            connectivityToken = nil
        }
    }

    /// End the opened-view stream while retaining this session as the owner
    /// of its disk-backed outbox.
    func closeView() {
        viewIsActive = false
        openingReadTask?.cancel()
        pauseLiveTasks()
    }

    /// Background suspension preserves whether the view is open so a later
    /// foreground transition resumes only that conversation's live stream.
    func pauseForBackground() {
        isInBackground = true
        pauseLiveTasks()
        deliveryAllowed = false
        drainTask?.cancel()
        drainTask = nil
    }

    private func pauseLiveTasks() {
        streamTask?.cancel()
        streamTask = nil
        staleCheckTask?.cancel()
        staleCheckTask = nil
        connection = .idle
        persistSnapshot()
    }

    private func resumeLiveTasks() {
        guard viewIsActive, !isHardDeleted, !isInBackground,
              !streamBlockedUntilConfigurationChange
        else { return }
        if streamTask == nil {
            streamTask = Task { await streamLoop() }
        }
        if staleCheckTask == nil {
            staleCheckTask = Task { await staleCheckLoop() }
        }
    }

    func suspendDeliveryForReconciliation() {
        deliveryAllowed = false
        drainTask?.cancel()
        drainTask = nil
    }

    /// Reading does not wait for the list; delivery does (`resyncAfterForeground`).
    func resumeReading() {
        isInBackground = false
        resumeLiveTasks()
    }

    /// The list is known to be current: deliver, and read if nothing does yet.
    func resyncAfterForeground() {
        guard !isHardDeleted else { return }
        deliveryAllowed = true
        resumeReading()
        drainOutbox()
    }

    /// Ends an attempt or a wait between attempts, and tries at once.
    func reconnectNow() {
        guard connectivity.isOnline else { return }
        api.abandonConnections()
        restartReading()
    }

    #if DEBUG
    private var isFixtureWithoutServer = false

    /// A fixture's session: shown as live, and never connects.
    func showLiveWithoutServer() {
        isFixtureWithoutServer = true
        connection = .live
    }

    var isDeliveryAllowedForTesting: Bool { deliveryAllowed }
    var isDrainingForTesting: Bool { drainTask != nil }

    func setFirstOpenDeadlineForTesting(_ deadline: TimeInterval, grown: TimeInterval? = nil) {
        firstDeadline = deadline
        grownDeadline = grown ?? deadline * 2
    }
    #endif

    private func restartReading() {
        guard !streamBlockedUntilConfigurationChange else { return }
        streamTask?.cancel()
        streamTask = nil
        resumeLiveTasks()
    }

    /// Reading starts over at once; delivery waits for the app's list, which allows it
    /// again (`resyncAfterForeground`).
    private func connectivityRestored() {
        guard !isHardDeleted else { return }
        restartReading()
    }

    private func connectivityLost() {
        deliveryAllowed = false
        openingReadTask?.cancel()
        drainTask?.cancel()
        drainTask = nil
        streamTask?.cancel()
        streamTask = nil
        staleCheckTask?.cancel()
        staleCheckTask = nil
        connection = .offline
    }

    private func snapshotForPersistence(authoritative: Bool) -> Snapshot {
        let syncedAt: Date?
        if authoritative {
            let now = Date()
            pendingAuthoritativeSyncedAt = now
            syncedAt = now
        } else {
            syncedAt = pendingAuthoritativeSyncedAt ?? snapshotSyncedAt
        }
        return Snapshot(
            conversation: conversation,
            messages: Self.durableMessages(
                messages, through: durableMessageSequenceCeiling),
            lastSequenceId: lastSequenceId,
            transcriptGeneration: transcriptGeneration,
            syncedAt: syncedAt)
    }

    private func persistSnapshot(
        authoritative: Bool = false,
        reconcileOutboxOnSuccess: Bool = false,
        drainOutboxAfter: Bool = false
    ) {
        guard !isHardDeleted, snapshotPersistenceEnabled else { return }
        snapshotNeedsOutboxReconciliation =
            snapshotNeedsOutboxReconciliation || reconcileOutboxOnSuccess
        snapshotNeedsOutboxDrain = snapshotNeedsOutboxDrain || drainOutboxAfter
        let snapshot = snapshotForPersistence(authoritative: authoritative)
        let revision = snapshotWriter.reserveRevision()
        latestSnapshotRevision = revision
        Task { [weak self, snapshotWriter] in
            let didSave = await snapshotWriter.save(snapshot, revision: revision)
            self?.completeSnapshotPersistence(
                snapshot, revision: revision, didSave: didSave)
        }
    }

    @discardableResult
    private func completeSnapshotPersistence(
        _ snapshot: Snapshot, revision: Int, didSave: Bool
    ) -> Bool {
        guard latestSnapshotRevision == revision, snapshotPersistenceEnabled,
              !isHardDeleted
        else { return false }
        if didSave {
            snapshotSyncedAt = snapshot.syncedAt
            pendingAuthoritativeSyncedAt = nil
            if snapshotNeedsOutboxReconciliation {
                snapshotNeedsOutboxReconciliation = false
                reconcileOutbox()
            }
        }
        if snapshotNeedsOutboxDrain {
            snapshotNeedsOutboxDrain = false
            drainOutbox()
        }
        return didSave
    }

    @discardableResult
    func flushSnapshotPersistence() async -> Bool {
        guard !isHardDeleted, snapshotPersistenceEnabled else { return false }
        let snapshot = snapshotForPersistence(authoritative: false)
        let revision = snapshotWriter.reserveRevision()
        latestSnapshotRevision = revision
        let didSave = await snapshotWriter.save(snapshot, revision: revision)
        return completeSnapshotPersistence(snapshot, revision: revision, didSave: didSave)
    }

    func clearCachedSnapshotAndWait() async {
        snapshotPersistenceEnabled = false
        snapshotNeedsOutboxReconciliation = false
        snapshotNeedsOutboxDrain = false
        let revision = snapshotWriter.reserveRevision()
        latestSnapshotRevision = revision
        await snapshotWriter.remove(revision: revision)
    }

    // MARK: - Sending

    /// Starts a note on a passage of a finalized agent message (REQ-IOS-025). The dock
    /// keeps a note that holds text until it is added or discarded.
    /// False when nothing was started: not a finalized agent message, chat is not
    /// accepted, or the dock holds note text.
    @discardableResult
    func startNote(on selection: MarkdownSelection) -> Bool {
        guard let anchor = noteAnchor(selection) else { return false }
        guard draft.startNote(at: anchor) else {
            lastErrorToast = "Add the open note to your message, or discard it, before starting another."
            return false
        }
        return true
    }

    /// The dock follows a selection in a finalized agent message while its note is blank
    /// (REQ-IOS-025). Says nothing when it does not.
    @discardableResult
    func followSelection(_ selection: MarkdownSelection) -> Bool {
        guard let anchor = noteAnchor(selection) else { return false }
        return draft.followSelection(at: anchor)
    }

    private func noteAnchor(_ selection: MarkdownSelection) -> DraftTextAnchor? {
        guard acceptsChatMessage,
              let message = messages.first(where: { $0.message_id == selection.messageID }),
              message.message_type == "agent"
        else { return nil }
        return DraftTextAnchor(
            message_id: message.message_id, sequence_id: message.sequence_id,
            block_index: selection.start.block, utf16_start: selection.start.offset,
            end_block_index: selection.end.block, utf16_end: selection.end.offset, quotation: selection.text)
    }

    /// Opens the disclosures around an annotation's passage, so that a jump to it
    /// lands on text that is shown.
    func revealPassage(_ anchor: DraftTextAnchor) {
        guard let message = messages.first(where: { $0.message_id == anchor.message_id }) else { return }
        MarkdownExpansion.shared.open(
            around: UInt32(clamping: passagePieces(anchor)?.first?.block ?? anchor.block_index), messageID: message.message_id,
            in: MarkdownMessage.contents(AgentMessageView.texts(message.content)))
    }

    /// Where an annotation's passage is: drawn in the transcript, in a part of a table
    /// that the transcript does not draw at these metrics, or gone.
    func passagePlace(_ anchor: DraftTextAnchor, _ metrics: MarkdownMetrics) -> PassagePlace {
        guard let first = passagePieces(anchor)?.first,
              let message = messages.first(where: { $0.message_id == anchor.message_id })
        else { return .gone }
        let index = UInt32(clamping: first.block)
        let upTo = NSMaxRange(Self.jumpRange(anchor, first))
        for content in MarkdownMessage.contents(AgentMessageView.texts(message.content)) {
            for row in content.rows {
                guard case .table(let table) = row.kind,
                      table.rows.joined().contains(where: { $0.blockIndex == index })
                else { continue }
                return table.draws(blockIndex: index, upTo: upTo, metrics) ? .drawn : .notDrawn
            }
        }
        return .drawn
    }

    /// Whether an annotation's passage is still in the transcript: its agent message is
    /// here, and the text at its anchor is its quotation.
    func findsPassage(_ anchor: DraftTextAnchor) -> Bool { passagePieces(anchor) != nil }

    /// What an annotation's passage covers of each block; nil when it is not found.
    private func passagePieces(_ anchor: DraftTextAnchor) -> [MarkdownMessageText.Piece]? {
        agentText(anchor.message_id)?.pieces(from: anchor.start, to: anchor.end, quoting: anchor.quotation)
    }

    /// The text of an agent message that is here.
    private func agentText(_ messageID: String) -> MarkdownMessageText? {
        guard let message = messages.first(where: { $0.message_id == messageID }),
              message.message_type == "agent" else { return nil }
        return MarkdownMessageText(MarkdownMessage.contents(AgentMessageView.texts(message.content)))
    }

    /// What a jump to a passage brings into view: all of it within one block, and the
    /// beginning of one that runs on into others.
    private static func jumpRange(_ anchor: DraftTextAnchor, _ first: MarkdownMessageText.Piece) -> NSRange {
        guard anchor.end_block_index != anchor.block_index else { return first.range }
        let character = (first.text as NSString).rangeOfComposedCharacterSequence(at: 0)
        return NSRange(location: first.range.location, length: character.length)
    }

    /// The jump to an annotation's passage; nil when it is not found.
    func passageJump(_ anchor: DraftTextAnchor) -> MarkdownJump? {
        guard let first = passagePieces(anchor)?.first else { return nil }
        return MarkdownJump(
            messageID: anchor.message_id, blockIndex: first.block, range: Self.jumpRange(anchor, first))
    }

    /// The passages to draw as annotated: those of the draft's annotations and of its
    /// unresolved submission, block by block.
    var annotationMarks: [MarkdownAnnotationMark] {
        let annotations = draft.annotations + (draft.submission?.annotations ?? [])
        guard !annotations.isEmpty else { return [] }
        let noted = Set(annotations.map(\.anchor.message_id))
        let contents = messages.reduce(into: [String: JSONValue]()) { contents, message in
            if noted.contains(message.message_id), message.message_type == "agent" {
                contents[message.message_id] = message.content
            }
        }
        if let drawnMarks, drawnMarks.annotations == annotations, drawnMarks.contents == contents {
            return drawnMarks.marks
        }
        #if DEBUG
        marksMadeForTesting += 1
        #endif
        let texts = contents.mapValues { MarkdownMessageText(MarkdownMessage.contents(AgentMessageView.texts($0))) }
        let marks = annotations.flatMap { annotation in
            let anchor = annotation.anchor
            let pieces = texts[anchor.message_id]?
                .pieces(from: anchor.start, to: anchor.end, quoting: anchor.quotation) ?? []
            // Its number is drawn after text that can be seen.
            let end = pieces.lastIndex { !$0.text.allSatisfy(\.isWhitespace) }
            return pieces.enumerated().map { index, piece in
                MarkdownAnnotationMark(
                    messageID: anchor.message_id, blockIndex: piece.block, range: piece.range,
                    number: annotation.number, note: annotation.note, quotation: piece.text,
                    isEnd: index == end)
            }
        }
        drawnMarks = (annotations, contents, marks)
        return marks
    }

    /// The marks last made and what they were made from: a view asks for them at every
    /// token of a reply and every character typed, which change neither.
    @ObservationIgnored private var drawnMarks:
        (annotations: [DraftAnnotation], contents: [String: JSONValue], marks: [MarkdownAnnotationMark])?
    #if DEBUG
    @ObservationIgnored private(set) var marksMadeForTesting = 0
    #endif

    /// Hands the composer draft to the queue (ios_draft.allium): its contents
    /// become a recorded submission first, so a crash at any point leaves them
    /// either in the draft or in the queue, never in both or neither. False when
    /// the send was refused; the contents are then back in the draft.
    func sendDraft() async -> Bool {
        guard let localId = takeDraftForSend() else { return false }
        return await sendTaken(localId: localId)
    }

    /// The first half of a send, run when Send is tapped: checks the send can go and
    /// moves the draft into a submission at once, so the composer is empty before any
    /// wait. Nil when nothing was taken.
    func takeDraftForSend() -> String? {
        guard !isHardDeleted, ClientOperation.chat.policy == .outboxed, acceptsChatMessage else { return nil }
        let draft = self.draft
        guard draft.submission == nil else { return nil }
        guard !draft.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !draft.images.isEmpty
            || !draft.annotations.isEmpty
        else { return nil }
        guard outbox.isReadable else {
            lastErrorToast = "Queued messages here can't be read, so this can't be sent. Your draft is kept."
            return nil
        }
        // Returned images may have joined ones staged since: all are kept, and the
        // send waits until enough are removed.
        guard draft.images.count <= ImageProcessing.maxAttachments,
              ImageProcessing.encodedSize(of: draft.images) <= ImageProcessing.maxTotalEncodedBytes
        else {
            lastErrorToast = "Too many images to send at once. Remove some and try again."
            return nil
        }
        let localId = UUID().uuidString.lowercased()
        guard draft.takeSubmission(localId: localId) else { return nil }
        return localId
    }

    /// The rest of a send `takeDraftForSend` started: the submission is written, then
    /// queued. A failed write, or a row that no longer takes messages, returns the
    /// words to the draft.
    func sendTaken(localId: String) async -> Bool {
        let draft = self.draft
        // One handoff at a time per row: no delivery trigger moves this submission
        // while its send is recording it.
        let sent = await draft.handoff.run { [self] () -> Bool in
            guard draft.submission?.local_id == localId else { return false }
            guard await draft.recordTakenSubmission(localId: localId) == .recorded else {
                lastErrorToast = "Your draft could not be saved before sending. Free storage and try again."
                return false
            }
            guard acceptsChatMessage else {
                draft.returnSubmission()
                await draft.saveNow()
                return false
            }
            draft.markSubmission(.queued)
            await advanceSubmissionInTurn()
            return true
        }
        if sent { drainOutbox() }
        return sent
    }

    /// Moves the draft's submission on as far as it can go: into the queue,
    /// written; then out of the draft, written. A submission loaded from disk is
    /// first matched against the stored queue. Runs on every delivery trigger, in
    /// turn with sends and other triggers for the row.
    private func advanceSubmission() async {
        await draft.handoff.run { [self] in await advanceSubmissionInTurn() }
    }

    /// `advanceSubmission`, by one that already holds the row's handoff.
    private func advanceSubmissionInTurn() async {
        let draft = self.draft
        guard let submission = draft.submission else { return }
        if draft.submissionStage == .recovering {
            guard outbox.isReadable else { return }
            if outbox.persistedContainsVisible(submission.local_id) {
                draft.markSubmission(.clearing)
            } else if outbox.containsVisible(submission.local_id) {
                draft.markSubmission(.queued)
            } else {
                // Never became durable: delivery waits for the clear, so nothing
                // was posted. The words go back to the draft.
                draft.returnSubmission()
                await draft.saveNow()
                return
            }
        }
        // A submission still being recorded belongs to its send.
        if draft.submissionStage == .queued {
            let durable = await outbox.enqueueDurably(
                localId: submission.local_id,
                text: AnnotationFormat.message(text: submission.text, annotations: submission.annotations),
                images: submission.images,
                fromRecordedDraft: !draft.submissionIsMemoryOnly)
            guard durable else {
                lastErrorToast = "Message is not yet saved on this device. It will be retried."
                return
            }
            if draft.submissionIsMemoryOnly {
                _ = await draft.clearSubmission(localId: submission.local_id)
                return
            }
            draft.markSubmission(.clearing)
        }
        if draft.submissionStage == .clearing {
            _ = await draft.clearSubmission(localId: submission.local_id)
        }
    }

    func advanceSubmissionForTesting() async { await advanceSubmission() }

    /// Why a queue entry is not posted yet, or nil. An entry is withheld while the
    /// draft still holds the submission it came from, and an entry made from a
    /// recorded submission also while the draft cannot be read.
    func withheldReason(for entry: OutboxEntry) -> String? {
        Self.withheldReason(for: entry, draft: draft)
    }

    /// The same, from a row's draft alone: a row need not be open for it.
    static func withheldReason(for entry: OutboxEntry, draft: ComposerDraft) -> String? {
        if entry.localId == draft.submission?.local_id {
            return "Waiting to finish saving this send"
        }
        if entry.fromRecordedDraft == true, draft.durability == .standIn {
            return "Waiting: this conversation's draft can't be read"
        }
        return nil
    }

    func retryEntry(_ localId: String) {
        outbox.retry(localId)
        drainOutbox()
    }

    func dismissEntry(_ localId: String) async {
        await outbox.dismiss(localId)
    }

    /// A queued message can be withdrawn: the conversation takes actions and the server
    /// can be reached.
    var canWithdrawSteering: Bool { acceptsConversationActions && connectivity.isOnline }

    /// Entries whose withdrawal is under way.
    private(set) var withdrawing: Set<String> = []

    /// Takes a message queued for after the current turn out of the server's queue,
    /// then out of this queue. A failure leaves it queued and says why.
    func withdrawSteering(_ localId: String) async {
        guard !withdrawing.contains(localId),
              outbox.visibleEntries.contains(where: { $0.localId == localId && $0.status == .steeringQueued })
        else { return }
        withdrawing.insert(localId)
        defer { withdrawing.remove(localId) }
        do {
            try await api.withdrawSteeringMessage(conversationId: conversationId, messageId: localId)
            await outbox.dismiss(localId)
        } catch {
            lastErrorToast = (error as? APIError)?.errorDescription ?? error.localizedDescription
        }
    }

    func beginArchiving() -> Bool {
        guard !isArchiving, outbox.visibleEntries.isEmpty, draft.submission == nil else { return false }
        setCloseAdmissionFenced(true)
        return true
    }

    func setCloseAdmissionFenced(_ fenced: Bool) {
        isArchiving = fenced
        if fenced {
            drainTask?.cancel()
            drainTask = nil
        }
    }

    func endArchiving() {
        setCloseAdmissionFenced(false)
    }

    /// Attempt delivery of every sendable entry, oldest first. Safe to call
    /// eagerly and repeatedly: entry-level `inFlight` guards duplicate
    /// concurrent POSTs, and the server's message_id idempotency makes
    /// genuine resends no-ops.
    func drainOutbox() {
        guard drainTask == nil, !isHardDeleted, !isArchiving, deliveryAllowed else { return }
        drainTask = Task {
            defer { drainTask = nil }
            // Loop until no sendable entries remain, so a message enqueued
            // while a drain is already running is picked up by this pass
            // instead of waiting for the next trigger.
            while !Task.isCancelled {
                // A send's handoff from the draft is finished first; its entry
                // is not posted until the draft no longer holds it.
                await advanceSubmission()
                guard !Task.isCancelled else { return }
                // Never POST an entry whose durable copy is missing. This
                // retries the persistence point on every delivery trigger.
                guard await outbox.prepareForDelivery(), !Task.isCancelled else { return }
                let sendable = outbox.entries.filter {
                    $0.status == .pending && !$0.acceptedByServer
                        && !inFlight.contains($0.localId) && withheldReason(for: $0) == nil
                }
                guard let entry = sendable.first else { return }
                inFlight.insert(entry.localId)
                defer { inFlight.remove(entry.localId) }
                outbox.markAttempted(entry.localId)
                do {
                    let response = try await api.sendChat(
                        conversationId: conversationId,
                        text: entry.text,
                        images: entry.images,
                        messageId: entry.localId)
                    // A completion racing stop() (cache clear, sign-out)
                    // must not mutate — and re-persist — the outbox after
                    // its files were deleted.
                    guard !Task.isCancelled else { return }
                    outbox.markAccepted(entry.localId, steering: response.steering ?? false)
                    if response.already_persisted == true {
                        await reconcileAlreadyPersisted(entry.localId)
                    }
                } catch let error as APIError where error.isRetryableChatDeliveryFailure {
                    // Offline or unreachable: stay pending. The next drain
                    // trigger (connectivity restore, reconnect, foreground)
                    // retries automatically.
                    return
                } catch {
                    guard !Task.isCancelled else { return }
                    outbox.markFailed(
                        entry.localId,
                        error: (error as? APIError)?.errorDescription
                            ?? error.localizedDescription)
                }
            }
        }
    }

    /// The action currently being executed, or nil. Views use this to
    /// disable controls and show progress — approval buttons especially
    /// must not double-fire.
    private struct ActionAttempt {
        let action: ConversationAction
        let originState: ConversationState?
        let token: UUID
    }
    private var actionAttempt: ActionAttempt?
    var actionInFlight: ConversationAction? { actionAttempt?.action }

    /// Execute a session-scoped action per its declared delivery policy
    /// (ConversationAction). Online-only actions fail fast with a toast
    /// when offline — deliberately not queued, see the policy doc.
    @discardableResult
    func perform(_ action: ConversationAction, current token: CurrentState) -> Task<Void, Never>? {
        guard token == current else { return nil }
        return start(action)
    }

    /// The composer's Stop, which needs no confirmed state: the server refuses a cancel
    /// when nothing is running.
    @discardableResult
    func cancel() -> Task<Void, Never>? { start(.cancel) }

    /// Shows Stop, also while a cached state awaits the snapshot.
    var showsStop: Bool {
        guard typedState.isCancellable else { return false }
        if case .awaitingTaskApproval = typedState { return false }
        return true
    }

    private func start(_ action: ConversationAction) -> Task<Void, Never>? {
        guard acceptsConversationActions, actionAttempt == nil else { return nil }
        switch ClientOperation.conversationAction(action).policy {
        case .onlineOnly:
            guard connectivity.isOnline else {
                lastErrorToast = "This action needs a connection — it can't be queued."
                return nil
            }
        case .outboxed:
            break  // never blocked on connectivity by definition
        }
        let token = UUID()
        actionAttempt = ActionAttempt(
            action: action,
            originState: typedState,
            token: token)
        return Task {
            do {
                switch action {
                case .cancel:
                    _ = try await api.cancel(conversationId: conversationId)
                case .dismissError:
                    try await api.dismissError(conversationId: conversationId)
                case .approveTask(let handoff):
                    try await api.approveTask(
                        conversationId: conversationId, handoff: handoff)
                case .rejectTask:
                    try await api.rejectTask(conversationId: conversationId)
                case .provideTaskFeedback(let feedback):
                    try await api.sendTaskFeedback(
                        conversationId: conversationId, annotations: feedback.text)
                case .respondToQuestions(let requestId, let answers, let annotations):
                    try await api.respondToQuestion(
                        conversationId: conversationId,
                        requestId: requestId,
                        answers: answers,
                        annotations: annotations)
                case .dismissQuestion(let requestId):
                    try await api.dismissQuestion(
                        conversationId: conversationId,
                        requestId: requestId)
                case .continueConversation(let handoff, let summaryMessageID):
                    let request = continuationRequest(handoff: handoff)
                    let result = try await api.continueConversation(
                        conversationId: conversationId, handoff: handoff,
                        summaryMessageID: summaryMessageID, messageID: request)
                    guard actionAttempt?.token == token else { return }
                    actionAttempt = nil
                    continuationAnswered(result)
                case .retryContinuationOpening(let predecessor):
                    let result = try await api.retryContinuationOpening(conversationId: predecessor)
                    guard actionAttempt?.token == token else { return }
                    actionAttempt = nil
                    continuationAnswered(result)
                case .retryContinuationSummary:
                    try await api.triggerContinuation(conversationId: conversationId)
                }
            } catch {
                guard actionAttempt?.token == token else { return }
                if case .cancel = action {
                    cancelNeedsAgentDoneFallback = false
                }
                // A retry whose answer was lost may have sent the opening (a later retry is
                // then refused): what the server reads decides.
                if case .retryContinuationOpening = action {
                    refreshContinuationOpening()
                }
                actionAttempt = nil
                lastErrorToast = (error as? APIError)?.errorDescription
                    ?? error.localizedDescription
            }
        }
    }

    /// The continuation exists but its opening handoff was not sent, so its saved handoff
    /// can be sent again: as the product conversation reads it, or as an answer here said.
    var continuationOpeningPending: Bool {
        answeredOpeningPending || latestOpening?.isPending(after: conversationId) == true
    }

    /// This conversation's own opening, when it is a continuation: from its stream's
    /// snapshot, and from the message that is the opening once it is accepted.
    private(set) var ownOpening: ContinuationOpening?

    /// The conversation whose continuation's opening was not sent and can be sent again:
    /// this one, or, when this is that continuation, the one it continues.
    var openingRetryPredecessor: String? {
        if case .pending(let edge) = ownOpening, edge.successor_transcript_row_id == conversationId {
            return edge.predecessor_transcript_row_id
        }
        return continuationOpeningPending ? conversationId : nil
    }

    /// An answer here said the opening was not sent.
    private var answeredOpeningPending = false
    /// The product conversation's latest opening, read once this conversation has a
    /// continuation.
    private(set) var latestOpening: ContinuationOpening?

    /// Reads whether the continuation's opening was sent, from the product conversation.
    /// No stream this session holds says when it is accepted (the acceptance is published
    /// on the continuation's own stream), and another client's Continue publishes the link
    /// before it sends the opening; so a pending opening is read again, later each time,
    /// until it is accepted or the last wait has passed. One read runs at a time: a newer one
    /// replaces it, and it stops when the view closes or the connection is lost.
    func refreshContinuationOpening() {
        openingReadTask?.cancel()
        openingReadTask = Task { [weak self] in await self?.readContinuationOpening() }
    }

    private func readContinuationOpening() async {
        for (attempt, delay) in ([Duration.zero] + Self.openingRereadDelays).enumerated() {
            if attempt > 0 {
                try? await Task.sleep(for: delay)
                guard viewIsActive, connectivity.isOnline else { return }
            }
            guard !Task.isCancelled, !isHardDeleted,
                  conversation?.continued_in_conv_id != nil || answeredOpeningPending,
                  let snapshot = try? await api.getProductConversation(reference: conversationId, messageLimit: 1),
                  !Task.isCancelled
            else { return }
            latestOpening = snapshot.latest_opening
            // The server's read replaces what an answer here said.
            answeredOpeningPending = false
            guard snapshot.latest_opening.isPending(after: conversationId) else { return }
        }
    }

    /// The waits before each further read of a pending opening; none after the last.
    static var openingRereadDelays: [Duration] = [.seconds(2), .seconds(5), .seconds(15), .seconds(30), .seconds(60)]
    private var openingReadTask: Task<Void, Never>?

    private func continuationAnswered(_ result: PhoenixAPI.ContinuationResult) {
        if result.status == "dispatch_failed" {
            answeredOpeningPending = true
            lastErrorToast = result.error ?? "The continuation exists, but its opening handoff was not sent."
        } else {
            answeredOpeningPending = false
            latestOpening = nil
            if case .pending = ownOpening { ownOpening = nil }
            pendingContinuationRequest = nil
            // A retry made from the continuation itself has nothing to open.
            if result.conversation_id != conversationId { continuedInto = result.conversation_id }
        }
    }

    /// The continuation this conversation's Continue made, to be opened; taken once.
    private(set) var continuedInto: String?

    func takeContinuation() -> String? {
        defer { continuedInto = nil }
        return continuedInto
    }

    /// The request a Continue sends, with the handoff it was made for. A tap after one
    /// whose answer was lost sends the same request, so it cannot make a second
    /// continuation; another handoff is another request.
    private var pendingContinuationRequest: (id: String, handoff: String)?

    func continuationRequest(handoff: String) -> String {
        if let pending = pendingContinuationRequest, pending.handoff == handoff { return pending.id }
        let id = UUID().uuidString
        pendingContinuationRequest = (id, handoff)
        return id
    }

    /// The transcript this one continued in, once it has.
    var successorConversationId: String? {
        if case .handedOff(let successor?) = typedState { return successor }
        return conversation?.continued_in_conv_id
    }

    /// The generated continuation summary in this transcript, which a Continue names.
    var continuationSummaryMessageID: String? {
        messages.last { $0.message_type == "continuation" }?.message_id
    }

    /// Performs actions with the token taken when the control was drawn; none without one.
    func actions(_ token: CurrentState?) -> (ConversationAction) -> Void {
        { [weak self] action in
            guard let token else { return }
            self?.perform(action, current: token)
        }
    }

    func clearErrorToast() {
        lastErrorToast = nil
    }

    // MARK: - Stream lifecycle

    /// URLSession.AsyncBytes is intentionally parsed in a detached producer.
    /// ConversationSession is MainActor-isolated, so iterating and JSON-
    /// decoding a multi-megabyte init here directly would freeze input and
    /// scrolling. Only decoded events cross back to the reducer.
    private nonisolated static func decodedEvents(
        from bytes: URLSession.AsyncBytes
    ) -> AsyncThrowingStream<PhoenixEvent, Error> {
        AsyncThrowingStream { continuation in
            let task = Task.detached(priority: .utility) {
                do {
                    var parser = SSEParser()
                    for try await byte in bytes {
                        if Task.isCancelled { break }
                        if let frame = parser.consume(byte),
                           let event = PhoenixEvent.decode(frame: frame) {
                            continuation.yield(event)
                        }
                    }
                    continuation.finish()
                } catch is CancellationError {
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { @Sendable _ in task.cancel() }
        }
    }

    private func streamLoop() async {
        retryDelay = 1
        var isFirstAttempt = true
        while !Task.isCancelled {
            if !connectivity.isOnline {
                connection = .offline
                // No point burning retries with no path; the connectivity
                // observer restarts this loop the moment a path appears.
                // Meanwhile poll slowly in case the monitor is wrong.
                try? await Task.sleep(for: .seconds(30))
                continue
            }

            connection = .connecting
            let deadline = isFirstAttempt ? firstDeadline : grownDeadline
            do {
                let (bytes, _) = try await api.openStream(
                    conversationId: conversationId,
                    within: deadline)
                defer { bytes.task.cancel() }
                if Task.isCancelled { return }
                connection = .live
                isUnavailable = false
                for try await event in Self.decodedEvents(from: bytes) {
                    if Task.isCancelled { return }
                    receive(event)
                }
                // Server closed the stream (e.g. broadcast lag): reconnect
                // promptly — the next init resyncs any missed state.
            } catch let error as APIError {
                if Task.isCancelled { return }
                if !isFirstAttempt, case .transport(let cause as URLError) = error,
                   cause.code == .timedOut {
                    grownDeadline = min(grownDeadline * 2, 90)
                }
                isUnavailable = error.isNotFound
                if case .certificatePinMismatch = error {
                    lastErrorToast = error.errorDescription
                    connection = .idle
                    return
                }
                if error.isPermanentStreamAuthenticationFailure {
                    streamBlockedUntilConfigurationChange = true
                    lastErrorToast = error.errorDescription
                    connection = .idle
                    return
                }
            } catch {
                if Task.isCancelled { return }
                isUnavailable = false
            }

            // The events also end when this loop is cancelled, and the
            // connection is then its successor's to report.
            if Task.isCancelled { return }
            isFirstAttempt = false
            persistSnapshot()
            let jitter = Double.random(in: 0...0.3) * retryDelay
            connection = .waitingToRetry(nextAttempt: Date().addingTimeInterval(retryDelay + jitter))
            try? await Task.sleep(for: .seconds(retryDelay + jitter))
            retryDelay = min(retryDelay * 2, 30)
        }
    }

    private func staleCheckLoop() async {
        while !Task.isCancelled {
            try? await Task.sleep(for: .seconds(20))
            if connection == .live {
                outbox.surfaceStaleAcceptedEntries()
            }
        }
    }

    // MARK: - Reducer

    func receive(_ event: PhoenixEvent) {
        guard !isHardDeleted else { return }
        switch event {
        case .initSnapshot(let snap):
            ownOpening = snap.opening
            retryDelay = 1
            grownDeadline = firstDeadline * 2
            isUnavailable = false
            let previousSequenceFloor = lastSequenceId
            let generationMatches = transcriptGeneration == snap.transcriptGeneration
            let mustReplayFromAnchor = replayFromPendingAnchor
            replayFromPendingAnchor = false
            conversation = snap.conversation
            conversation?.transcript_generation = snap.transcriptGeneration
            conversation?.presentation_mode = snap.presentationMode
            if let mode = snap.presentationMode {
                conversation?.requires_action = mode == "needs_action"
            }
            cancelNeedsAgentDoneFallback = false
            clearResolvedActionIfStateAdvanced(currentState: typedState)
            let previousFirst = messages.map(\.sequence_id).min()
            messages = Self.reconcileTranscript(
                existing: messages,
                incoming: snap.messages,
                coverage: snap.transcriptCoverage,
                generationMatches: generationMatches)
            // A load of older messages still out is of the window this replaces.
            olderWindow += 1
            switch snap.transcriptCoverage {
            case .tail:
                // A tail joined to a transcript already read to its start leaves nothing older.
                let keptStart = generationMatches && olderExhausted && previousFirst != nil
                    && messages.map(\.sequence_id).min() == previousFirst
                olderExhausted = keptStart
                olderMessages = OlderMessages(available: !keptStart)
            case .complete:
                olderExhausted = true
                olderMessages = .none
            case .preserve:
                if !generationMatches {
                    olderExhausted = false
                    olderMessages = .none
                }
            }
            transcriptGeneration = snap.transcriptGeneration
            durableMessageSequenceCeiling = Self.durableCeilingAfterInit(
                anchor: snap.pendingAnchorSequenceId,
                messages: snap.messages)
            agentWorking = snap.agentWorking
            presentationMode = snap.presentationMode
            let interrupted = streamingRequestId
            if mustReplayFromAnchor || previousSequenceFloor == 0 || !generationMatches
                || !snap.agentWorking || snap.pendingTruncated {
                streamingText = ""
                streamingRequestId = nil
                streamStartSequence = nil
            }
            pendingMessagePatches.removeAll()
            subAgentActivity = Dictionary(
                snap.subAgentActivity.map { ($0.agentId, $0) },
                uniquingKeysWith: { _, latest in latest })
            // Replay the ring through the same reducer so an in-flight turn
            // (streaming text, tool phase) survives the reconnect. The
            // replay floor is the ring anchor — ring entries sit in
            // (anchor, last_sequence_id], so anchoring at the tip would
            // silently drop the whole replay.
            lastSequenceId = Self.replayFloor(
                previous: previousSequenceFloor,
                anchor: snap.pendingAnchorSequenceId,
                serverTip: snap.lastSequenceId,
                generationMatches: generationMatches,
                restoredFromDisk: mustReplayFromAnchor)
            if !snap.pendingTruncated {
                for entry in snap.pendingEvents {
                    if let pending = PhoenixEvent.decode(pendingEntry: entry) {
                        applyLive(pending)
                    }
                }
            }
            // The replay may have brought its text back, or its message.
            if let interrupted, interrupted != streamingRequestId {
                MarkdownExpansion.shared.finish(interrupted, as: nil)
            }
            lastSequenceId = max(lastSequenceId, snap.lastSequenceId)
            hasStreamSnapshot = true
            snapshotCount += 1
            if conversation?.continued_in_conv_id != nil { refreshContinuationOpening() }
            rebuildToolUseIndex()
            if let conversation {
                onConversationUpdate?(conversation)
            }
            // Persist the authoritative snapshot BEFORE reconciling: the
            // outbox prune must never become durable while the message
            // snapshot that justifies it is still memory-only — a crash
            // between the two writes would lose the user's text from both.
            outbox.suppress(authoritativeMessageIds: Set(snap.messages.map(\.message_id)))
            persistSnapshot(
                authoritative: true,
                reconcileOutboxOnSuccess: true,
                drainOutboxAfter: true)

        default:
            applyLive(event)
        }
    }

    /// The text that was arriving is now the message, or is dropped.
    private func endStreaming(as messageID: String?) {
        if let streamingRequestId { MarkdownExpansion.shared.finish(streamingRequestId, as: messageID) }
        streamingText = ""
        streamingRequestId = nil
        streamStartSequence = nil
    }

    /// Sequence-guarded application of non-init events. Events at or below
    /// the current floor were already absorbed via a snapshot — drop them.
    private func applyLive(_ event: PhoenixEvent) {
        switch event {
        case .initSnapshot:
            return  // handled by receive()

        case .message(let seq, let message, let opening):
            guard applyIfNewer(seq) else { return }
            if let opening { ownOpening = opening }
            upsert(message)
            durableMessageSequenceCeiling = Self.durableCeilingAfterLiveMessage(
                current: durableMessageSequenceCeiling,
                message: message)
            outbox.suppress(authoritativeMessageIds: [message.message_id])
            if let createdAt = message.created_at,
               let messageDate = message.createdAtDate,
               var conversation,
               conversation.updatedAtDate.map({ messageDate > $0 }) ?? true {
                conversation.updated_at = createdAt
                self.conversation = conversation
                onConversationUpdate?(conversation)
            }
            if message.message_type == "agent" {
                endStreaming(as: message.message_id)
                rebuildToolUseIndex()
            } else {
                // An answer, a dismissal or a refusal settles a question.
                rebuildQuestionSettlements()
            }
            // Snapshot before outbox prune — see the init branch.
            persistSnapshot(authoritative: true, reconcileOutboxOnSuccess: true)

        case .messageUpdated(
            let seq, let messageId, let content, let displayData, let durationMs,
            let updatedGeneration):
            // Stale guard applies here too: a replayed update from before
            // the floor must not clobber content a newer update already set.
            guard applyIfNewer(seq) else { return }
            if let updatedGeneration {
                transcriptGeneration = updatedGeneration
                conversation?.transcript_generation = updatedGeneration
            }
            guard let idx = messages.firstIndex(where: { $0.message_id == messageId }) else {
                var patch = pendingMessagePatches[messageId]
                    ?? PendingMessagePatch(content: nil, displayData: nil, durationMs: nil)
                if let content, content != .null { patch.content = content }
                if let displayData, displayData != .null {
                    patch.displayData = Self.mergeDisplayData(
                        existing: patch.displayData,
                        patch: displayData)
                }
                if let durationMs { patch.durationMs = durationMs }
                pendingMessagePatches[messageId] = patch
                return
            }
            if let content, content != .null { messages[idx].content = content }
            if let displayData, displayData != .null {
                messages[idx].display_data = Self.mergeDisplayData(
                    existing: messages[idx].display_data,
                    patch: displayData)
            }
            if let durationMs {
                messages[idx].display_data = Self.mergeDisplayData(
                    existing: messages[idx].display_data,
                    patch: .object(["duration_ms": .number(durationMs)]))
            }
            if let updatedGeneration {
                transcriptGeneration = updatedGeneration
                conversation?.transcript_generation = updatedGeneration
            }
            if messages[idx].message_type == "agent" { rebuildToolUseIndex() } else { rebuildQuestionSettlements() }
            persistSnapshot(authoritative: true)

        case .stateChange(let seq, let state, let mode, let stateUpdatedAt):
            guard applyIfNewer(seq) else { return }
            cancelNeedsAgentDoneFallback = false
            if let mode { presentationMode = mode }
            if var conversation {
                conversation.state = state
                if let stateUpdatedAt { conversation.state_updated_at = stateUpdatedAt }
                if let mode {
                    conversation.presentation_mode = mode
                    conversation.requires_action = mode == "needs_action"
                }
                self.conversation = conversation
                persistSnapshot(authoritative: true)
                onConversationUpdate?(conversation)
            }
            clearResolvedActionIfStateAdvanced(
                currentState: ConversationState.parse(state))
            if let mode {
                // The server's presentation_mode (idle | working |
                // needs_action | error | done) is authoritative and covers
                // state variants this client predates.
                agentWorking = mode == "working"
            } else {
                // Fallback: states where the agent is waiting on the user
                // (or finished), mirroring ConversationState in ui/src/api.ts.
                let type = state.stringValue ?? state["type"]?.stringValue
                let restingStates: Set<String> = [
                    "idle", "error", "terminal", "context_exhausted", "handed_off",
                    "awaiting_user_response", "awaiting_task_approval",
                    "awaiting_recovery",
                ]
                agentWorking = type.map { !restingStates.contains($0) } ?? false
            }

        case .token(let seq, let text, let requestId):
            guard applyIfNewer(seq) else { return }
            // A late/replayed token after the turn closed would recreate a
            // ghost bubble below the finalized message — only accumulate
            // while a turn is actually running.
            guard agentWorking else { return }
            if streamingRequestId != requestId {
                endStreaming(as: nil)
                streamingRequestId = requestId
                // The token's own place in the stream: a transcript restored from disk
                // can already hold a message that came after the reply started.
                streamStartSequence = seq
            }
            streamingText += text

        case .agentDone(let seq):
            guard applyIfNewer(seq) else { return }
            // agent_done follows the turn's final commit, so all transcript
            // rows observed before this boundary are durable.
            durableMessageSequenceCeiling = max(durableMessageSequenceCeiling, seq)
            endStreaming(as: nil)
            agentWorking = false
            subAgentActivity = [:]
            // agent_done can close a turn without a trailing idle
            // state_change; leave resting/needs-action states alone but
            // clear in-flight ones so the spinner doesn't outlive the turn.
            let shouldMoveToIdle = Self.shouldMoveToIdleOnAgentDone(
                presentationMode: presentationMode,
                typedState: typedState,
                cancelledCommissionApproval: cancelNeedsAgentDoneFallback)
            cancelNeedsAgentDoneFallback = false
            if case .cancel = actionAttempt?.action {
                actionAttempt = nil
            }
            if shouldMoveToIdle {
                conversation?.state = .string("idle")
                // The mode must move with the state, or the snapshot
                // persists idle-with-working-mode and a cold reopen seeds
                // the spinner back for a turn that already ended.
                presentationMode = "idle"
                conversation?.presentation_mode = "idle"
                conversation?.requires_action = false
                if let conversation { onConversationUpdate?(conversation) }
            }
            // Turn boundary: steering-queued entries should now be in
            // history; also a natural moment to send anything pending.
            // Snapshot first — same ordering rule as the message branch.
            persistSnapshot(
                authoritative: true,
                reconcileOutboxOnSuccess: true,
                drainOutboxAfter: true)

        case .conversationUpdate(let seq, let update):
            guard applyIfNewer(seq) else { return }
            // Shallow-merge the partial metadata payload (cwd, branch,
            // title, mode label after e.g. task approval) onto the local
            // conversation — this event exists precisely so clients don't
            // need a reconnect to see it.
            if var conv = conversation {
                if let v = update["cwd"]?.stringValue { conv.cwd = v }
                if let v = update["branch_name"]?.stringValue { conv.branch_name = v }
                if let v = update["task_title"]?.stringValue { conv.task_title = v }
                if let v = update["title"]?.stringValue { conv.title = v }
                if let v = update["conv_mode_label"]?.stringValue { conv.conv_mode_label = v }
                if let v = update["slug"]?.stringValue { conv.slug = v }
                if let v = update["title"]?.stringValue { conv.title = v }
                if let v = update["updated_at"]?.stringValue { conv.updated_at = v }
                if let v = update["continued_in_conv_id"]?.stringValue, v != conv.continued_in_conv_id {
                    conv.continued_in_conv_id = v
                    refreshContinuationOpening()
                }
                conversation = conv
                persistSnapshot(authoritative: true)
                onConversationUpdate?(conv)
            }

        case .steerMessageQueued(let seq, let messageId):
            guard isCurrentProjection(seq) else { return }
            outbox.markAccepted(messageId, steering: true)

        case .steerMessageCancelled(let seq, let messageId):
            guard isCurrentProjection(seq) else { return }
            Task { await outbox.dismiss(messageId) }

        case .errorEvent(let seq, let message, let retryable):
            guard applyIfNewer(seq) else { return }
            lastErrorToast = message
            if retryable, actionAttempt?.action.waitsForAuthoritativeStateChange == true {
                actionAttempt = nil
            }

        case .conversationBecameTerminal(let seq):
            _ = applyIfNewer(seq)

        case .subAgentActivity(let seq, let activity):
            guard applyIfNewer(seq) else { return }
            SubAgentActivity.upsert(activity, into: &subAgentActivity)

        case .conversationHardDeleted(let seq, let deletedConversationId):
            guard deletedConversationId == conversationId, applyIfNewer(seq) else { return }
            handleHardDeletion()

        case .other(_, let seq):
            if let seq { _ = applyIfNewer(seq) }
        }
    }

    func markHardDeleted() {
        handleHardDeletion()
    }

    private func handleHardDeletion() {
        guard !isHardDeleted else { return }
        streamTask?.cancel()
        streamTask = nil
        drainTask?.cancel()
        drainTask = nil
        staleCheckTask?.cancel()
        staleCheckTask = nil
        if let token = connectivityToken {
            connectivity.removePathObserver(token)
            connectivityToken = nil
        }
        inFlight.removeAll()
        isHardDeleted = true
        conversation = nil
        messages = []
        durableMessageSequenceCeiling = 0
        presentationMode = "done"
        agentWorking = false
        endStreaming(as: nil)
        subAgentActivity = [:]
        pendingMessagePatches.removeAll()
        toolUseIndex = [:]
        questionSettlements = .none
        actionAttempt = nil
        connection = .idle
        snapshotPersistenceEnabled = false
        snapshotNeedsOutboxReconciliation = false
        snapshotNeedsOutboxDrain = false
        let snapshotRemovalRevision = snapshotWriter.reserveRevision()
        latestSnapshotRevision = snapshotRemovalRevision
        DiskStore.remove(name: snapshotName)
        Task { [snapshotWriter] in
            await snapshotWriter.remove(revision: snapshotRemovalRevision)
        }
        outbox.clear()
        onHardDeleted(conversationId)
    }

    /// A live projection (the steering queue's events) carries the stream's sequence as it
    /// stands, not a new one: it is applied at that sequence or later, and moves nothing.
    /// Applying one twice changes nothing.
    private func isCurrentProjection(_ seq: Int64) -> Bool {
        seq >= lastSequenceId
    }

    #if DEBUG
    var lastSequenceIdForTesting: Int64 { lastSequenceId }
    #endif

    private func applyIfNewer(_ seq: Int64) -> Bool {
        guard seq > lastSequenceId else { return false }
        lastSequenceId = seq
        return true
    }

    nonisolated static func mergeDisplayData(existing: JSONValue?, patch: JSONValue) -> JSONValue {
        guard case .object(var merged) = existing,
              case .object(let patchObject) = patch
        else { return patch }

        for (key, value) in patchObject {
            if key == "tool_starts",
               case .object(var starts) = merged[key],
               case .object(let newStarts) = value {
                starts.merge(newStarts) { _, latest in latest }
                merged[key] = .object(starts)
            } else {
                merged[key] = value
            }
        }
        return .object(merged)
    }

    nonisolated static func shouldMoveToIdleOnAgentDone(
        presentationMode: String?,
        typedState: ConversationState,
        cancelledCommissionApproval: Bool
    ) -> Bool {
        cancelledCommissionApproval
            || presentationMode == "working"
            || (presentationMode == nil && typedState.isKnownWorkingState)
    }

    private func clearResolvedActionIfStateAdvanced(currentState: ConversationState) {
        guard let attempt = actionAttempt,
              attempt.action.waitsForAuthoritativeStateChange
        else {
            return
        }
        guard Self.actionStillAwaitsOriginalState(
            action: attempt.action, origin: attempt.originState, current: currentState)
        else {
            actionAttempt = nil
            return
        }
    }

    nonisolated static func actionStillAwaitsOriginalState(
        action: ConversationAction,
        origin: ConversationState?,
        current: ConversationState
    ) -> Bool {
        switch action {
        case .cancel:
            return current.isCancellable
        case .dismissError, .approveTask, .rejectTask, .provideTaskFeedback,
             .respondToQuestions, .dismissQuestion, .retryContinuationSummary:
            return current == origin
        case .continueConversation, .retryContinuationOpening:
            return false
        }
    }

    private func upsert(_ message: Message) {
        var message = message
        if let patch = pendingMessagePatches.removeValue(forKey: message.message_id) {
            if let content = patch.content { message.content = content }
            if let displayData = patch.displayData {
                message.display_data = Self.mergeDisplayData(
                    existing: message.display_data, patch: displayData)
            }
            if let durationMs = patch.durationMs {
                message.display_data = Self.mergeDisplayData(
                    existing: message.display_data,
                    patch: .object(["duration_ms": .number(durationMs)]))
            }
        }
        if let idx = messages.firstIndex(where: { $0.message_id == message.message_id }) {
            // Eager (in-flight) messages are later re-broadcast persisted
            // with the same message_id; the second arrival refreshes fields.
            messages[idx] = message
        } else {
            messages.append(message)
            messages.sort { $0.sequence_id < $1.sequence_id }
        }
    }

    private func reconcileAlreadyPersisted(_ localId: String) async {
        do {
            let response = try await api.reconcileAcceptedMessages(
                conversationId: conversationId, messageIds: [localId])
            guard !Task.isCancelled,
                  let result = response.entries.first(where: { $0.message_id == localId })
            else { return }
            switch result.status {
            case .persisted:
                guard let message = result.message else { return }
                upsert(message)
                durableMessageSequenceCeiling = max(
                    durableMessageSequenceCeiling, message.sequence_id)
                lastSequenceId = max(lastSequenceId, message.sequence_id)
                rebuildToolUseIndex()
                persistSnapshot(authoritative: true, reconcileOutboxOnSuccess: true)
            case .steeringQueued:
                outbox.markAccepted(localId, steering: true)
            case .absent:
                // The POST response and exact reconciliation disagree. Keep
                // the accepted outbox row visible and force the live stream
                // through a fresh authoritative init rather than guessing.
                restartStreamForResync()
            }
        } catch {
            if !Task.isCancelled {
                restartStreamForResync()
            }
        }
    }

    private func restartStreamForResync() {
        guard streamTask != nil, !streamBlockedUntilConfigurationChange else { return }
        streamTask?.cancel()
        streamTask = Task { await streamLoop() }
    }

    nonisolated static func reconcileTranscript(
        existing: [Message],
        incoming: [Message],
        coverage: PhoenixEvent.InitSnapshot.TranscriptCoverage,
        generationMatches: Bool
    ) -> [Message] {
        guard generationMatches else {
            return incoming.sorted { $0.sequence_id < $1.sequence_id }
        }
        switch coverage {
        case .complete:
            return incoming.sorted { $0.sequence_id < $1.sequence_id }
        case .preserve:
            return existing.sorted { $0.sequence_id < $1.sequence_id }
        case .tail:
            // A cache that does not reach the window would leave a gap no one sees: the
            // transcript is the window, and what is older is loaded again.
            guard let first = incoming.map(\.sequence_id).min(),
                  existing.contains(where: { $0.sequence_id >= first })
            else { return incoming.isEmpty ? existing.sorted { $0.sequence_id < $1.sequence_id } : incoming.sorted { $0.sequence_id < $1.sequence_id } }
            var byId = Dictionary(uniqueKeysWithValues: existing.map { ($0.message_id, $0) })
            for message in incoming {
                byId[message.message_id] = message
            }
            return byId.values.sorted { $0.sequence_id < $1.sequence_id }
        }
    }

    nonisolated static func replayFloor(
        previous: Int64,
        anchor: Int64,
        serverTip: Int64,
        generationMatches: Bool,
        restoredFromDisk: Bool
    ) -> Int64 {
        if restoredFromDisk || previous == 0 || !generationMatches || serverTip < previous {
            return anchor
        }
        return max(previous, anchor)
    }

    nonisolated static func durableMessages(
        _ messages: [Message], through sequenceCeiling: Int64
    ) -> [Message] {
        messages.filter { $0.sequence_id <= sequenceCeiling }
    }

    nonisolated static func durableCeilingAfterInit(
        anchor: Int64, messages: [Message]
    ) -> Int64 {
        max(anchor, messages.map(\.sequence_id).max() ?? 0)
    }

    nonisolated static func durableCeilingAfterLiveMessage(
        current: Int64, message: Message
    ) -> Int64 {
        // The wire shares one event shape for eager and committed assistant
        // messages. Every other message type is emitted only after commit.
        guard message.message_type != "agent" else { return current }
        return max(current, message.sequence_id)
    }

    private func reconcileOutbox() {
        outbox.reconcile(
            authoritativeMessageIds: Set(
                Self.durableMessages(
                    messages, through: durableMessageSequenceCeiling
                ).map(\.message_id)))
    }

    private func rebuildToolUseIndex() {
        toolUseIndex = Self.toolUseIndex(messages)
        rebuildQuestionSettlements()
    }

    private func rebuildQuestionSettlements() {
        let settlements = QuestionSettlements(messages)
        if questionSettlements != settlements { questionSettlements = settlements }
    }

    /// Each tool call of `messages`' agent messages, by its id: what draws its result.
    nonisolated static func toolUseIndex(_ messages: [Message]) -> [String: ToolUseRef] {
        var index: [String: ToolUseRef] = [:]
        for message in messages where message.message_type == "agent" {
            guard let blocks = message.content.arrayValue else { continue }
            for block in blocks where block["type"]?.stringValue == "tool_use" {
                guard let id = block["id"]?.stringValue,
                      let name = block["name"]?.stringValue
                else { continue }
                index[id] = ToolUseRef(name: name, input: block["input"])
            }
        }
        return index
    }
}

/// The identity of a tool invocation, joined from an agent message's
/// tool_use block to the tool result that answers it.
struct ToolUseRef: Equatable {
    var name: String
    var input: JSONValue?
}

/// Where an annotation's passage is, for Jump to passage.
enum PassagePlace: Equatable {
    case drawn
    /// In a part of a table that the transcript does not draw.
    case notDrawn
    /// Its message is not here, or its text changed.
    case gone

    /// Why Jump cannot show it.
    var unavailable: String? {
        switch self {
        case .drawn: nil
        case .notDrawn: "This passage is in a part of the table that is not shown."
        case .gone: "This passage is no longer in the conversation."
        }
    }
}

/// Proof that a session showed the server's current state: only `ConversationSession.current`
/// makes one, so a state restored from the cache cannot be acted on (REQ-IOS-012).
struct CurrentState: Equatable {
    fileprivate let snapshot: Int
}

/// The messages a transcript has before its first loaded one.
struct OlderMessages: Equatable, Sendable {
    enum Status: Equatable, Sendable {
        case ready
        case loading
        case failed
        /// Offline: nothing older can be read until the connection returns.
        case unavailable
    }

    var available: Bool
    var status = Status.ready

    static let none = OlderMessages(available: false)
    static let pageSize = 50
}

extension ConversationSession {
    /// Loads the window before the first loaded message, keeping one contiguous range.
    func loadOlder() async {
        guard let request = beginLoadingOlder() else { return }
        await finishLoadingOlder(request)
    }

    /// Starts loading the window before the first loaded message, and says whether it did:
    /// the load is under way (`olderMessages.status` is `.loading`) once this returns true.
    @discardableResult
    func startLoadingOlder() -> Bool {
        guard let request = beginLoadingOlder() else { return false }
        Task { await finishLoadingOlder(request) }
        return true
    }

    private func beginLoadingOlder() -> (first: Int64, window: Int)? {
        guard olderMessages.available, olderMessages.status != .loading,
              let first = messages.map(\.sequence_id).min()
        else { return nil }
        guard connectivity.isOnline else {
            olderMessages.status = .unavailable
            return nil
        }
        olderMessages.status = .loading
        return (first, olderWindow)
    }

    private func finishLoadingOlder(_ request: (first: Int64, window: Int)) async {
        let (first, window) = request
        do {
            let slice = try await api.getMessages(
                conversationId: conversationId, before: first, limit: OlderMessages.pageSize)
            // The window it was asked for was replaced, or no longer begins where it was
            // asked: what came back may not adjoin it. The new window decides what is older.
            guard window == olderWindow, messages.map(\.sequence_id).min() == first else {
                if olderMessages.status == .loading { olderMessages.status = .ready }
                return
            }
            guard let merged = Self.prependingOlder(slice, to: messages, generation: transcriptGeneration)
            else {
                // Another generation: older messages may still exist, so the reader can retry.
                olderMessages.status = .failed
                return
            }
            messages = merged
            olderMessages = OlderMessages(available: slice.has_older_messages)
            olderExhausted = !slice.has_older_messages
            rebuildToolUseIndex()
            persistSnapshot()
        } catch {
            olderMessages.status = connectivity.isOnline ? .failed : .unavailable
        }
    }

    /// The window before `existing`, put in front of it; nil when it is of another generation.
    nonisolated static func prependingOlder(_ slice: MessageSlice, to existing: [Message], generation: Int64?) -> [Message]? {
        if let generation, let sliceGeneration = slice.transcript_generation, generation != sliceGeneration { return nil }
        let first = existing.map(\.sequence_id).min() ?? .max
        let known = Set(existing.map(\.message_id))
        let older = slice.messages.filter { $0.sequence_id < first && !known.contains($0.message_id) }
        return (older + existing).sorted { $0.sequence_id < $1.sequence_id }
    }
}
