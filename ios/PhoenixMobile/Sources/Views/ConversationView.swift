import SwiftUI

/// One conversation: cached history + live SSE updates + outbox chips +
/// composer. Fully readable offline; sends queue while disconnected.
struct ConversationView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.conversationRoute) private var route
    @Environment(\.openURL) private var parentOpenURL
    let session: ConversationSession

    @State private var readCursor = ReadCursor()
    @State private var showsNotes = false
    @State private var openedDocument: DocumentSheetRequest?
    @State private var jump: MarkdownJump?
    @State private var pendingJump: MarkdownJump?
    @State private var citedMessageNotLoaded = false
    /// The windows a citation has loaded looking for its message, and the count before them.
    @State private var citationSearch: (pages: Int, startCount: Int)?
    @State private var citationCheckedEarlier = false
    @State private var citationEarlierFetchInFlight = false
    @State private var citationEarlierTask: Task<Void, Never>?
    /// What the transcript's tables are drawn at, which decides how much of one is drawn.
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @Environment(\.legibilityWeight) private var legibilityWeight
    /// Notes whose passages are set apart: in the sheet, and after a jump while the chip
    /// has focus.
    @State private var emphasized: Set<Int> = []
    @State private var composerFocus = false
    /// The ProductConversation's other unsent drafts, read when the conversation opens and
    /// when its draft's relation becomes known.
    @State private var otherDrafts: [ComposerDraft] = []
    @State private var otherQueued = AppModel.QueuedRows()
    @State private var keyboardShown = false
    /// The other drafts' block's height, which the composer does not grow into.
    @State private var otherDraftsHeight: CGFloat = 0
    /// The earlier contexts read from the Product History, oldest first, once asked for.
    @State private var earlierSegments: [ProductConversationSegment] = []
    @State private var earlierLoaded = 0
    @State private var earlierStatus = EarlierContexts.Status.ready
    @AccessibilityFocusState private var chipFocused: Bool

    var body: some View {
        followingCitations(conversation)
    }

    /// A followed link's message is shown once loaded, or looked for further back.
    private func followingCitations(_ content: some View) -> some View {
        content
            .onChange(of: model.linkedMessage, initial: true) {
                cancelCitationEarlierFetch()
                citationSearch = nil
                citationCheckedEarlier = false
                showLinkedMessage()
            }
            .onChange(of: session.messages.count) { showLinkedMessage() }
            .onChange(of: session.showsLatest) { showLinkedMessage() }
            .onChange(of: session.olderMessages) { showLinkedMessage() }
            .onChange(of: earlierSegments.count) { showLinkedMessage() }
            .onChange(of: earlierStatus) { showLinkedMessage() }
            .alert("Cited message not loaded", isPresented: $citedMessageNotLoaded) {
                Button("OK") {}
            } message: {
                Text(LinkedMessage.earlierThanLoaded)
            }
    }

    private var conversation: some View {
        GeometryReader { proxy in
            screen(availableHeight: proxy.size.height)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .navigationTitle(navigationTitle)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $showsNotes, onDismiss: notesClosed) {
            AnnotationSheet(
                draft: session.draft, isEditable: session.acceptsChatMessage,
                jump: jumpToPassage, emphasized: $emphasized, close: { showsNotes = false })
                .presentationDetents([.medium, .large])
        }
        .sheet(item: $openedDocument) { documentRequest in
            DocumentSheetView(request: documentRequest) { url in
                parentOpenURL(url)
            }
        }
        .environment(\.openURL, OpenURLAction { url in
            if let fileTarget = ConversationFileTarget(url: url) {
                let confirmedRoot = session.showsLatest ? session.conversation?.activeFileRoot : nil
                let unconfirmedReason: String?
                if !session.showsLatest {
                    unconfirmedReason = "Waiting for live server connection to confirm this conversation's active workspace root."
                } else if confirmedRoot == nil {
                    unconfirmedReason = "This conversation does not have an active server workspace root."
                } else {
                    unconfirmedReason = nil
                }
                openedDocument = DocumentSheetRequest(
                    target: fileTarget,
                    activeRoot: confirmedRoot,
                    unconfirmedReason: unconfirmedReason
                )
                return .handled
            }
            if let link = ConversationLink(url: url, serverURL: URL(string: model.serverURLString)),
               case .currentConversationMessage(let messageID) = link.destination {
                let targetRoute = route ?? ConversationRoute(session.conversationId)
                model.linkedMessage = LinkedMessage(
                    route: targetRoute,
                    messageID: messageID,
                    toolCallID: link.toolCallID
                )
                return .handled
            }
            parentOpenURL(url)
            return .handled
        })
        .onChange(of: chipFocused) { _, focused in
            if !focused, !showsNotes { emphasized = [] }
        }
        .alert(
            "Server error",
            isPresented: Binding(
                get: { session.lastErrorToast != nil },
                set: { if !$0 { session.clearErrorToast() } })
        ) {
            Button("OK") { session.clearErrorToast() }
        } message: {
            Text(session.lastErrorToast ?? "")
        }
        .onAppear {
            readOtherDrafts()
            session.start()
            // REQ-IOS-026: whenever a conversation opens, drafts with no relation are looked up.
            model.lookUpDraftRelations()
            readCursor.appeared()
            advanceRead()
        }
        .onChange(of: session.draft.relation) { readOtherDrafts() }
        // Another row's draft learned its relation, by a lookup or a list.
        .onChange(of: DraftRelations.shared.version) { readOtherDrafts() }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in
            keyboardShown = true
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
            keyboardShown = false
        }
        .onDisappear {
            cancelCitationEarlierFetch()
            readCursor.disappeared()
            session.closeView()
            Task { await session.draft.saveNow() }
        }
        .onChange(of: model.notificationOpens[session.conversationId]) {
            readCursor.reopened()
            advanceRead()
        }
        .onChange(of: session.showsLatest) { advanceRead() }
        .onChange(of: model.listStore.serverAggregateId(forTranscriptRowId: session.conversationId)) { advanceRead() }
        .onChange(of: session.messages.last?.message_id) { advanceRead() }
        .onChange(of: scenePhase) {
            if scenePhase == .active {
                advanceRead()
            } else {
                readCursor.stop()
                Task { await session.draft.saveNow() }
            }
        }
        .onChange(of: model.connectivity.isOnline) { advanceRead() }
    }

    private var noteCount: Int {
        session.draft.annotations.count + (session.draft.submission?.annotations.count ?? 0)
    }

    /// Brings a note's passage into view and closes the sheet, if the passage is drawn.
    private func jumpToPassage(_ anchor: DraftTextAnchor, number: Int) -> PassagePlace {
        let place = session.passagePlace(anchor, MarkdownMetrics(dynamicTypeSize, legibility: legibilityWeight))
        guard place == .drawn else { return place }
        session.revealPassage(anchor)
        // Once the sheet has closed: a Show all sheet may have to open for it.
        pendingJump = session.passageJump(anchor)
        emphasized = [number]
        showsNotes = false
        return .drawn
    }

    /// The message a followed link names, once this transcript has it. Once the
    /// transcript has the server's snapshot without it, older windows are loaded to find it, up
    /// to `LinkedMessage.maxPages` or `maxMessages`; past that the reader is told it is earlier
    /// than what is loaded, and the transcript stays where it opened.
    private func showLinkedMessage() {
        guard let linked = model.linkedMessage,
              linked.route == (route ?? ConversationRoute(session.conversationId))
        else {
            citationSearch = nil
            return
        }
        let place = LinkedMessage.place(linked.messageID, in: session.messages, live: session.showsLatest)
        let search = citationSearch ?? (pages: 0, startCount: session.messages.count)
        switch LinkedMessage.step(
            place, older: session.olderMessages, pagesLoaded: search.pages,
            messagesLoaded: session.messages.count - search.startCount) {
        case .jump:
            model.linkedMessage = nil
            citationSearch = nil
            jump = MarkdownJump(
                messageID: linked.messageID, blockIndex: 0, range: NSRange(location: 0, length: 0),
                toolCallID: linked.toolCallID)
        case .loadOlder:
            // Counted only when a load starts: it is under way at once, so the next look waits.
            if session.startLoadingOlder() {
                citationSearch = (pages: search.pages + 1, startCount: search.startCount)
            }
        case .earlierThanLoaded:
            switch LinkedMessage.earlierContextAction(
                messageID: linked.messageID,
                segments: earlierSegments,
                canLoadEarlierHistory: productConversationId != nil,
                canRevealEarlierRows: !session.olderMessages.available,
                isLoadingEarlier: citationEarlierFetchInFlight || earlierStatus == .loading,
                hasCheckedEarlierHistory: citationCheckedEarlier
            ) {
            case .revealAndJump(let needed, let segmentRowID):
                if earlierLoaded < needed {
                    earlierLoaded = needed
                }
                model.linkedMessage = nil
                citationSearch = nil
                citationCheckedEarlier = false
                citationEarlierFetchInFlight = false
                jump = MarkdownJump(
                    messageID: linked.messageID, blockIndex: 0, range: NSRange(location: 0, length: 0),
                    toolCallID: linked.toolCallID, segmentRowID: segmentRowID)
            case .loadEarlierHistory:
                loadEarlierHistoryForCitation(linked)
            case .wait:
                break
            case .notFound:
                model.linkedMessage = nil
                citationSearch = nil
                citationCheckedEarlier = false
                citationEarlierFetchInFlight = false
                citedMessageNotLoaded = true
            }
        case .wait:
            break
        }
    }

    /// Cancels an in-flight citation-triggered continuation history fetch and resets
    /// `earlierStatus` back to `.ready` if this citation fetch was the one holding `.loading`.
    private func cancelCitationEarlierFetch() {
        citationEarlierTask?.cancel()
        citationEarlierTask = nil
        if citationEarlierFetchInFlight {
            citationEarlierFetchInFlight = false
            if earlierStatus == .loading {
                earlierStatus = .ready
            }
        }
    }

    /// Loads earlier continuation segments from Product History (cached first, then live
    /// server if needed) before concluding that a cited `#message-` anchor is missing.
    private func loadEarlierHistoryForCitation(_ linked: LinkedMessage) {
        guard let productConversationId else {
            citationCheckedEarlier = true
            showLinkedMessage()
            return
        }
        if earlierSegments.isEmpty,
           let cached = model.shownCachedProductHistory(productConversationId: productConversationId),
           let found = EarlierContexts.loaded(from: cached.snapshot.segments, currentRowId: session.conversationId) {
            earlierSegments = found
            earlierStatus = .ready
            citationCheckedEarlier = true
            showLinkedMessage()
            return
        }
        citationEarlierTask?.cancel()
        citationEarlierFetchInFlight = true
        let hadKnownEarlier = earlier.exist
        if hadKnownEarlier { earlierStatus = .loading }
        citationEarlierTask = Task {
            do {
                let history = try await model.loadProductHistory(productConversationId: productConversationId)
                guard !Task.isCancelled else { return }
                if let found = EarlierContexts.loaded(from: history.snapshot.segments, currentRowId: session.conversationId) {
                    earlierSegments = found
                    earlierStatus = .ready
                } else if hadKnownEarlier {
                    earlierStatus = .unavailable
                }
            } catch {
                guard !Task.isCancelled else { return }
                if hadKnownEarlier { earlierStatus = .unavailable }
            }
            guard !Task.isCancelled, model.linkedMessage == linked else { return }
            citationEarlierTask = nil
            citationEarlierFetchInFlight = false
            citationCheckedEarlier = true
            showLinkedMessage()
        }
    }

    /// Focus goes to the chip, or to the composer when no notes are left; the
    /// transcript is not moved.
    private func notesClosed() {
        let jumped = pendingJump != nil
        if let pendingJump {
            jump = pendingJump
            self.pendingJump = nil
        }
        if noteCount > 0 {
            if !jumped { emphasized = [] }
            DispatchQueue.main.async { chipFocused = true }
            // Without VoiceOver the chip never holds focus: the passage is set apart
            // briefly, to show where it is.
            if jumped, !UIAccessibility.isVoiceOverRunning {
                DispatchQueue.main.asyncAfter(deadline: .now() + 2) { if !showsNotes { emphasized = [] } }
            }
        } else {
            emphasized = []
            composerFocus = true
        }
    }

    private func screen(availableHeight: CGFloat) -> some View {
        VStack(spacing: 0) {
            OfflineBanner()
            ConnectionStateBar(session: session)
            TimelineView(.periodic(from: .now, by: 30)) { context in
                if let staleness = cacheAgeNote(at: context.date) {
                    Text(staleness)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 2)
                        .background(.thinMaterial)
                }
            }
            if !session.outbox.persistenceHealthy {
                Label(
                    "Storage write failed — queued messages may not survive a restart",
                    systemImage: "externaldrive.badge.exclamationmark")
                    .font(.caption2)
                    .foregroundStyle(.white)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 4)
                    .background(.red.gradient)
            }
            if session.isHardDeleted {
                ContentUnavailableView {
                    Label("Conversation deleted", systemImage: "trash")
                } description: {
                    Text("It was deleted from another Phoenix client.")
                }
                .frame(maxHeight: .infinity)
            } else if isUncachedOffline {
                ContentUnavailableView {
                    Label("Not cached on this device", systemImage: "icloud.slash")
                } description: {
                    Text("Open this conversation once while connected to read it offline.")
                }
                .frame(maxHeight: .infinity)
                // The other rows' drafts are on this device, whether or not this transcript is.
                OtherDrafts(drafts: otherDrafts, queued: otherQueued, maxHeight: availableHeight * 0.3, collapsed: keyboardShown)
            } else {
                ConversationTranscriptView(
                    messages: session.messages,
                    toolIndex: session.toolUseIndex,
                    streamingText: session.streamingText,
                    streamingRequestId: session.streamingRequestId,
                    outboxSession: session,
                    streamStartSequence: session.streamStartSequence,
                    jump: jump,
                    onJumpFailed: { failed in
                        Task { @MainActor in
                            if jump?.token == failed.token {
                                jump = nil
                                citedMessageNotLoaded = true
                            }
                        }
                    },
                    earlier: earlier,
                    loadEarlier: loadEarlierContext,
                    older: session.olderMessages,
                    loadOlder: { [session] in Task { await session.loadOlder() } })
                    .environment(\.markdownNotes, session.acceptsChatMessage ? { [session] request in
                        switch request {
                        case .add(let selection):
                            if !session.startNote(on: selection) {
                                AccessibilityNotification.Announcement("Add or discard the open note first").post()
                            }
                        case .follow(let selection):
                            session.followSelection(selection)
                        case .cleared(let messageID, let blockIndex):
                            session.draft.selectionCleared(messageID: messageID, blockIndex: Int(blockIndex))
                        }
                    } : nil)
                    .environment(\.markdownAnnotationMarks, session.annotationMarks)
                    .environment(\.markdownEmphasized, emphasized)
                    .environment(\.questionSettlements, session.questionSettlements)
                StateDetailView(session: session, availableHeight: availableHeight)
                if session.acceptsChatMessage, let unfinished = session.draft.unfinishedNote {
                    NoteDock(draft: session.draft, unfinished: unfinished)
                }
                if noteCount > 0 {
                    HStack {
                        AnnotationChip(count: noteCount) { showsNotes = true }
                            .accessibilityFocused($chipFocused)
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 12)
                    .background(.bar)
                }
                OtherDrafts(drafts: otherDrafts, queued: otherQueued, maxHeight: availableHeight * 0.3, collapsed: keyboardShown)
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { otherDraftsHeight = $0 }
                // The field grows into what the drafts above it leave.
                ComposerView(
                    session: session, draft: session.draft, focusRequest: $composerFocus,
                    availableHeight: availableHeight - otherDraftsHeight)
            }
        }
    }

    /// The earlier contexts as the transcript offers them. That there are any is known
    /// from the row's chain root; which they are, once the Product History is read.
    private var earlier: EarlierContexts {
        EarlierContexts(
            segments: earlierSegments,
            exist: !earlierSegments.isEmpty
                || EarlierContexts.exist(listRow: listRow, currentRowId: session.conversationId, history: nil),
            loaded: earlierLoaded, status: earlierStatus, currentRowId: session.conversationId)
    }

    private var productConversationId: String? {
        model.listStore.serverAggregateId(forTranscriptRowId: session.conversationId)
            ?? session.conversation?.product_conversation_id
    }

    /// The conversation's list row, which says whether it was continued.
    private var listRow: Conversation? {
        let aggregate = productConversationId
        let rowId = session.conversationId
        return model.listStore.conversations.first { row in
            aggregate.map { row.aggregateIdentity == $0 } ?? (row.transcriptRowIdentity == rowId)
        }
    }

    /// Shows the next earlier context: from what is read, or else from the Product
    /// History, the cached one first (43012).
    private func loadEarlierContext() {
        if earlierLoaded < earlierSegments.count {
            earlierLoaded += 1
            return
        }
        guard earlierStatus != .loading else { return }
        guard let productConversationId else {
            earlierStatus = .unavailable
            return
        }
        // Earlier contexts do not change: the cached Product History holds them when it
        // has the live row.
        if earlierSegments.isEmpty,
           let cached = model.shownCachedProductHistory(productConversationId: productConversationId),
           let found = EarlierContexts.loaded(from: cached.snapshot.segments, currentRowId: session.conversationId) {
            earlierSegments = found
            earlierStatus = .ready
            earlierLoaded += 1
            return
        }
        earlierStatus = .loading
        Task {
            do {
                let history = try await model.loadProductHistory(productConversationId: productConversationId)
                // A history from before this row's continuation (offline, cached) has none.
                guard let found = EarlierContexts.loaded(from: history.snapshot.segments, currentRowId: session.conversationId) else {
                    earlierStatus = .unavailable
                    return
                }
                earlierSegments = found
                earlierStatus = .ready
                if earlierLoaded < earlierSegments.count { earlierLoaded += 1 }
            } catch {
                earlierStatus = .unavailable
            }
        }
    }

    private func readOtherDrafts() {
        let product = session.draft.relation?.product_conversation_id
        otherDrafts = product.map { ComposerDraft.others(in: $0, excluding: session.conversationId) } ?? []
        otherQueued = product.map { model.otherQueuedRows(of: $0, excluding: session.conversationId) } ?? AppModel.QueuedRows()
    }

    private func advanceRead() {
        guard scenePhase == .active, session.showsLatest else { return }
        readCursor.trigger(rowId: session.conversationId) { [model, session] advance in
            await model.advanceRead(
                viewing: session.conversationId, advance: advance, showsLatest: { session.showsLatest })
        }
    }

    var navigationTitle: String {
        Self.navigationTitle(
            for: session.conversation,
            sessionId: session.conversationId,
            coordinatorConversationId: model.coordinatorConversationId)
    }

    static func navigationTitle(
        for conversation: Conversation?, sessionId: String, coordinatorConversationId: String?
    ) -> String {
        if coordinatorConversationId == sessionId { return "Ember" }
        guard let conversation else { return "Conversation" }
        return conversation.isCoordinator ? "Ember" : conversation.displayTitle
    }

    /// Cache-age note while disconnected (REQ-IOS-001): only shown when
    /// the snapshot is meaningfully stale, mirroring the list's threshold.
    private func cacheAgeNote(at now: Date) -> String? {
        let serverUnavailable: Bool
        if case .waitingToRetry = session.connection {
            serverUnavailable = true
        } else {
            serverUnavailable = false
        }
        guard (!model.connectivity.isOnline || serverUnavailable),
              session.connection != .live,
              let syncedAt = session.snapshotSyncedAt,
              now.timeIntervalSince(syncedAt) > 120
        else { return nil }
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .abbreviated
        let rel = formatter.localizedString(for: syncedAt, relativeTo: now)
        return "Cached \(rel)"
    }

    /// Offline with nothing cached and nothing queued: an empty transcript
    /// would read as data loss — name the actual situation instead.
    private var isUncachedOffline: Bool {
        !model.connectivity.isOnline
            && session.conversation == nil
            && session.messages.isEmpty
            && session.outbox.visibleEntries.isEmpty
    }

}

/// The conversation's transcript: a UIKit collection view (ADR-370).
struct ConversationTranscriptView: View {
    let messages: [Message]
    let toolIndex: [String: ToolUseRef]
    let streamingText: String
    var streamingRequestId: String?
    var outboxSession: ConversationSession?
    /// While a reply streams: the sequence of its first token.
    var streamStartSequence: Int64?
    /// A passage to bring into view: its message's row is brought in here, and the
    /// passage's text centres it.
    var jump: MarkdownJump?
    var onJumpFailed: (MarkdownJump) -> Void = { _ in }
    /// The earlier contexts offered above the live one, and what loads the next.
    var earlier = EarlierContexts.none
    var loadEarlier: () -> Void = {}
    /// The live transcript's messages before its first loaded one, and what loads them.
    var older = OlderMessages.none
    var loadOlder: () -> Void = {}

    enum Seen {
        /// What arrives moves the view to it unless VoiceOver runs: its reader moves
        /// without a gesture, which would not stop the follow. It is told instead.
        static var followMoves: Bool {
            #if DEBUG
            if let voiceOverRunningForTesting { return !voiceOverRunningForTesting }
            #endif
            return !UIAccessibility.isVoiceOverRunning
        }

        #if DEBUG
        static var voiceOverRunningForTesting: Bool?
        #endif
    }

    /// REQ-IOS-028: while a reply streams, a message that arrived after it started,
    /// which does not end it, is drawn below it, so that nothing is inserted above a
    /// reader inside it. Once the reply ends, every message is in sequence order.
    static func rows(
        _ messages: [Message], streaming: Bool, startedAfter start: Int64?
    ) -> (above: [Message], below: [Message]) {
        guard streaming, let start else { return (messages, []) }
        return (messages.filter { $0.sequence_id <= start }, messages.filter { $0.sequence_id > start })
    }

    #if DEBUG
    static var replyEndFollowsForTesting = 0
    #endif

    var body: some View {
        CollectionTranscript(
            messages: messages, toolIndex: toolIndex, streamingText: streamingText,
            streamingRequestId: streamingRequestId, outboxSession: outboxSession,
            streamStartSequence: streamStartSequence, jump: jump, onJumpFailed: onJumpFailed,
            earlier: earlier, loadEarlier: loadEarlier,
            older: older, loadOlder: loadOlder)
    }
}

/// Inline connection state, shown only when not live — quiet when healthy.
struct ConnectionStateBar: View {
    let session: ConversationSession

    var body: some View {
        ConnectionStateBody(
            connection: session.connection, isUnavailable: session.isUnavailable, onRetry: session.reconnectNow)
    }
}

struct ConnectionStateBody: View {
    let connection: ConversationSession.ConnectionState
    var isUnavailable = false
    var onRetry: () -> Void = {}
    @State private var connectingIsSlow = false

    var body: some View {
        switch connection {
        case .live, .idle:
            EmptyView()
        case .connecting:
            // Not a Group: what follows is the container's, and stays when its content changes.
            VStack(spacing: 0) {
                if connectingIsSlow {
                    retryButton("Connecting…", label: "Connecting")
                } else {
                    bar { Text("Connecting…") }
                }
            }
            .task {
                try? await Task.sleep(for: .seconds(10))
                connectingIsSlow = !Task.isCancelled
            }
            .onDisappear { connectingIsSlow = false }
        case .offline:
            EmptyView()
        case .waitingToRetry:
            if isUnavailable {
                retryButton("Chat unavailable on the server — trying again…", label: "Chat unavailable on the server, trying again")
            } else {
                retryButton("Connection lost — reconnecting…", label: "Connection lost, reconnecting")
            }
        }
    }

    private func retryButton(_ text: String, label: String) -> some View {
        Button(action: onRetry) {
            bar { Text(text + "  ") + Text(Image(systemName: "arrow.clockwise")) }
                .contentShape(Rectangle().inset(by: -12))
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
        .accessibilityHint("Tries again now")
    }

    private func bar(@ViewBuilder _ content: () -> Text) -> some View {
        content()
            .font(.caption2)
            .foregroundStyle(.orange)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 3)
            .background(.thinMaterial)
    }
}

/// Queued/failed local messages rendered after authoritative history, per
/// the union-without-duplicates rule: entries disappear the moment the
/// server's copy of the same message_id lands.
struct OutboxSection: View {
    let session: ConversationSession

    var body: some View {
        ForEach(session.outbox.visibleEntries) { entry in
            OutboxEntryView(entry: entry, session: session)
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("message.outbox")
    }
}

struct OutboxEntryView: View {
    let entry: OutboxEntry
    let session: ConversationSession

    var body: some View {
        OutboxEntryBody(
            entry: entry,
            withheldReason: session.withheldReason(for: entry),
            onRetry: { session.retryEntry(entry.localId) },
            onDiscard: { Task { await session.dismissEntry(entry.localId) } },
            onWithdraw: session.canWithdrawSteering
                ? { Task { await session.withdrawSteering(entry.localId) } } : nil,
            withdrawing: session.withdrawing.contains(entry.localId))
    }
}

struct OutboxEntryBody: View {
    let entry: OutboxEntry
    var withheldReason: String? = nil
    let onRetry: () -> Void
    let onDiscard: () -> Void
    /// Takes a message queued for after the current turn out of the queue; nil where
    /// that cannot be done now (offline).
    var onWithdraw: (() -> Void)? = nil
    var withdrawing = false

    var body: some View {
        VStack(alignment: .trailing, spacing: 3) {
            HStack {
                Spacer(minLength: 40)
                VStack(alignment: .trailing, spacing: 4) {
                    if !entry.text.isEmpty {
                        Text(entry.text)
                            .font(.body)
                    }
                    if !entry.images.isEmpty {
                        Label(
                            "\(entry.images.count) image\(entry.images.count == 1 ? "" : "s") attached",
                            systemImage: "photo")
                            .font(.caption2)
                    }
                }
                .padding(10)
                .background(bubbleColor)
                .foregroundStyle(.white)
                .clipShape(RoundedRectangle(cornerRadius: 12))
            }
            statusLine
        }
    }

    private var bubbleColor: Color {
        switch entry.status {
        case .failed, .recoverableInconsistency: return .red.opacity(0.75)
        default: return .accentColor.opacity(0.65)
        }
    }

    @ViewBuilder
    private var statusLine: some View {
        switch entry.status {
        case .pending:
            Label(
                entry.acceptedByServer ? "Sent — awaiting confirmation" : withheldReason ?? "Queued — will send",
                systemImage: entry.acceptedByServer ? "checkmark.circle" : "clock")
                .font(.caption2)
                .foregroundStyle(.secondary)
        case .steeringQueued:
            HStack(spacing: 12) {
                Label("Queued for after current turn", systemImage: "text.append")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                if withdrawing {
                    ProgressView().controlSize(.mini)
                } else if let onWithdraw {
                    Button(action: onWithdraw) {
                        Text("Withdraw")
                            .font(.caption.bold())
                            .frame(minHeight: 44)
                            .contentShape(Rectangle())
                    }
                        .accessibilityHint("Takes it out of the queue; it is not sent")
                        .accessibilityIdentifier("outbox.withdraw")
                }
            }
        case .failed, .recoverableInconsistency:
            HStack(spacing: 12) {
                if let err = entry.lastError {
                    Text(err)
                        .font(.caption2)
                        .foregroundStyle(.red)
                        .lineLimit(1)
                }
                Button("Retry", action: onRetry)
                    .font(.caption.bold())
                Button("Discard", role: .destructive, action: onDiscard)
                .font(.caption)
            }
        case .reconciled, .dismissed:
            EmptyView()
        }
    }
}
