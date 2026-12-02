import SwiftUI

/// One conversation: cached history + live SSE updates + outbox chips +
/// composer. Fully readable offline; sends queue while disconnected.
struct ConversationView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.scenePhase) private var scenePhase
    let session: ConversationSession

    @State private var draft = ""
    @State private var readCursor = ReadCursor()

    var body: some View {
        GeometryReader { proxy in
            screen(availableHeight: proxy.size.height)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .navigationTitle(navigationTitle)
        .navigationBarTitleDisplayMode(.inline)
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
            readCursor.appeared()
            advanceRead()
        }
        .onDisappear {
            readCursor.disappeared()
            session.closeView()
        }
        .onChange(of: model.notificationOpens[session.conversationId]) {
            readCursor.reopened()
            advanceRead()
        }
        .onChange(of: session.showsLatest) { advanceRead() }
        .onChange(of: model.listStore.serverAggregateId(forTranscriptRowId: session.conversationId)) { advanceRead() }
        .onChange(of: session.messages.last?.message_id) { advanceRead() }
        .onChange(of: scenePhase) {
            if scenePhase == .active { advanceRead() } else { readCursor.stop() }
        }
        .onChange(of: model.connectivity.isOnline) { advanceRead() }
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
                    outboxSession: session)
                StateDetailView(session: session, availableHeight: availableHeight)
                ComposerView(session: session, draft: $draft)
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

    /// Both heights, so that what is decided from one never pairs it with an old other.
    struct Measured: Equatable {
        var queue: CGFloat = 0
        var viewport: CGFloat = 0
    }

    @State private var queueHeight: CGFloat = 0
    /// The view's height as the bubble last drew it. Not state: writing state from the
    /// geometry of the scroll view, as it shrinks for the keyboard, left the next growth
    /// unfollowed on iOS 26.2 built with the iOS 18.5 SDK.
    @State private var seen = Seen()

    final class Seen { var viewport: CGFloat = 0 }

    private var measured: Measured { Measured(queue: queueHeight, viewport: seen.viewport) }
    /// Set for the rest of a reply once its queue is too tall to be kept in view.
    @State private var followsReplyEnd = false

    private var queuedIds: [String] {
        outboxSession?.outbox.visibleEntries.map(\.localId) ?? []
    }

    /// The end of the transcript is followed while what is queued takes at most half
    /// the view; past that, only the reply's end, so that a tall queue is not scrolled
    /// past it.
    /// Before the view is measured, the end.
    static func followsEnd(_ measured: Measured) -> Bool {
        measured.viewport <= 0 || measured.queue <= measured.viewport / 2
    }

    /// Only a queue that grows sets it: a view that becomes smaller, by rotation or
    /// the keyboard, may become larger again.
    static func latches(from old: Measured, to new: Measured) -> Bool {
        new.queue > old.queue && !followsEnd(new)
    }

    private var followsEnd: Bool { !followsReplyEnd && Self.followsEnd(measured) }

    private static let spacing: CGFloat = 10

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: Self.spacing) {
                    ForEach(messages) { message in
                        MessageView(message: message, toolIndex: toolIndex)
                            .id(message.message_id)
                    }
                    if !streamingText.isEmpty {
                        StreamingBubble(
                            text: streamingText, requestID: streamingRequestId,
                            follow: { proxy.scrollTo(followsEnd ? "bottom" : "streaming", anchor: .bottom) },
                            trailing: followsEnd && !queuedIds.isEmpty ? queueHeight + Self.spacing : 0,
                            drawn: { [seen] viewport in seen.viewport = viewport })
                        .id("streaming")
                    }
                    if let outboxSession, !queuedIds.isEmpty {
                        VStack(alignment: .leading, spacing: Self.spacing) {
                            OutboxSection(session: outboxSession)
                        }
                        .background(GeometryReader { geometry in
                            Color.clear.onChange(of: geometry.size.height, initial: true) { queueHeight = $1 }
                        })
                    }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
            }
            .defaultScrollAnchor(.bottom)
            .onChange(of: queueHeight) { old, new in
                let viewport = seen.viewport
                if !streamingText.isEmpty, Self.latches(
                    from: Measured(queue: old, viewport: viewport), to: Measured(queue: new, viewport: viewport))
                {
                    followsReplyEnd = true
                }
            }
            .onChange(of: messages.count) {
                withAnimation(.easeOut(duration: 0.2)) {
                    proxy.scrollTo("bottom", anchor: .bottom)
                }
            }
            // Entries are made on this device only, so a new last one was just sent.
            .onChange(of: queuedIds) { old, new in
                // Off the screen it keeps the height it was drawn with; empty, it has none.
                if new.isEmpty { queueHeight = 0 }
                if let sent = new.last, !old.contains(sent) {
                    proxy.scrollTo("bottom", anchor: .bottom)
                }
            }
            // The bubble itself follows what is drawn after this.
            .onChange(of: streamingText.isEmpty) {
                followsReplyEnd = false
                proxy.scrollTo("bottom", anchor: .bottom)
            }
        }
        .accessibilityIdentifier("conversation.transcript")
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
            onRetry: { session.retryEntry(entry.localId) },
            onDiscard: { Task { await session.dismissEntry(entry.localId) } })
    }
}

struct OutboxEntryBody: View {
    let entry: OutboxEntry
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
                entry.acceptedByServer ? "Sent — awaiting confirmation" : "Queued — will send",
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
