import SwiftUI

/// One conversation: cached history + live SSE updates + outbox chips +
/// composer. Fully readable offline; sends queue while disconnected.
struct ConversationView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.scenePhase) private var scenePhase
    let session: ConversationSession

    @State private var readCursor = ReadCursor()
    @State private var showsNotes = false
    @State private var jump: MarkdownJump?
    @State private var pendingJump: MarkdownJump?
    /// What the transcript's tables are drawn at, which decides how much of one is drawn.
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @Environment(\.legibilityWeight) private var legibilityWeight
    /// Notes whose passages are set apart: in the sheet, and after a jump while the chip
    /// has focus.
    @State private var emphasized: Set<Int> = []
    @State private var composerFocus = false
    @AccessibilityFocusState private var chipFocused: Bool

    var body: some View {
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
            session.start()
            ScrollMeter.shared.conversation = session.conversationId
            readCursor.appeared()
            advanceRead()
        }
        .onDisappear {
            ScrollMeter.shared.transcriptGone()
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
        pendingJump = MarkdownJump(
            messageID: anchor.message_id, blockIndex: anchor.block_index,
            range: NSRange(location: anchor.utf16_start, length: anchor.utf16_end - anchor.utf16_start))
        emphasized = [number]
        showsNotes = false
        return .drawn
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
            } else {
                ConversationTranscriptView(
                    messages: session.messages,
                    toolIndex: session.toolUseIndex,
                    streamingText: session.streamingText,
                    streamingRequestId: session.streamingRequestId,
                    outboxSession: session,
                    streamStartSequence: session.streamStartSequence,
                    jump: jump)
                    .environment(\.markdownAddNote, session.acceptsChatMessage ? { [session] in
                        if !session.startNote(on: $0) {
                            AccessibilityNotification.Announcement("Add or discard the open note first").post()
                        }
                    } : nil)
                    .environment(\.markdownAnnotationMarks, session.draft.annotationMarks)
                    .environment(\.markdownEmphasized, emphasized)
                    .environment(\.markdownJump, jump)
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
                ComposerView(session: session, draft: session.draft, focusRequest: $composerFocus)
            }
        }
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

    @Environment(\.dynamicTypeSize) private var textSize
    @AppStorage(CompactToolActivity.key) private var compactToolActivity = CompactToolActivity.defaultOn
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var queueHeight: CGFloat = 0
    /// Something arrived below while the reader reads (REQ-IOS-028).
    @State private var newBelow = false
    /// Set for the rest of a reply once its queue is too tall to be kept in view. State,
    /// passed to the bubble, and outside `TranscriptScroll` on purpose (ADR-351): the
    /// bubble drawn again when it is set keeps the lazy stack's height estimate in step,
    /// and without that redraw a later correction of the estimate moves a reader.
    @State private var followsReplyEnd = false
    /// What follows the tail. Not state: nothing is drawn from it, and writing state
    /// from the scroll view's geometry, as the keyboard shrinks it, left the next growth
    /// unfollowed on iOS 26.2 built with the iOS 18.5 SDK.
    @State private var seen = Seen()
    /// What the reader opened in the rows, kept while the transcript is shown.
    @State private var rowState = TranscriptRowState()
    /// The streaming reply's parse.
    @State private var replyStream = MarkdownStream()
    /// The container this transcript was opened with: a change in Settings applies to
    /// conversations opened after it.
    @State private var usesCollection = TranscriptContainer.usesCollection

    @MainActor
    final class Seen {
        var scroll = TranscriptScroll()
        let bridge = TranscriptScrollBridge()
        var proxy: ScrollViewProxy?
        /// As the bubble last drew: the view's height, where its end is in the content,
        /// and whether what is queued is kept in view with it.
        var viewport: CGFloat = 0
        var replyEnd: CGFloat?
        var withQueue = true

        var target: TranscriptScroll.Target? { scroll.target(withQueue: withQueue) }

        /// How far the end of what is followed, or would be, is below the view's bottom edge.
        var targetBelow: CGFloat {
            if !withQueue, let replyEnd { bridge.below(contentY: replyEnd) } else { bridge.endBelow }
        }

        func show(_ target: TranscriptScroll.Target) {
            proxy?.scrollTo(target == .end ? "bottom" : "streaming", anchor: .bottom)
        }

        /// The reply's end at the bottom edge. A scroll to the bubble that also corrects
        /// the lazy stack's estimate of the rows above it lands at the content's end, so
        /// once that layout is done the offset is set from where the bubble was drawn. Set
        /// during the layout, the offset is put back by it.
        func showReplyEnd() {
            #if DEBUG
            ConversationTranscriptView.replyEndFollowsForTesting += 1
            #endif
            show(.replyEnd)
            RunLoop.main.perform { [self] in
                guard let view = bridge.view, let replyEnd, !bridge.isMovedByReader,
                      scroll.target(withQueue: withQueue) == .replyEnd
                else { return }
                let below = bridge.below(contentY: replyEnd)
                guard abs(below) > 1 else { return }
                #if DEBUG
                ConversationTranscriptView.replyEndCorrectionsForTesting += 1
                #endif
                view.contentOffset.y += below
            }
        }

        /// The transcript's end, by this transcript: the reader follows it from here.
        func showEnd() {
            scroll.apply(.shownEnd)
            show(.end)
        }

        func keepTail() {
            guard let target, !bridge.isMovedByReader, Self.followMoves else { return }
            if target == .replyEnd { showReplyEnd() } else { show(target) }
        }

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

    private var queuedIds: [String] {
        outboxSession?.outbox.visibleEntries.map(\.localId) ?? []
    }

    private static let spacing: CGFloat = 10

    #if DEBUG
    static var replyEndFollowsForTesting = 0
    static var replyEndCorrectionsForTesting = 0
    #endif
    /// The "New messages" control's height with the space below it.
    private static let offerHeight: CGFloat = 52

    var body: some View {
        if usesCollection {
            CollectionTranscript(
                messages: messages, toolIndex: toolIndex, streamingText: streamingText,
                streamingRequestId: streamingRequestId, outboxSession: outboxSession,
                streamStartSequence: streamStartSequence, jump: jump)
        } else {
            lazyStackBody
        }
    }

    private var lazyStackBody: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: Self.spacing) {
                    let rows = Self.rows(messages, streaming: !streamingText.isEmpty, startedAfter: streamStartSequence)
                    ForEach(TranscriptUnit.build(rows.above, compact: compactToolActivity)) { unit in
                        switch unit {
                        case .message(let message):
                            MessageView(message: message, toolIndex: toolIndex)
                                .id(unit.id)
                        case .toolRun(let run):
                            ToolRunRow(run: run, toolIndex: toolIndex)
                                .id(unit.id)
                        case .agentTurn(let turn):
                            AgentTurnRow(turn: turn, toolIndex: toolIndex)
                                .id(unit.id)
                        }
                    }
                    if !streamingText.isEmpty {
                        StreamingBubble(
                            text: streamingText, requestID: streamingRequestId, stream: replyStream,
                            queued: queuedIds.isEmpty && rows.below.isEmpty ? 0 : queueHeight + Self.spacing,
                            followsReplyEnd: followsReplyEnd,
                            target: { [seen] withQueue in seen.scroll.target(withQueue: withQueue) },
                            // Not under the reader's finger, nor while a flick coasts: where
                            // it ends decides.
                            follow: { [seen] target in
                                guard !seen.bridge.isMovedByReader, Seen.followMoves else { return }
                                if target == .replyEnd { seen.showReplyEnd() } else { seen.show(target) }
                            },
                            drawn: { [seen] viewport, below, withQueue in
                                seen.viewport = viewport
                                seen.replyEnd = seen.bridge.contentY(below: below)
                                seen.withQueue = withQueue
                            })
                        .id("streaming")
                    }
                    // Below the reply: what arrived during it, then what is queued. Measured
                    // together, as what follows it.
                    if !rows.below.isEmpty || (outboxSession != nil && !queuedIds.isEmpty) {
                        VStack(alignment: .leading, spacing: Self.spacing) {
                            ForEach(rows.below) { message in
                                MessageView(message: message, toolIndex: toolIndex)
                                    .id(message.message_id)
                            }
                            if let outboxSession, !queuedIds.isEmpty { OutboxSection(session: outboxSession) }
                        }
                        .background(GeometryReader { geometry in
                            Color.clear.onChange(of: geometry.size.height, initial: true) { queueHeight = $1 }
                        })
                    }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .environment(rowState)
                .background(TranscriptScrollFinder(bridge: seen.bridge))
            }
            // On the scroll view only: on the reader, it would name the control over it too.
            .accessibilityIdentifier("conversation.transcript")
            .defaultScrollAnchor(.bottom)
            .scrollDismissesKeyboard(.interactively)
            .overlay(alignment: .bottom) {
                if newBelow {
                    Button {
                        newBelow = false
                        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.2)) { seen.showEnd() }
                    } label: {
                        Label("New messages", systemImage: "arrow.down")
                            .font(.footnote.weight(.semibold))
                            .padding(.horizontal, 14)
                            .frame(minHeight: Self.offerHeight - 8)
                            .background(.regularMaterial, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .padding(.bottom, 8)
                    .transition(reduceMotion ? .identity : .opacity)
                    .accessibilityIdentifier("transcript.newMessages")
                }
            }
            // Room for the control below the last entry, so that it covers nothing.
            .contentMargins(.bottom, newBelow ? Self.offerHeight : 0, for: .scrollContent)
            .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: newBelow)
            .onChange(of: newBelow) { _, shown in
                if shown { AccessibilityNotification.Announcement("New messages below").post() }
            }
            .onAppear {
                seen.proxy = proxy
                // Drawn at its end from the first layout: once that is done, a move to the
                // top is the reader's.
                if !messages.isEmpty { DispatchQueue.main.async { [seen] in seen.bridge.showedEnd() } }
                let newBelow = $newBelow
                seen.bridge.scrolling = { moving in
                    if moving {
                        ScrollMeter.shared.began(.stack)
                    } else {
                        ScrollMeter.shared.ended(.stack)
                    }
                }
                seen.bridge.reader = { [weak seen] event in
                    guard let seen else { return }
                    let wasFollowing = seen.scroll.mode == .following
                    seen.scroll.apply(event)
                    guard seen.scroll.mode == .following else { return }
                    if newBelow.wrappedValue { newBelow.wrappedValue = false }
                    // A gesture that never left the tail: what grew meanwhile is shown at
                    // once, though the reply may not grow again for a while. Where nothing
                    // grew, the reader's place within the tail is kept.
                    if case .readerLetGo = event,
                       TranscriptScroll.showsAfterLetGo(wasFollowing: wasFollowing, laidOutDuringGesture: seen.bridge.laidOutDuringGesture) {
                        seen.keepTail()
                    }
                }
                seen.bridge.targetBelow = { [weak seen] in seen?.targetBelow ?? 0 }
                // Rows are laid out again at another width: rotation, or a window that
                // changed size. What the follower saw is kept after it.
                seen.bridge.widthChanged = { [weak seen] in DispatchQueue.main.async { seen?.keepTail() } }
            }
            .onChange(of: textSize) { DispatchQueue.main.async { [weak seen] in seen?.keepTail() } }
            // Only a queue that grows sets it: a view that becomes smaller, by rotation or
            // the keyboard, may become larger again.
            .onChange(of: queueHeight) { old, new in
                if TranscriptScroll.latchesReplyEnd(
                    belowGrewFrom: old, to: new, viewport: seen.viewport, streaming: !streamingText.isEmpty) {
                    followsReplyEnd = true
                }
            }
            .onChange(of: messages.count) { old, new in
                guard new > old else { return }
                arrived(animated: true)
                // The first page, shown at its end once it is laid out.
                if old == 0 { DispatchQueue.main.async { [seen] in seen.bridge.showedEnd() } }
            }
            // The reader asked for a passage: they read there, and are not followed away.
            .onChange(of: jump?.token) {
                guard let jump else { return }
                seen.scroll.apply(.readerSettled(atTail: false))
                newBelow = false
                // A passage inside a collapsed run of tool activity: the run is opened.
                let units = TranscriptUnit.build(messages, compact: compactToolActivity)
                let unit = units.first { $0.contains(jump.messageID) }
                if case .toolRun(let run) = unit { MachineInputExpansion.shared.open(run.id) }
                proxy.scrollTo(unit?.id ?? jump.messageID, anchor: .center)
            }
            // Entries are made on this device only, so a new last one was just sent.
            .onChange(of: queuedIds) { old, new in
                // Off the screen it keeps the height it was drawn with; empty, it has none.
                if new.isEmpty, Self.rows(messages, streaming: !streamingText.isEmpty, startedAfter: streamStartSequence).below.isEmpty {
                    queueHeight = 0
                }
                if let sent = new.last, !old.contains(sent) {
                    newBelow = false
                    seen.showEnd()
                }
            }
            // The bubble itself follows what is drawn after this.
            .onChange(of: streamingText.isEmpty) {
                followsReplyEnd = false
                // What arrived during the reply is now above it: with nothing queued, there
                // is nothing below to measure.
                if queuedIds.isEmpty { queueHeight = 0 }
                seen.replyEnd = nil
                seen.withQueue = true
                arrived(animated: false)
            }
        }
    }

    /// A reply or a message arrived: a follower is shown it, a reader is told of it.
    private func arrived(animated: Bool) {
        if seen.scroll.mode == .following, Seen.followMoves {
            // Not animated under the reader's finger.
            let animates = animated && !reduceMotion && !seen.bridge.isTracking
            guard !streamingText.isEmpty else {
                withAnimation(animates ? .easeOut(duration: 0.2) : nil) { seen.showEnd() }
                return
            }
            // During a reply it is drawn below the reply, with what is queued: once it is
            // measured, what is followed is shown, the reply's end if all that below it is
            // too tall to be kept in view with it.
            DispatchQueue.main.async { [seen] in
                DispatchQueue.main.async {
                    // A reader who moved meanwhile reads, and is not taken back.
                    guard seen.scroll.mode == .following, !seen.bridge.isMovedByReader else { return }
                    if !TranscriptScroll.queueFits(queue: queueHeight, viewport: seen.viewport) {
                        followsReplyEnd = true
                        seen.withQueue = false
                    }
                    withAnimation(animates ? .easeOut(duration: 0.2) : nil) {
                        seen.show(seen.withQueue ? .end : .replyEnd)
                    }
                }
            }
        } else {
            newBelow = true
        }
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
            onDiscard: { Task { await session.dismissEntry(entry.localId) } })
    }
}

struct OutboxEntryBody: View {
    let entry: OutboxEntry
    var withheldReason: String? = nil
    let onRetry: () -> Void
    let onDiscard: () -> Void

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
            Label("Queued for after current turn", systemImage: "text.append")
                .font(.caption2)
                .foregroundStyle(.secondary)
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

extension ComposerDraft {
    /// The passages to draw as annotated: the draft's annotations and those of its
    /// unresolved submission.
    var annotationMarks: [MarkdownAnnotationMark] {
        (annotations + (submission?.annotations ?? [])).map {
            MarkdownAnnotationMark(
                messageID: $0.anchor.message_id, blockIndex: $0.anchor.block_index,
                range: NSRange(location: $0.anchor.utf16_start, length: $0.anchor.utf16_end - $0.anchor.utf16_start),
                number: $0.number, note: $0.note, quotation: $0.anchor.quotation)
        }
    }
}
