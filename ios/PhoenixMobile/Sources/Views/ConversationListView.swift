import SwiftUI
import UIKit

/// Conversation list backed by the disk cache: renders instantly (and fully
/// navigable) with no connectivity; pull-to-refresh or foregrounding
/// refreshes from the server.
struct ConversationListView: View {
    @Environment(AppModel.self) private var model
    @State private var showNewConversation = false
    @State private var hasSavedCreation = false
    @State private var showSettings = false
    @State private var navPath: [ConversationRoute]

    init(path: [String] = []) { _navPath = State(initialValue: path.map { ConversationRoute($0) }) }

    @State private var openingCoordinator = false
    @State private var pendingWebRouteHandoff: WebRouteHandoff?
    @State private var documentUnavailableMessage: String?

    private struct WebRouteHandoff: Identifiable, Equatable {
        let id = UUID()
        let route: String
        let url: URL
    }
    @State private var scope = ListScope.active
    @State private var query = ""
    @State private var renaming: Conversation?
    @State private var renameText = ""

    /// Which conversations the list shows: those open, or those closed (archived).
    enum ListScope: String, CaseIterable, Identifiable {
        case active = "Active"
        case archived = "Archived"
        var id: Self { self }
    }

    /// The rows shown for `scope` and `query`: the ordinary rows in that scope whose
    /// title or slug holds every word of the query, in the list's order.
    static func shownRows(
        _ conversations: [Conversation], coordinatorConversationId: String?, scope: ListScope, query: String
    ) -> [Conversation] {
        let words = query.split(whereSeparator: \.isWhitespace).map(String.init)
        return ordinaryRows(from: conversations, coordinatorConversationId: coordinatorConversationId).filter { row in
            (row.archived == true) == (scope == .archived)
                && words.allSatisfy { word in
                    row.displayTitle.localizedCaseInsensitiveContains(word)
                        || row.displaySlug.localizedCaseInsensitiveContains(word)
                }
        }
    }

    static func ordinaryRows(from conversations: [Conversation], coordinatorConversationId: String?) -> [Conversation] {
        conversations.filter {
            !$0.isCoordinator && $0.transcriptRowIdentity != coordinatorConversationId
        }
    }

    private var coordinatorUnread: ProductConversationUnreadReason? {
        model.listStore.coordinatorReadState?.read_state.unreadReason
    }

    private var emberAccessibilityLabel: String {
        if openingCoordinator { return "Opening Ember, Global coordinator" }
        guard let coordinatorUnread else { return "Open Ember, Global coordinator" }
        return "Open Ember, Global coordinator, " + UnreadDot.label(for: coordinatorUnread)
    }

    var body: some View {
        NavigationStack(path: $navPath) {
            VStack(spacing: 0) {
                OfflineBanner()
                #if DEBUG
                    .onAppear { MainThreadWatchdog.mark("list appear") }
                #endif
                Button {
                    guard !openingCoordinator else { return }
                    openingCoordinator = true
                    Task {
                        defer { openingCoordinator = false }
                        if let id = await model.openCoordinator() {
                            navPath = Self.path(navPath, pushing: ConversationRoute(id))
                        }
                    }
                } label: {
                    HStack(spacing: 10) {
                        Image(systemName: "sparkle")
                            .foregroundStyle(.tint)
                            .frame(width: 32, height: 32)
                            .background(.tint.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Ember").font(.subheadline.weight(coordinatorUnread == nil ? .semibold : .bold))
                            Text("Global coordinator").font(.caption).foregroundStyle(.secondary)
                        }
                        if let coordinatorUnread {
                            UnreadDot(reason: coordinatorUnread)
                        }
                        Spacer()
                        if openingCoordinator { ProgressView().controlSize(.small) }
                        else { Image(systemName: "arrow.right").foregroundStyle(.secondary) }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(emberAccessibilityLabel)
                .accessibilityHint(openingCoordinator ? "Opening the Global coordinator" : (model.connectivity.isOnline || model.coordinatorAvailableOffline ? "Open the Global coordinator" : "Connect to open Ember"))
                .disabled(openingCoordinator || (!model.connectivity.isOnline && !model.coordinatorAvailableOffline))
                .accessibilityIdentifier("conversationList.ember")
                .contextMenu {
                    if let coordinatorId = model.listStore.coordinatorReadState?.product_conversation_id {
                        Button {
                            Task { await model.setUnread(coordinatorUnread == nil, productConversationId: coordinatorId) }
                        } label: {
                            coordinatorUnread == nil
                                ? Label("Mark as Unread", systemImage: "circle.fill")
                                : Label("Mark as Read", systemImage: "circle")
                        }
                        .disabled(!model.connectivity.isOnline)
                    }
                }
                list
            }
            .navigationTitle("Conversations")
            .navigationDestination(for: ConversationRoute.self) { route in
                let conversationId = route.id
                if model.deletedProductHistoryIds.contains(conversationId) {
                    ContentUnavailableView(
                        "Conversation deleted",
                        systemImage: "trash",
                        description: Text("This Product History is no longer available."))
                } else if !route.exactTranscript, let history = model.listStore.conversations.first(where: {
                    $0.archived == true && $0.aggregateIdentity == conversationId
                }) {
                    ProductHistoryView(productConversationId: history.aggregateIdentity)
                        .id(conversationId)
                        .environment(\.conversationRoute, route)
                } else if let session = model.session(for: conversationId) {
                    ConversationView(session: session)
                        .id(conversationId)
                        .environment(\.conversationRoute, route)
                } else {
                    Text("Configure a server first")
                }
            }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        showSettings = true
                    } label: {
                        Image(systemName: "gearshape")
                    }
                    .accessibilityLabel("Settings")
                    .accessibilityIdentifier("conversationList.settings")
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        showNewConversation = true
                    } label: {
                        Image(systemName: "plus")
                            .overlay(alignment: .topTrailing) {
                                if hasSavedCreation {
                                    Circle().fill(.orange).frame(width: 8, height: 8).offset(x: 4, y: -2)
                                }
                            }
                    }
                    .accessibilityLabel(
                        hasSavedCreation ? "New conversation, one is not finished" : "New conversation")
                    .disabled(!model.connectivity.isOnline)
                    .accessibilityIdentifier("conversationList.new")
                }
            }
            .task { hasSavedCreation = ConversationCreation.isSaved }
            .sheet(isPresented: $showNewConversation, onDismiss: {
                hasSavedCreation = ConversationCreation.isSaved
            }) {
                NewConversationView()
            }
            .sheet(isPresented: $showSettings, onDismiss: {
                hasSavedCreation = ConversationCreation.isSaved
            }) {
                SettingsView()
            }
            .confirmationDialog(
                closeConfirmationTitle,
                isPresented: Binding(
                    get: { model.pendingProductCloseConfirmation?.kind != nil },
                    set: { _ in })
            ) {
                Button(closeConfirmationActionTitle, role: closeConfirmationActionRole) {
                    Task { await model.resolvePendingProductCloseConfirmation(confirm: true) }
                }
                .disabled(closeConfirmationActionDisabled)
                Button(closeConfirmationCancelTitle, role: .cancel) {
                    Task { await model.resolvePendingProductCloseConfirmation(confirm: false) }
                }
                .disabled(model.isResolvingPendingProductClose)
            } message: {
                Text(closeConfirmationMessage)
            }
            .alert(
                "Rename Conversation",
                isPresented: Binding(
                    get: { renaming != nil },
                    set: { if !$0 { renaming = nil } })
            ) {
                TextField("Name", text: $renameText)
                    .accessibilityIdentifier("conversationList.rename.name")
                Button("Save") {
                    guard let conversation = renaming else { return }
                    let title = renameText.trimmingCharacters(in: .whitespacesAndNewlines)
                    Task { await model.renameProductConversation(conversation, .title(title)) }
                }
                .disabled(Self.renameTitle(renameText) == nil || !model.connectivity.isOnline)
                Button("Generate Name") {
                    guard let conversation = renaming else { return }
                    Task { await model.renameProductConversation(conversation, .generated) }
                }
                .disabled(!model.connectivity.isOnline)
                Button("Cancel", role: .cancel) {}
            } message: {
                Text("Generate Name names it from its opening message.")
            }
            .alert(
                "Action failed",
                isPresented: Binding(
                    get: { model.lastActionError != nil },
                    set: { if !$0 { model.lastActionError = nil } })
            ) {
                Button("OK") { model.lastActionError = nil }
            } message: {
                Text(model.lastActionError ?? "")
            }
            .task {
                consumePendingNavigation()
            }
            .onChange(of: model.pendingOpenConversationId) {
                consumePendingNavigation()
            }
            .onChange(of: model.continuationToFollow) {
                guard let follow = model.continuationToFollow else { return }
                model.continuationToFollow = nil
                navPath = Self.path(navPath, replacing: follow.from, with: follow.to)
            }
        }
        .environment(\.openURL, OpenURLAction { url in
            let serverURL = URL(string: model.serverURLString)
            if let link = ConversationLink(url: url, serverURL: serverURL) {
                open(link)
                return .handled
            }
            if ConversationFileTarget(url: url) != nil {
                documentUnavailableMessage = "Server workspace documents can only be opened from an active conversation with a confirmed workspace root."
                return .handled
            }
            return ConversationLink.shouldOpenExternally(url) ? .systemAction : .discarded
        })
        .alert(
            "Open on Phoenix Web",
            isPresented: Binding(
                get: { pendingWebRouteHandoff != nil },
                set: { if !$0 { pendingWebRouteHandoff = nil } })
        ) {
            Button("Open in Safari") {
                if let url = pendingWebRouteHandoff?.url {
                    UIApplication.shared.open(url)
                }
                pendingWebRouteHandoff = nil
            }
            Button("Cancel", role: .cancel) {
                pendingWebRouteHandoff = nil
            }
        } message: {
            if let handoff = pendingWebRouteHandoff {
                Text("\"\(handoff.route)\" is only available on the Phoenix web interface. Open \(handoff.url.host ?? "your Phoenix server") in Safari using your browser session? App credentials are not shared.")
            }
        }
        .alert(
            "Document unavailable",
            isPresented: Binding(
                get: { documentUnavailableMessage != nil },
                set: { if !$0 { documentUnavailableMessage = nil } })
        ) {
            Button("OK") { documentUnavailableMessage = nil }
        } message: {
            Text(documentUnavailableMessage ?? "")
        }
    }

    /// A link into Phoenix opens over the conversation it was followed from, so going
    /// back returns there.
    private func open(_ link: ConversationLink) {
        let show = { (route: ConversationRoute) in
            // A view of the same transcript already in the path is gone back to, not
            // opened twice over one session; a history keeps a route of its own.
            let target = Self.route(route, in: navPath, showsHistory: showsHistory)
            if let messageID = link.messageID {
                model.linkedMessage = LinkedMessage(
                    route: target, messageID: messageID, toolCallID: link.toolCallID)
            }
            navPath = Self.path(navPath, following: target)
        }
        switch link.destination {
        case .transcript(let id):
            // That transcript, never a history that shares its id.
            show(ConversationRoute(id, exactTranscript: true))
        case .conversation(let reference):
            Task {
                let target = await model.navigationId(forLinkedConversation: reference)
                show(ConversationRoute(target))
            }
        case .coordinator:
            guard !openingCoordinator else { return }
            openingCoordinator = true
            Task {
                defer { openingCoordinator = false }
                if let id = await model.openCoordinator() { show(ConversationRoute(id)) }
            }
        case .currentConversationMessage(let messageID):
            guard let currentRoute = navPath.last else { return }
            model.linkedMessage = LinkedMessage(
                route: currentRoute,
                messageID: messageID,
                toolCallID: link.toolCallID
            )
        case .webOnlyRoute(let route):
            let serverURL = URL(string: model.serverURLString)
            if let handoffURL = ConversationLink.webHandoffURL(for: route, serverURL: serverURL) {
                pendingWebRouteHandoff = WebRouteHandoff(route: route, url: handoffURL)
            } else {
                documentUnavailableMessage = "\"\(route)\" is only available on the Phoenix web interface, and no valid server URL is configured."
            }
        }
    }

    /// Whether a route opens an archived conversation's history rather than a transcript.
    private func showsHistory(_ route: ConversationRoute) -> Bool {
        !route.exactTranscript
            && model.listStore.conversations.contains { $0.archived == true && $0.aggregateIdentity == route.id }
    }

    /// The route a link opens: a view of the same transcript already in the path, unless
    /// either shows an archived history or an exact citation would downgrade to an unpinned
    /// route that continuation could move off the cited transcript; else the link's own.
    static func route(
        _ route: ConversationRoute, in path: [ConversationRoute], showsHistory: (ConversationRoute) -> Bool
    ) -> ConversationRoute {
        guard !showsHistory(route) else { return route }
        return path.last {
            $0.id == route.id
                && !showsHistory($0)
                && (!route.exactTranscript || $0.exactTranscript)
        } ?? route
    }

    /// A conversation that continued is shown by its continuation, in the same place in the
    /// path. A route to one exact transcript stays on it.
    static func path(
        _ path: [ConversationRoute], replacing from: ConversationRoute, with to: ConversationRoute
    ) -> [ConversationRoute] {
        guard !from.exactTranscript, from != to, let index = path.lastIndex(of: from) else { return path }
        var next = path
        next[index] = to
        return next
    }

    /// A link's conversation already in the path is gone back to; any other is pushed.
    static func path<Route: Equatable>(_ path: [Route], following id: Route) -> [Route] {
        guard let index = path.lastIndex(of: id) else { return path + [id] }
        return Array(path[...index])
    }

    private var closeConfirmationTitle: String {
        switch model.pendingProductCloseConfirmation?.kind {
        case .stopWork: "Stop work and close?"
        case .losses: "Confirm Close losses?"
        case .repair: "Close needs repair"
        case nil: ""
        }
    }

    private var closeConfirmationActionTitle: String {
        switch model.pendingProductCloseConfirmation?.kind {
        case .stopWork: "Stop Work"
        case .losses: "Accept Losses"
        case .repair: "Retry Retirement"
        case nil: "Close"
        }
    }

    private var closeConfirmationActionRole: ButtonRole? {
        model.pendingProductCloseConfirmation?.kind == .repair ? nil : .destructive
    }

    private var closeConfirmationCancelTitle: String {
        model.pendingProductCloseConfirmation?.kind == .repair ? "Not Now" : "Cancel Close"
    }

    private var closeConfirmationActionDisabled: Bool {
        guard !model.isResolvingPendingProductClose else { return true }
        guard let pending = model.pendingProductCloseConfirmation else { return true }
        if pending.kind == .losses {
            return !ProductCloseLossInventory.isComplete(pending.close.losses)
                || pending.close.confirmation_snapshot == nil
        }
        return false
    }

    private var closeConfirmationMessage: String {
        switch model.pendingProductCloseConfirmation?.kind {
        case .stopWork:
            return "This conversation is still working. Stop its active work before Close continues."
        case .losses:
            guard let losses = model.pendingProductCloseConfirmation?.close.losses,
                  ProductCloseLossInventory.isComplete(losses)
            else {
                return "The server did not provide the exact loss inventory. Refresh before accepting losses."
            }
            return "Close will permanently discard these exact items:\n\n"
                + ProductCloseLossInventory.message(losses)
        case .repair:
            return "Resource retirement did not finish. Retry retirement for this exact Close attempt after repairing the reported resource problem."
        case nil:
            return ""
        }
    }

    /// The ProductConversation a row's leading swipe marks read or unread, if it
    /// has that swipe.
    static func readSwipeTarget(for conversation: Conversation) -> String? {
        conversation.canBeUnread ? conversation.product_conversation_id : nil
    }

    /// An open conversation of the list can be renamed; the Coordinator and history cannot.
    static func offersRename(for conversation: Conversation, isCoordinator: Bool) -> Bool {
        !isCoordinator && conversation.archived != true
            && conversation.product_conversation_id != nil && conversation.product_close_action != nil
    }

    /// The name a rename sends, or nil for one the server refuses: 1 to 200 characters
    /// after trimming.
    static func renameTitle(_ text: String) -> String? {
        let title = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return (1...200).contains(title.unicodeScalars.count) ? title : nil
    }

    /// A row's only trailing swipe is Close, for an open conversation.
    static func offersClose(for conversation: Conversation, isCoordinator: Bool) -> Bool {
        !isCoordinator && conversation.archived != true
            && conversation.product_close_action == .available
    }

    @ViewBuilder
    private var list: some View {
        if Self.ordinaryRows(from: model.listStore.conversations, coordinatorConversationId: model.coordinatorConversationId).isEmpty {
            if let error = model.listStore.lastError {
                ContentUnavailableView {
                    Label("Couldn't load conversations", systemImage: "exclamationmark.icloud")
                } description: {
                    Text(error)
                } actions: {
                    Button("Retry") {
                        Task { await model.refreshList() }
                    }
                    .disabled(!model.connectivity.isOnline || model.isReconnectingList)
                }
            } else {
                ContentUnavailableView {
                    Label("No conversations", systemImage: "bubble.left.and.bubble.right")
                } description: {
                    Text(
                        model.connectivity.isOnline
                            ? "Start one with the + button."
                            : "Nothing cached yet — connect once to populate the list.")
                }
            }
        } else {
            // Above the list, not a row of it: a row with nothing in it still takes a row's
            // height, which left a band under Ember whenever the cache was fresh.
            TimelineView(.periodic(from: .now, by: 30)) { context in
                if let stale = staleness(at: context.date) {
                    Text(stale)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 4)
                }
            }
            List {
                Picker("Show", selection: $scope) {
                    ForEach(ListScope.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .listRowSeparator(.hidden)
                .accessibilityIdentifier("conversationList.scope")
                let shown = Self.shownRows(
                    model.listStore.conversations, coordinatorConversationId: model.coordinatorConversationId,
                    scope: scope, query: query)
                if shown.isEmpty {
                    Text(query.isEmpty
                         ? (scope == .archived ? "No archived conversations." : "No active conversations.")
                         : "No \(scope.rawValue.lowercased()) conversation matches \u{201C}\(query)\u{201D}.")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .listRowSeparator(.hidden)
                        .accessibilityIdentifier("conversationList.noMatch")
                }
                ForEach(shown, id: \.aggregateIdentity) { conversation in
                    let transcriptRowId = conversation.transcriptRowIdentity
                    let navigationId = conversation.archived == true
                        ? conversation.aggregateIdentity
                        : model.navigationConversationId(for: conversation)
                    let isCoordinator = conversation.isCoordinator
                        || transcriptRowId == model.coordinatorConversationId
                    NavigationLink(value: ConversationRoute(navigationId)) {
                        ConversationRow(
                            conversation: conversation,
                            isCoordinator: isCoordinator,
                            readState: model.listStore.readState(forAggregateId: conversation.aggregateIdentity),
                            cachedPr: model.listStore.cachedPr(forAggregateId: conversation.aggregateIdentity))
                    }
                    .accessibilityIdentifier("conversationList.row.\(conversation.aggregateIdentity)")
                    .contextMenu {
                        if Self.offersRename(for: conversation, isCoordinator: isCoordinator) {
                            Button {
                                renameText = conversation.title ?? ""
                                renaming = conversation
                            } label: {
                                Label("Rename", systemImage: "pencil")
                            }
                            .disabled(!model.connectivity.isOnline)
                        }
                    }
                    .swipeActions(edge: .leading, allowsFullSwipe: true) {
                        if let productConversationId = Self.readSwipeTarget(for: conversation) {
                            let unread = model.listStore.readState(forAggregateId: productConversationId) != .read
                            Button {
                                Task { await model.setUnread(!unread, productConversationId: productConversationId) }
                            } label: {
                                unread
                                    ? Label("Read", systemImage: "circle")
                                    : Label("Unread", systemImage: "circle.fill")
                            }
                            .tint(.blue)
                            .disabled(!model.connectivity.isOnline)
                        }
                    }
                    .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                        if Self.offersClose(for: conversation, isCoordinator: isCoordinator) {
                            Button {
                                Task { await model.closeProductConversation(conversation) }
                            } label: {
                                Label("Close", systemImage: "archivebox")
                            }
                            .tint(.orange)
                            .disabled(!model.connectivity.isOnline)
                        }
                    }
                }
            }
            .listStyle(.plain)
            .searchable(text: $query, prompt: "Search titles")
            .refreshable {
                await model.refreshList()
            }
        }
    }

    /// Notification tap → navigate to the conversation (set by
    /// NotificationRouter; works from cold launch via .task and warm via
    /// onChange).
    private func consumePendingNavigation() {
        guard let id = model.pendingOpenConversationId else { return }
        model.pendingOpenConversationId = nil
        let target = model.notificationNavigationId(for: id)
        // An open view of that transcript, a pinned one included, is gone back to.
        navPath = Self.path(navPath, opening: Self.route(ConversationRoute(target), in: navPath, showsHistory: showsHistory))
        model.noteNotificationOpen(target)
    }

    /// A conversation already in the path is returned to, keeping its view. Replacing
    /// it with a new view of the same session would discard its draft, and the old
    /// view's closing could stop the stream the new one had just started.
    static func path<Route: Equatable>(_ path: [Route], opening id: Route) -> [Route] {
        guard let index = path.lastIndex(of: id) else { return [id] }
        return Array(path[...index])
    }

    /// For a request that took a while, during which conversations can have opened.
    /// None of them is closed: the answer only adds one that is not there yet.
    static func path<Route: Equatable>(_ path: [Route], pushing id: Route) -> [Route] {
        path.contains(id) ? path : path + [id]
    }

    /// Freshness note shown only when the cache is meaningfully stale.
    private func staleness(at now: Date) -> String? {
        guard let refreshed = model.listStore.lastRefreshed else { return nil }
        let age = now.timeIntervalSince(refreshed)
        guard age > 120 else { return nil }
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .abbreviated
        let rel = formatter.localizedString(for: refreshed, relativeTo: now)
        return "Updated \(rel)"
    }
}

struct ConversationRow: View {
    let conversation: Conversation
    var isCoordinator = false
    var readState: ProductConversationReadState = .read
    var cachedPr: ProductConversationPr?

    private var shownReadState: ProductConversationReadState {
        conversation.canBeUnread ? readState : .read
    }

    var displayTitle: String { isCoordinator ? "Ember" : conversation.displayTitle }

    /// One line: state, title, unread, PR. Only when the PR badge cannot fit
    /// beside the title does it move to a second line.
    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 6) {
                leading
                if let cachedPr { PrBadge(pr: cachedPr).fixedSize() }
                Spacer(minLength: 0)
            }
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    leading
                    Spacer(minLength: 0)
                }
                if let cachedPr { PrBadge(pr: cachedPr) }
            }
        }
        .padding(.vertical, 2)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(spokenLabel)
    }

    var spokenLabel: String {
        Self.accessibilityLabel(
            state: .resolve(
                presentationMode: conversation.presentation_mode,
                requiresAction: conversation.requires_action ?? false,
                stateType: conversation.stateType),
            title: displayTitle,
            unread: shownReadState.unreadReason,
            pr: cachedPr)
    }

    static func accessibilityLabel(
        state: ConversationListState,
        title: String,
        unread: ProductConversationUnreadReason?,
        pr: ProductConversationPr?
    ) -> String {
        [
            state.words,
            title,
            unread.map(UnreadDot.label(for:)),
            pr.map(PrBadge.accessibilityLabel(for:)),
        ].compactMap { $0 }.joined(separator: ", ")
    }

    @ViewBuilder private var leading: some View {
        StateDot(
            presentationMode: conversation.presentation_mode,
            requiresAction: conversation.requires_action ?? false,
            stateType: conversation.stateType)
        if isCoordinator {
            Image(systemName: "globe")
                .font(.caption)
                .foregroundStyle(.tint)
        }
        Text(displayTitle)
            .font(shownReadState == .read ? .body : .body.weight(.semibold))
            .lineLimit(1)
            .truncationMode(.tail)
            // Ideal width is what ViewThatFits measures: a title may truncate
            // down to this before the PR badge is pushed to a second line.
            .frame(idealWidth: 96, alignment: .leading)
        if let reason = shownReadState.unreadReason {
            UnreadDot(reason: reason)
        }
    }
}

/// Compact cached-PR badge: number plus state for non-open PRs.
struct PrBadge: View {
    let pr: ProductConversationPr

    static func label(for pr: ProductConversationPr) -> String {
        switch pr.display_state {
        case .open: "#\(pr.number)"
        case .draft: "#\(pr.number) draft"
        case .merged: "#\(pr.number) merged"
        case .closed: "#\(pr.number) closed"
        }
    }

    static func accessibilityLabel(for pr: ProductConversationPr) -> String {
        var parts = ["PR \(pr.number)"]
        if pr.display_state != .open { parts.append(pr.display_state.rawValue) }
        switch pr.feedback_status {
        case .open: break
        case .inProgress: parts.append("feedback in progress")
        case .approved: parts.append("feedback approved")
        }
        return parts.joined(separator: ", ")
    }

    private var tint: Color {
        switch pr.display_state {
        case .open: .secondary
        case .draft: .orange
        case .merged: .purple
        case .closed: .red
        }
    }

    var body: some View {
        Text(Self.label(for: pr))
            .font(.caption2.monospacedDigit().weight(.semibold))
            .lineLimit(1)
            .minimumScaleFactor(0.5)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .foregroundStyle(tint)
            .background(tint.opacity(0.15), in: Capsule())
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(Self.accessibilityLabel(for: pr))
    }
}

extension ProductConversationHandoff {
    var displaySummary: String {
        switch self {
        case .completed(_, _, _, _, let summary),
             .historical(_, _, _, let summary):
            summary
        }
    }
}

struct ProductHistoryHandoffView: View {
    let handoff: ProductConversationHandoff

    var body: some View {
        Label {
            Text(handoff.displaySummary)
        } icon: {
            Image(systemName: "arrow.down.right.circle")
        }
        .font(.callout)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier("productHistory.handoff")
    }
}

struct ProductHistoryCachePresentation {
    static func shouldShowAge(
        isOnline: Bool,
        onlineRefreshSucceeded: Bool,
        fetchedAt: Date,
        now: Date,
        stalenessThreshold: TimeInterval = 120
    ) -> Bool {
        (!isOnline || !onlineRefreshSucceeded)
            && now.timeIntervalSince(fetchedAt) > stalenessThreshold
    }
}

struct ProductHistoryLoadKey: Equatable {
    var productConversationId: String
    var isOnline: Bool
}

private struct ProductHistoryView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.conversationRoute) private var route
    let productConversationId: String

    /// The message a followed link names, once the history has it.
    private func showLinkedMessage(_ proxy: ScrollViewProxy, in cached: CachedProductHistory) {
        guard let linked = model.linkedMessage, linked.route == (route ?? ConversationRoute(productConversationId))
        else { return }
        if cached.snapshot.segments.contains(where: { $0.messages.contains { $0.message_id == linked.messageID } }) {
            model.linkedMessage = nil
            // A collapsed input, such as a sub-agent's result or a handoff, opens to show it.
            rowState.set(.collapsed(linked.messageID), open: true)
            proxy.scrollTo(linked.messageID, anchor: .center)
            return
        }
        guard loadCompleted else { return }
        model.linkedMessage = nil
        citedMessageNotLoaded = true
    }
    @State private var loadCompleted = false
    @State private var citedMessageNotLoaded = false
    @State private var cached: CachedProductHistory?
    @State private var error: ProductHistoryLoadError?
    @State private var onlineRefreshSucceeded = false
    /// What the reader opened in the history's rows.
    @State private var rowState = TranscriptRowState()
    private func readOthers() {
        otherDrafts = ComposerDraft.others(in: productConversationId, excluding: nil)
        otherQueued = model.otherQueuedRows(of: productConversationId, excluding: nil)
    }

    /// The conversation's unsent drafts, read when the history is shown.
    @State private var otherDrafts: [ComposerDraft] = []
    @State private var otherQueued = AppModel.QueuedRows()

    var body: some View {
        VStack(spacing: 0) {
            OfflineBanner()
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
            if cached != nil, error == .notFound {
                Text("Unavailable on the server. This is the copy on this device.")
                    .font(.caption2)
                    .foregroundStyle(.orange)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 3)
                    .background(.thinMaterial)
            }
            // The drafts are this device's own: shown whether or not the history loads.
            OtherDrafts(drafts: otherDrafts, queued: otherQueued, maxHeight: 240)
            Group {
                if let cached {
                    let settlements = QuestionSettlements(transcripts: cached.snapshot.segments.map(\.messages))
                    ScrollViewReader { proxy in
                        List(cached.snapshot.segments, id: \.segment_ordinal) { segment in
                            Section(segment.title ?? segment.slug ?? "Conversation") {
                                ForEach(segment.messages, id: \.id) { message in
                                    MessageView(message: message)
                                        .environment(rowState)
                                        .environment(\.questionSettlements, settlements)
                                }
                                if let handoff = segment.handoff {
                                    ProductHistoryHandoffView(handoff: handoff)
                                }
                            }
                        }
                        .onChange(of: model.linkedMessage, initial: true) { showLinkedMessage(proxy, in: cached) }
                        .onChange(of: cached) { showLinkedMessage(proxy, in: cached) }
                        .onChange(of: loadCompleted) { showLinkedMessage(proxy, in: cached) }
                        .alert("Cited message not loaded", isPresented: $citedMessageNotLoaded) {
                            Button("OK") {}
                        } message: {
                            Text(LinkedMessage.earlierThanLoaded)
                        }
                    }
                } else if error == .notFound {
                    ContentUnavailableView(
                        "History unavailable",
                        systemImage: "exclamationmark.triangle",
                        description: Text("The server has no such conversation."))
                } else if let error {
                    ContentUnavailableView(
                        "Unable to load history",
                        systemImage: "exclamationmark.triangle",
                        description: Text(error.localizedDescription))
                } else {
                    ProgressView("Loading history…")
                }
            }
        }
        .onChange(of: DraftRelations.shared.version) {
            readOthers()
        }
        .task(id: ProductHistoryLoadKey(
            productConversationId: productConversationId,
            isOnline: model.connectivity.isOnline)
        ) {
            if cached == nil {
                cached = model.shownCachedProductHistory(productConversationId: productConversationId)
            }
            loadCompleted = false
            readOthers()
            error = nil
            if !model.connectivity.isOnline {
                onlineRefreshSucceeded = false
            }
            do {
                cached = try await model.loadProductHistory(productConversationId: productConversationId)
                readOthers()
                onlineRefreshSucceeded = model.connectivity.isOnline
                loadCompleted = true
            } catch is CancellationError {
                return
            } catch let loadError as ProductHistoryLoadError {
                onlineRefreshSucceeded = false
                if cached == nil || loadError == .notFound {
                    error = loadError
                }
                loadCompleted = true
            } catch {
                onlineRefreshSucceeded = false
                if cached == nil {
                    self.error = .emptyResponse
                }
                loadCompleted = true
            }
        }
    }

    private func cacheAgeNote(at now: Date) -> String? {
        guard let cached,
              ProductHistoryCachePresentation.shouldShowAge(
                  isOnline: model.connectivity.isOnline,
                  onlineRefreshSucceeded: onlineRefreshSucceeded,
                  fetchedAt: cached.fetchedAt,
                  now: now)
        else { return nil }
        let fetchedAt = cached.fetchedAt
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .abbreviated
        return "Cached \(formatter.localizedString(for: fetchedAt, relativeTo: now))"
    }
}

/// Unread indicator: solid for new activity, hollow for an explicit
/// "mark unread to revisit later".
struct UnreadDot: View {
    let reason: ProductConversationUnreadReason

    static func label(for reason: ProductConversationUnreadReason) -> String {
        switch reason {
        case .marked: "Marked unread"
        case .newActivity: "New activity"
        }
    }

    var body: some View {
        Group {
            switch reason {
            case .newActivity:
                Circle().fill(Color.accentColor)
            case .marked:
                Circle().strokeBorder(Color.accentColor, lineWidth: 1.5)
            }
        }
        .frame(width: 8, height: 8)
        .accessibilityLabel(Self.label(for: reason))
    }
}

/// Where a conversation in the navigation path opens: the conversation, or, for a link
/// that pins one, exactly that transcript, never a history that shares its id.
struct ConversationRoute: Hashable {
    let id: String
    var exactTranscript = false

    init(_ id: String, exactTranscript: Bool = false) {
        self.id = id
        self.exactTranscript = exactTranscript
    }
}

private struct ConversationRouteKey: EnvironmentKey {
    static let defaultValue: ConversationRoute? = nil
}

extension EnvironmentValues {
    /// The navigation route a conversation's view was opened by.
    var conversationRoute: ConversationRoute? {
        get { self[ConversationRouteKey.self] }
        set { self[ConversationRouteKey.self] = newValue }
    }
}
