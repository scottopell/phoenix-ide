#if DEBUG
import SwiftUI

enum FixtureAppLaunch {
    static let flag = "-fixture"

    static func isDark(in arguments: [String]) -> Bool {
        arguments.contains("-fixture-dark")
    }

    static func isRequested(in arguments: [String]) -> Bool {
        arguments.contains(flag)
    }

    static func selection(from arguments: [String]) -> FixtureScenario.ID? {
        guard let index = arguments.firstIndex(of: flag), arguments.indices.contains(index + 1) else {
            return nil
        }
        return FixtureScenario.ID(rawValue: arguments[index + 1])
    }
}

struct FixtureConversationScreenModel {
    var title: String
    var isOnline: Bool
    var cacheNote: String?
    var connectionNote: String?
    var storageWarning: String?
    var messages: [Message]
    var toolIndex: [String: ToolUseRef]
    var streamingText: String
    var statePayload: JSONValue
    var presentationMode: String
    var requiresAction: Bool
    var bannerStyle: FixtureBannerStyle
    var bannerTitle: String
    var bannerDetail: String
    var accessibilityID: String

    var showsOfflineBanner: Bool { !isOnline }
}

@MainActor
private enum FixtureNavigationResolver {
    static func resolve(_ conversationId: String) -> String {
        let aggregateId = conversationId.hasPrefix("pc-") ? conversationId : nil
        return AppModel().resolvedNavigationConversationId(
            aggregateId: aggregateId,
            latestTranscriptRowId: conversationId)
    }
}

enum FixtureBannerStyle {
    case info
    case warning
    case error

    var tint: Color {
        switch self {
        case .info: return .blue
        case .warning: return .orange
        case .error: return .red
        }
    }

    var systemImage: String {
        switch self {
        case .info: return "info.circle"
        case .warning: return "exclamationmark.triangle"
        case .error: return "xmark.octagon"
        }
    }
}

struct FixtureScenario: Identifiable {
    enum ID: String, CaseIterable {
        case catalog
        case normal
        case loading
        case empty
        case malformed
        case error
        case offline
        case cached
        case readOnly = "read-only"
        case boundedCard = "bounded-card"
        case list
        case markdown
        case follow
        case notes
        case patch
        case readFile = "read-file"
        case images
    }

    enum Payload {
        case conversation(FixtureConversationScreenModel)
        case boundedCard
        case list
        case markdown
        case follow
        case notes
    }

    var id: ID
    var title: String
    var summary: String
    var payload: Payload

    /// Nil for scenarios that are not a conversation screen.
    var screen: FixtureConversationScreenModel? {
        guard case .conversation(let screen) = payload else { return nil }
        return screen
    }

    init(id: ID, title: String, summary: String, payload: Payload) {
        self.id = id
        self.title = title
        self.summary = summary
        self.payload = payload
    }

    init(id: ID, title: String, summary: String, screen: FixtureConversationScreenModel) {
        self.init(id: id, title: title, summary: summary, payload: .conversation(screen))
    }

    static let all: [FixtureScenario] = [
        .catalogScenario,
        .normalScenario,
        .loadingScenario,
        .emptyScenario,
        .malformedScenario,
        .errorScenario,
        .patchScenario,
        .readFileScenario,
        .imagesScenario,
        .offlineScenario,
        .cachedScenario,
        .readOnlyScenario,
        .init(
            id: .boundedCard,
            title: "Bounded card",
            summary: "Needs-action and error cards under a changing available height.",
            payload: .boundedCard),
        .init(
            id: .list,
            title: "List",
            summary: "Every conversation row state, in color and grayscale.",
            payload: .list),
        .init(
            id: .markdown,
            title: "Markdown",
            summary: "Every Markdown structure, as the transcript draws it.",
            payload: .markdown),
        .init(
            id: .follow,
            title: "Follow",
            summary: "A reply that grows on each tap, to follow with real gestures.",
            payload: .follow),
        .init(
            id: .notes,
            title: "Notes",
            summary: "The conversation screen with an agent's reply, to add notes to.",
            payload: .notes),
    ]

    static func scenario(for id: ID) -> FixtureScenario {
        all.first(where: { $0.id == id }) ?? .normalScenario
    }
}

struct InvalidFixtureView: View {
    var body: some View {
        ContentUnavailableView(
            "Unknown fixture",
            systemImage: "exclamationmark.triangle",
            description: Text("Pass one of the typed fixture scenario identifiers."))
            .accessibilityIdentifier("fixture.invalid")
    }
}

struct FixtureRootView: View {
    let selection: FixtureScenario.ID

    var body: some View {
        NavigationStack {
            FixtureScenarioView(scenario: FixtureScenario.scenario(for: selection))
        }
        .preferredColorScheme(
            FixtureAppLaunch.isDark(in: ProcessInfo.processInfo.arguments) ? .dark : .light)
        .accessibilityIdentifier("fixture.root.\(selection.rawValue)")
    }
}

struct FixtureCatalogView: View {
    var body: some View {
        NavigationStack {
            List(FixtureScenario.all) { scenario in
                NavigationLink(value: scenario.id) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(scenario.title)
                            .font(.headline)
                        Text(scenario.summary)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("fixture.catalog.\(scenario.id.rawValue)")
            }
            .navigationTitle("Fixtures")
            .navigationDestination(for: FixtureScenario.ID.self) { id in
                FixtureScenarioView(scenario: FixtureScenario.scenario(for: id))
            }
        }
        .accessibilityIdentifier("fixture.catalog")
    }
}

struct FixtureStateInspection: View {
    let state: ConversationState
    let presentationMode: String
    let requiresAction: Bool

    private var stateType: String {
        switch state {
        case .idle: return "idle"
        case .awaitingLlm: return "awaiting_llm"
        case .llmRequesting: return "llm_requesting"
        case .serverOverloadRetrying: return "server_overload_retrying"
        case .toolExecuting: return "tool_executing"
        case .awaitingSubAgents: return "awaiting_sub_agents"
        case .awaitingContinuation: return "awaiting_continuation"
        case .awaitingUserResponse: return "awaiting_user_response"
        case .awaitingTaskApproval: return "awaiting_task_approval"
        case .awaitingRecovery: return "awaiting_recovery"
        case .provisioning: return "provisioning"
        case .error: return "error"
        case .creationFailed: return "creation_failed"
        case .contextExhausted: return "context_exhausted"
        case .cancelling: return "cancelling"
        case .cancellingTool: return "cancelling_tool"
        case .cancellingSubAgents: return "cancelling_sub_agents"
        case .terminal: return "terminal"
        case .handedOff: return "handed_off"
        case .other(let type): return type
        case .unknown: return "unknown"
        }
    }

    var body: some View {
        HStack(spacing: 8) {
            StateDot(
                presentationMode: presentationMode,
                requiresAction: requiresAction,
                stateType: stateType)
            Text("Fixture inspection: \(stateType.replacingOccurrences(of: "_", with: " "))")
                .font(.caption.monospaced())
            Spacer()
            Text(presentationMode.replacingOccurrences(of: "_", with: " "))
                .font(.caption2)
                .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("fixture.stateDetail")
    }
}

struct FixtureScenarioView: View {
    let scenario: FixtureScenario

    var body: some View {
        switch scenario.payload {
        case .conversation(let screen):
            FixtureConversationScreen(scenario: scenario, screen: screen)
        case .boundedCard:
            FixtureBoundedCardScreen()
        case .list:
            FixtureListScreen()
        case .markdown:
            FixtureMarkdownScreen()
        case .follow:
            FixtureFollowScreen()
        case .notes:
            FixtureNotesScreen()
        }
    }
}

struct FixtureListRow: Identifiable {
    var id: String
    var conversation: Conversation
    var readState: ProductConversationReadState = .read
    var cachedPr: ProductConversationPr?

    static let all: [FixtureListRow] = {
        func row(
            _ id: String, _ title: String, mode: String?, state: String? = nil,
            requiresAction: Bool = false,
            readState: ProductConversationReadState = .read,
            pr: ProductConversationPr? = nil
        ) -> FixtureListRow {
            FixtureListRow(
                id: id,
                conversation: Conversation(
                    id: id, product_conversation_id: "pc-\(id)", chain_root_id: nil, slug: nil,
                    title: title, model: nil, cwd: nil, created_at: nil, updated_at: nil,
                    message_count: nil, state: state.map { .string($0) }, state_updated_at: nil,
                    branch_name: nil, task_title: nil, archived: false,
                    product_close_action: nil, project_name: nil, conv_mode_label: nil,
                    presentation_mode: mode, requires_action: requiresAction,
                    transcript_generation: nil, runtime_role: nil),
                readState: readState,
                cachedPr: pr)
        }
        let pr = ProductConversationPr(
            number: 12345, title: "Fixture", url: "https://example.invalid/pr",
            display_state: .merged, base: "main", head: "fixture", feedback_status: .open)
        return [
            row("working", "Refactor the scheduler", mode: "working"),
            row("needs-you", "Approve the migration plan", mode: "needs_action", requiresAction: true),
            row("error", "Investigate the failed deploy", mode: "error"),
            row("idle", "Tidy the fixtures", mode: "idle"),
            row("done", "Ship the release notes", mode: "done"),
            row("unknown", "A state from a newer server", mode: "hibernating"),
            row("exhausted", "Context full, not continued", mode: "needs_action", state: "context_exhausted"),
            row("exhausted-done", "Context full, continued", mode: "done", state: "context_exhausted"),
            row("unread", "Unread with a merged pull request", mode: "idle",
                readState: .unread(.newActivity), pr: pr),
        ]
    }()
}

struct FixtureListScreen: View {
    var body: some View {
        List {
            Section("Color") { rows(prefix: "fixture.list") }
            Section("Grayscale") { rows(prefix: "fixture.listGray").grayscale(1) }
        }
        .listStyle(.plain)
        .navigationTitle("List")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("fixture.ready.list")
    }

    private func rows(prefix: String) -> some View {
        ForEach(FixtureListRow.all) { row in
            ConversationRow(
                conversation: row.conversation,
                readState: row.readState,
                cachedPr: row.cachedPr)
                .accessibilityIdentifier("\(prefix).\(row.id)")
        }
    }
}

enum FixtureBoundedCard: String, CaseIterable {
    case questions, plan, error, question, shortPlan

    var state: ConversationState {
        switch self {
        case .questions:
            .awaitingUserResponse(
                questions: (1...4).map { index in
                    UserQuestion(
                        question: "Fixture question number \(index)?",
                        header: "Topic \(index)",
                        options: [
                            .init(label: "First \(index)", description: "The first choice"),
                            .init(label: "Second \(index)", description: "The second choice"),
                        ],
                        multiSelect: false)
                },
                requestId: "fixture-request")
        case .plan:
            .awaitingTaskApproval(
                title: "Bound the card", priority: "p1",
                plan: String(repeating: "A long plan step that wraps over several lines. ", count: 12))
        // These two fit the card's height limit on a phone, and overflow it
        // once the available height shrinks.
        case .question:
            .awaitingUserResponse(
                questions: [UserQuestion(
                    question: "One fixture question?",
                    header: "Topic",
                    options: [.init(label: "Only", description: "The only choice")],
                    multiSelect: true)],
                requestId: "fixture-one")
        case .shortPlan:
            .awaitingTaskApproval(title: "A short task", priority: "p1", plan: "One step.")
        case .error:
            .error(
                message: String(repeating: "A long error message from the server. ", count: 8),
                kind: .unknown)
        }
    }
}

/// How the card is wrapped. The wrappers other than the product's drop what the
/// user entered when the fit changes; the survival test proves it can tell.
enum FixtureCardWrapper: String {
    case product, conditional, fits

    static let current: FixtureCardWrapper = {
        let arguments = ProcessInfo.processInfo.arguments
        guard let index = arguments.firstIndex(of: "-fixture-wrapper"),
              arguments.indices.contains(index + 1)
        else { return .product }
        return FixtureCardWrapper(rawValue: arguments[index + 1]) ?? .product
    }()
}

struct FixtureBoundedCardScreen: View {
    @State private var card = FixtureBoundedCard.questions
    @State private var heightLimit: CGFloat = .infinity
    @State private var draft = ""
    @State private var cardHeight: CGFloat = 0
    @State private var contentHeight: CGFloat = 0

    var body: some View {
        GeometryReader { proxy in
            screen(available: proxy.size.height)
        }
        // Without this the keyboard alone makes the control wrappers lose the
        // field while it is being typed in, before the test gets to shrink.
        .ignoresSafeArea(FixtureCardWrapper.current == .product ? [] : .keyboard)
        .navigationTitle("Bounded card")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func screen(available: CGFloat) -> some View {
        VStack(spacing: 0) {
            HStack {
                ForEach(FixtureBoundedCard.allCases, id: \.self) { value in
                    Button(value.rawValue) {
                        // Zero until the new card reports its own height, so
                        // that a test cannot read the previous card's.
                        if card != value { contentHeight = 0 }
                        card = value
                    }
                        .accessibilityIdentifier("fixture.card.\(value.rawValue)")
                }
            }
            .font(.system(size: 12))
            HStack {
                Button("shrink") { heightLimit = 260 }
                    .accessibilityIdentifier("fixture.shrink")
                Button("restore") { heightLimit = .infinity }
                    .accessibilityIdentifier("fixture.restore")
                Button("hide keyboard") {
                    UIApplication.shared.sendAction(
                        #selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
                }
                .accessibilityIdentifier("fixture.hideKeyboard")
                // Verbatim: a localized number has a separator from 1,000 on.
                Text(verbatim:
                    "\(card.rawValue) \(Int(cardHeight.rounded()))/\(Int(contentHeight.rounded()))")
                    .accessibilityIdentifier("fixture.cardHeights")
            }
            .font(.system(size: 12))
            Spacer(minLength: 0)
            wrapped(available: min(available, heightLimit))
                .background(GeometryReader { geometry in
                    Color.clear
                        .onAppear { cardHeight = geometry.size.height }
                        .onChange(of: geometry.size.height) { cardHeight = geometry.size.height }
                })
                .onPreferenceChange(StateCardHeightKey.self) { contentHeight = $0 }
            ComposerInputRow(
                draft: $draft, isOnline: true, canSend: false, showsCancel: false,
                onSend: {}, onCancel: {}, attachmentControl: AnyView(EmptyView()))
        }
    }
}

extension FixtureBoundedCardScreen {
    @ViewBuilder
    func wrapped(available: CGFloat) -> some View {
        let height = max(120, available * 0.5)
        switch FixtureCardWrapper.current {
        case .product:
            StateDetailBody(
                state: card.state,
                presentationMode: card == .error ? "error" : "needs_action",
                agentWorking: false,
                isOnline: true,
                acceptsActions: true,
                busy: false,
                convState: nil,
                availableHeight: available,
                resolveNavigation: FixtureNavigationResolver.resolve,
                onAction: { _ in })
        case .conditional:
            if height > 130 {
                rawCard
            } else {
                ScrollView { rawCard }.frame(height: height)
            }
        case .fits:
            ViewThatFits(in: .vertical) {
                rawCard
                ScrollView { rawCard }
            }
            .frame(maxHeight: height)
        }
    }

    @ViewBuilder
    private var rawCard: some View {
        switch card.state {
        case .awaitingUserResponse(let questions, _):
            QuestionCardBody(
                questions: questions, isOnline: true, acceptsActions: true, busy: false,
                onAnswer: { _ in }, onDismiss: {})
        case .awaitingTaskApproval(let title, let priority, let plan):
            TaskApprovalCardBody(
                title: title, priority: priority, plan: plan, isOnline: true,
                acceptsActions: true, busy: false, onReject: {}, onFeedback: { _ in },
                onApproveHere: {}, onApproveCompact: {})
        default:
            EmptyView()
        }
    }
}

struct FixtureConversationScreen: View {
    let scenario: FixtureScenario
    let screen: FixtureConversationScreenModel
    @State private var draft = "Deterministic draft"

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
            if screen.showsOfflineBanner {
                    fixtureBanner(
                        title: "Offline — showing cached data, messages will queue",
                        detail: nil,
                        style: .warning)
                        .accessibilityIdentifier("fixture.offlineBanner")
                }
                if screen.connectionNote != nil {
                    ConnectionStateBody(
                        connection: scenario.id == .loading
                            ? .connecting
                            : .waitingToRetry(nextAttempt: Date(timeIntervalSince1970: 1_735_786_800)))
                        .accessibilityIdentifier("fixture.connectionNote")
                }
                if let cacheNote = screen.cacheNote {
                    Text(cacheNote)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 2)
                        .background(.thinMaterial)
                        .accessibilityIdentifier("fixture.cacheNote")
                }
                if let storageWarning = screen.storageWarning {
                    Label(storageWarning, systemImage: "externaldrive.badge.exclamationmark")
                        .font(.caption2)
                        .foregroundStyle(.white)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 4)
                        .background(.red.gradient)
                        .accessibilityIdentifier("fixture.storageWarning")
                }
                transcript(screen: screen)
                if scenario.id == .normal {
                    fixtureOutbox
                }
                FixtureStateInspection(
                    state: ConversationState.parse(screen.statePayload),
                    presentationMode: screen.presentationMode,
                    requiresAction: screen.requiresAction)
                StateDetailBody(
                    state: ConversationState.parse(screen.statePayload),
                    presentationMode: screen.presentationMode,
                    agentWorking: screen.presentationMode == "working",
                    isOnline: screen.isOnline,
                    acceptsActions: screen.isOnline,
                    busy: false,
                    convState: screen.statePayload,
                    resolveNavigation: FixtureNavigationResolver.resolve,
                    onAction: { _ in })
                ComposerInputRow(
                    draft: $draft,
                    isOnline: screen.isOnline,
                    canSend: scenario.id != .readOnly && !draft.isEmpty,
                    showsCancel: screen.presentationMode == "working",
                    onSend: {},
                    onCancel: {},
                    attachmentControl: AnyView(
                        Image(systemName: "photo.badge.plus").font(.title3)))
                    .accessibilityIdentifier("fixture.composer")
                fixtureBanner(
                    title: screen.bannerTitle,
                    detail: screen.bannerDetail,
                    style: screen.bannerStyle)
                    .accessibilityIdentifier(screen.accessibilityID)
            }
        }
        .navigationTitle(screen.title)
        .navigationBarTitleDisplayMode(.inline)
        .overlay(alignment: .topLeading) {
            Text("Fixture ready: \(scenario.id.rawValue)")
                .font(.caption2)
                .foregroundStyle(.clear)
                .frame(width: 1, height: 1)
                .accessibilityIdentifier("fixture.ready.\(scenario.id.rawValue)")
        }
    }

    private var fixtureOutbox: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(FixtureScenario.outboxEntries) { entry in
                OutboxEntryBody(entry: entry, onRetry: {}, onDiscard: {})
            }
        }
        .padding(.horizontal, 12)
        .accessibilityIdentifier("message.outbox")
    }

    private func transcript(screen: FixtureConversationScreenModel) -> some View {
        ConversationTranscriptView(
            messages: screen.messages,
            toolIndex: screen.toolIndex,
            streamingText: screen.streamingText,
            outboxSession: nil)
            .frame(height: 320)
            .accessibilityIdentifier(
                screen.messages.isEmpty && screen.streamingText.isEmpty
                    ? "fixture.emptyTranscript" : "fixture.populatedTranscript")
    }

    private func fixtureBanner(title: String, detail: String?, style: FixtureBannerStyle) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Label(title, systemImage: style.systemImage)
                .font(.callout.bold())
                .foregroundStyle(style.tint)
            if let detail {
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(style.tint.opacity(0.08))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(style.tint.opacity(0.35), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
    }
}

private extension FixtureScenario {
    static var catalogScenario: FixtureScenario {
        FixtureScenario(
            id: .catalog,
            title: "Catalog",
            summary: "Fixture launcher index.",
            screen: .init(
                title: "Catalog",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: [],
                toolIndex: [:],
                streamingText: "",
                statePayload: .string("idle"),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Catalog",
                bannerDetail: "Launches one deterministic fixture at a time.",
                accessibilityID: "fixture.footer.catalog"))
    }

    static var normalScenario: FixtureScenario {
        FixtureScenario(
            id: .normal,
            title: "Normal",
            summary: "Live-looking transcript with markdown, think, bash, and a read-only footer.",
            screen: .init(
                title: "Normal",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: baseMessages,
                toolIndex: baseToolIndex,
                streamingText: "Streaming tail with fixed timing…",
                statePayload: .object([
                    "type": .string("tool_executing"),
                    "current_tool": .object(["name": .string("bash")]),
                    "remaining_tools": .array([.object(["name": .string("patch")])]),
                    "completed_results": .array([.object([:]), .object([:])]),
                ]),
                presentationMode: "working",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Fixture transcript is deterministic",
                bannerDetail: "No session, network, persistence, or timers start in fixture mode.",
                accessibilityID: "fixture.footer.normal"))
    }

    static var loadingScenario: FixtureScenario {
        FixtureScenario(
            id: .loading,
            title: "Loading",
            summary: "Conversation shell during connection and initial agent work.",
            screen: .init(
                title: "Loading",
                isOnline: true,
                cacheNote: nil,
                connectionNote: "Connecting…",
                storageWarning: nil,
                messages: [baseMessages[0]],
                toolIndex: [:],
                streamingText: "Synthesizing fixture response…",
                statePayload: .object([
                    "type": .string("llm_requesting"),
                    "attempt": .number(2),
                ]),
                presentationMode: "working",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Loading fixture",
                bannerDetail: "Shows the progress-only shell before authoritative history arrives.",
                accessibilityID: "fixture.footer.loading"))
    }

    static var emptyScenario: FixtureScenario {
        FixtureScenario(
            id: .empty,
            title: "Empty",
            summary: "No transcript yet; shell and footer remain explicit.",
            screen: .init(
                title: "Empty",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: [],
                toolIndex: [:],
                streamingText: "",
                statePayload: .string("idle"),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Empty fixture",
                bannerDetail: "Use this to regress blank-state spacing and copy.",
                accessibilityID: "fixture.footer.empty"))
    }

    static var malformedScenario: FixtureScenario {
        FixtureScenario(
            id: .malformed,
            title: "Malformed",
            summary: "Unknown blocks and generic tool fallbacks degrade visibly.",
            screen: .init(
                title: "Malformed",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: malformedMessages,
                toolIndex: malformedToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("brand_new_state")]),
                presentationMode: "needs_action",
                requiresAction: true,
                bannerStyle: .warning,
                bannerTitle: "Malformed fixture",
                bannerDetail: "Exercises compact JSON fallbacks instead of silent omission.",
                accessibilityID: "fixture.footer.malformed"))
    }

    static var readFileScenario: FixtureScenario {
        FixtureScenario(
            id: .readFile,
            title: "Read file",
            summary: "read_file results: part of a long file, a whole short one, an empty file, an empty range, and a missing file.",
            screen: .init(
                title: "Read file",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: readFileMessages,
                toolIndex: readFileToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Read file fixture",
                bannerDetail: "Each read_file result as the server sends it.",
                accessibilityID: "fixture.footer.read-file"))
    }

    private static let readFileCases: [(id: String, input: JSONValue, text: String, display: JSONValue?, error: Bool)] = {
        func display(_ path: String, offset: Int, limit: Int, start: Int?, end: Int?, total: Int) -> JSONValue {
            let returned = start.flatMap { first in end.map { $0 - first + 1 } } ?? 0
            return .object([
                "type": .string("read_file"), "path": .string(path),
                "requested_offset": .number(Double(offset)), "requested_limit": .number(Double(limit)),
                "returned_start_line": start.map { .number(Double($0)) } ?? .null,
                "returned_end_line": end.map { .number(Double($0)) } ?? .null,
                "returned_line_count": .number(Double(returned)), "total_line_count": .number(Double(total)),
                "remaining_line_count": .number(Double(max(0, total - (end ?? total)))), "viewer_available": .bool(true),
            ])
        }
        let long = (1...40).map { "\($0)\t    let setting\($0) = loadSetting(\"key-\($0)\", fallback: defaultValue)" }
            .joined(separator: "\n") + "\n\n[80 more lines not shown (total: 120 lines)]"
        let short = ["import Foundation", "", "struct Config {", "    var name = \"phoenix\"", "    var port = 8031", "}"]
            .enumerated().map { "\($0.offset + 1)\t\($0.element)" }.joined(separator: "\n")
        return [
            ("tool-read-long", .object(["path": .string("Sources/Settings.swift"), "limit": .number(40)]), long,
             display("Sources/Settings.swift", offset: 1, limit: 40, start: 1, end: 40, total: 120), false),
            ("tool-read-short", .object(["path": .string("Sources/Config.swift")]), short,
             display("Sources/Config.swift", offset: 1, limit: 2000, start: 1, end: 6, total: 6), false),
            ("tool-read-empty", .object(["path": .string("Docs/EMPTY.md")]), "(empty file)",
             display("Docs/EMPTY.md", offset: 1, limit: 2000, start: nil, end: nil, total: 0), false),
            ("tool-read-range", .object(["path": .string("Sources/Config.swift"), "offset": .number(500)]), "(empty file)",
             display("Sources/Config.swift", offset: 500, limit: 2000, start: nil, end: nil, total: 6), false),
            ("tool-read-missing", .object(["path": .string("Sources/Gone.swift")]),
             "Failed to read 'Sources/Gone.swift': No such file or directory (os error 2)", nil, true),
        ]
    }()

    static var readFileMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-read-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Five reads:")])]
                    + readFileCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string("read_file"), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in readFileCases.enumerated() {
            var result: [String: JSONValue] = ["tool_use_id": .string(item.id), "content": .string(item.text)]
            if item.error { result["is_error"] = .bool(true) }
            messages.append(.init(
                message_id: "m-read-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(result),
                display_data: item.display,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var readFileToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: readFileCases.map { ($0.id, ToolUseRef(name: "read_file", input: $0.input)) })
    }

    static var imagesScenario: FixtureScenario {
        FixtureScenario(
            id: .images,
            title: "Images",
            summary: "Image results: a file read, a screenshot of an element, an older row's image, and one that cannot be decoded.",
            screen: .init(
                title: "Images",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: imageMessages,
                toolIndex: imageToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Images fixture",
                bannerDetail: "Each image result as the server sends it.",
                accessibilityID: "fixture.footer.images"))
    }

    /// A picture drawn here, as base64 PNG: no file is read.
    private static func picture(_ text: String, _ color: UIColor, size: CGSize) -> String {
        UIGraphicsImageRenderer(size: size).pngData { context in
            color.setFill()
            context.fill(CGRect(origin: .zero, size: size))
            (text as NSString).draw(
                at: CGPoint(x: 16, y: 16),
                withAttributes: [.font: UIFont.boldSystemFont(ofSize: 28), .foregroundColor: UIColor.white])
        }.base64EncodedString()
    }

    private static let imageCases: [(id: String, tool: String, input: JSONValue, content: JSONValue, display: JSONValue?)] = {
        let image = { (data: String) in JSONValue.object(["media_type": .string("image/png"), "data": .string(data)]) }
        return [
            ("tool-image-read", "read_image", .object(["path": .string("docs/diagram.png")]),
             .object(["content": .string("Read docs/diagram.png"),
                      "images": .array([image(picture("diagram.png", .systemBlue, size: CGSize(width: 480, height: 300)))])]),
             nil),
            ("tool-image-shot", "browser_take_screenshot", .object(["selector": .string("#checkout")]),
             .object(["content": .string("Screenshot taken (saved as /tmp/screenshot.png)"),
                      "images": .array([image(picture("#checkout", .systemTeal, size: CGSize(width: 390, height: 600)))])]),
             .object(["artifact_path": .string("/tmp/screenshot.png")])),
            ("tool-image-legacy", "read_image", .object(["path": .string("old/photo.png")]),
             .object(["content": .string("Read old/photo.png")]),
             .object(["type": .string("image"), "media_type": .string("image/png"),
                      "data": .string(picture("older row", .systemIndigo, size: CGSize(width: 300, height: 200)))])),
            ("tool-image-broken", "read_image", .object(["path": .string("broken.png")]),
             .object(["content": .string("Read broken.png"), "images": .array([image("bm90IGFuIGltYWdl")])]),
             nil),
        ]
    }()

    static var imageMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-images-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Four images:")])]
                    + imageCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string(item.tool), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in imageCases.enumerated() {
            var content = item.content
            if case .object(var object) = content {
                object["tool_use_id"] = .string(item.id)
                content = .object(object)
            }
            messages.append(.init(
                message_id: "m-images-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: content,
                display_data: item.display,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var imageToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: imageCases.map { ($0.id, ToolUseRef(name: $0.tool, input: $0.input)) })
    }

    static var patchScenario: FixtureScenario {
        FixtureScenario(
            id: .patch,
            title: "Patch",
            summary: "Patch results: a small diff, a long one, a new file, and a failed patch.",
            screen: .init(
                title: "Patch",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: patchMessages,
                toolIndex: patchToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Patch fixture",
                bannerDetail: "Each patch result as the server sends it.",
                accessibilityID: "fixture.footer.patch"))
    }

    private static let patchCases: [(id: String, input: JSONValue, diff: String?, error: String?)] = {
        let small = """
            --- a/Sources/App.swift
            +++ b/Sources/App.swift
            @@ -10,7 +10,7 @@ struct App {
                 let name: String
                 var count = 0
             
            -    func greet() -> String { "Hello" }
            +    func greet() -> String { "Hello, \\(name)" }
             
                 func reset() {
                     count = 0
            """
        let long = (["--- a/Sources/Store/Settings.swift", "+++ b/Sources/Store/Settings.swift",
                     "@@ -1,40 +1,44 @@"]
            + (1...40).flatMap { index -> [String] in
                index % 5 == 0
                    ? ["-    var option\(index) = false", "+    var option\(index) = true",
                       "+    // option \(index) is on by default, and a long comment that runs past the edge of the screen"]
                    : ["     var setting\(index) = \(index)"]
            }).joined(separator: "\n")
        let newFile = """
            --- a/Docs/NOTES.md
            +++ b/Docs/NOTES.md
            @@ -0,0 +1,4 @@
            +# Notes
            +
            +First line.
            +Second line.
            """
        func input(_ path: String, _ edits: Int) -> JSONValue {
            .object(["path": .string(path), "patches": .array(Array(repeating: .object(["operation": .string("replace")]), count: edits))])
        }
        return [
            ("tool-patch-small", input("Sources/App.swift", 1), small, nil),
            ("tool-patch-long", input("Sources/Store/Settings.swift", 8), long, nil),
            ("tool-patch-new", input("Docs/NOTES.md", 1), newFile, nil),
            ("tool-patch-failed", input("Sources/App.swift", 1), nil,
             "oldText not found in Sources/App.swift: no line matches \"func greet() -> String { \"Hi\" }\""),
        ]
    }()

    static var patchMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-patch-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Four edits:")])]
                    + patchCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string("patch"), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in patchCases.enumerated() {
            var result: [String: JSONValue] = ["tool_use_id": .string(item.id)]
            if let error = item.error {
                result["content"] = .string(error)
                result["is_error"] = .bool(true)
            } else {
                // The receipt as PatchTool writes it; the first file looks generated.
                let warning = index == 0
                    ? "\n<warning>This file appears to be auto-generated. Edits may be overwritten.</warning>" : ""
                result["content"] = .string("<patches_applied>all</patches_applied>\(warning)\n<diff>\n\(item.diff ?? "")</diff>")
            }
            messages.append(.init(
                message_id: "m-patch-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: .object(result),
                display_data: item.diff.map { diff in
                    .object(["path": item.input["path"] ?? .null, "diff": .string(diff)])
                },
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var patchToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: patchCases.map { ($0.id, ToolUseRef(name: "patch", input: $0.input)) })
    }

    static var errorScenario: FixtureScenario {
        FixtureScenario(
            id: .error,
            title: "Error",
            summary: "Conversation error surface with a failed bash result and dismiss affordance.",
            screen: .init(
                title: "Error",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: "Storage write failed — queued messages may not survive a restart",
                messages: errorMessages,
                toolIndex: errorToolIndex,
                streamingText: "",
                statePayload: .object([
                    "type": .string("error"),
                    "message": .string("Server returned malformed tool output."),
                    "error_kind": .string("invalid_response"),
                ]),
                presentationMode: "error",
                requiresAction: false,
                bannerStyle: .error,
                bannerTitle: "Error fixture",
                bannerDetail: "Uses the real error card copy and failed tool result styling.",
                accessibilityID: "fixture.footer.error"))
    }

    static var offlineScenario: FixtureScenario {
        FixtureScenario(
            id: .offline,
            title: "Offline",
            summary: "Offline banner, cached transcript, and disabled question/resolution surface.",
            screen: .init(
                title: "Offline",
                isOnline: false,
                cacheNote: "Cached 8m ago",
                connectionNote: nil,
                storageWarning: nil,
                messages: baseMessages,
                toolIndex: baseToolIndex,
                streamingText: "",
                statePayload: .object([
                    "type": .string("awaiting_user_response"),
                    "questions": .array([
                        .object([
                            "question": .string("Which fixture state should ship first?"),
                            "header": .string("Prioritization"),
                            "options": .array([
                                .object([
                                    "label": .string("Normal"),
                                    "description": .string("Happy-path deterministic transcript"),
                                ]),
                                .object([
                                    "label": .string("Offline"),
                                    "description": .string("Cached transcript with disabled actions"),
                                ]),
                            ]),
                            "multiSelect": .bool(false),
                        ]),
                    ]),
                ]),
                presentationMode: "needs_action",
                requiresAction: true,
                bannerStyle: .warning,
                bannerTitle: "Offline fixture",
                bannerDetail: "Shows read-only needs-action copy when the device has no network path.",
                accessibilityID: "fixture.footer.offline"))
    }

    static var cachedScenario: FixtureScenario {
        FixtureScenario(
            id: .cached,
            title: "Cached",
            summary: "Warm cached transcript with an explicit staleness note.",
            screen: .init(
                title: "Cached",
                isOnline: true,
                cacheNote: "Cached 2h ago",
                connectionNote: "Connection lost — reconnecting…",
                storageWarning: nil,
                messages: baseMessages,
                toolIndex: baseToolIndex,
                streamingText: "",
                statePayload: .object([
                    "type": .string("awaiting_recovery"),
                    "message": .string("Replaying deterministic event log…"),
                ]),
                presentationMode: "working",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Cached fixture",
                bannerDetail: "Use this to validate stale-data affordances without a live SSE stream.",
                accessibilityID: "fixture.footer.cached"))
    }

    static var readOnlyScenario: FixtureScenario {
        FixtureScenario(
            id: .readOnly,
            title: "Read-only",
            summary: "Archived/done visual stance without editable controls.",
            screen: .init(
                title: "Read-only",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: baseMessages,
                toolIndex: baseToolIndex,
                streamingText: "",
                statePayload: .object([
                    "type": .string("awaiting_task_approval"),
                    "title": .string("Inspect deterministic fixture harness"),
                    "priority": .string("p2"),
                    "plan": .string("Exercise the real native task approval presentation without a live session."),
                ]),
                presentationMode: "needs_action",
                requiresAction: true,
                bannerStyle: .info,
                bannerTitle: "Read-only fixture",
                bannerDetail: "Composer is intentionally absent; transcript and state visuals stay readable.",
                accessibilityID: "fixture.footer.readOnly"))
    }

    internal static var outboxEntries: [OutboxEntry] {
        let fixedDate = Date(timeIntervalSince1970: 1_735_786_800)
        return [
            .init(localId: "outbox-pending", conversationId: "fixture-conv", text: "Queued offline", images: [], status: .pending, acceptedByServer: false, createdAt: fixedDate, acceptedAt: nil, lastError: nil, attemptCount: 0),
            .init(localId: "outbox-accepted", conversationId: "fixture-conv", text: "Awaiting confirmation", images: [], status: .pending, acceptedByServer: true, createdAt: fixedDate, acceptedAt: fixedDate, lastError: nil, attemptCount: 1),
            .init(localId: "outbox-steering", conversationId: "fixture-conv", text: "Queued after turn", images: [], status: .steeringQueued, acceptedByServer: true, createdAt: fixedDate, acceptedAt: fixedDate, lastError: nil, attemptCount: 1),
            .init(localId: "outbox-failed", conversationId: "fixture-conv", text: "Retryable message", images: [], status: .failed, acceptedByServer: false, createdAt: fixedDate, acceptedAt: nil, lastError: "Deterministic send failure", attemptCount: 2),
            .init(localId: "outbox-recoverable", conversationId: "fixture-conv", text: "Accepted but not reflected", images: [], status: .recoverableInconsistency, acceptedByServer: true, createdAt: fixedDate, acceptedAt: fixedDate, lastError: "Awaiting authoritative history", attemptCount: 1),
        ]
    }

    static let validPixelPNG =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="

    static var baseMessages: [Message] {
        [
            .init(
                message_id: "m-user-1",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "user",
                content: .object([
                    "text": .string("Please review this **deterministic** fixture run."),
                    "images": .array([
                        .object([
                            "media_type": .string("image/png"),
                            "data": .string(validPixelPNG),
                        ]),
                        .object([
                            "media_type": .string("image/png"),
                            "data": .string("not-valid-base64"),
                        ]),
                    ]),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:04:05Z", origin: .userApi),
            .init(
                message_id: "m-internal-input",
                conversation_id: "fixture-conv",
                sequence_id: 2,
                message_type: "user",
                content: .object(["text": .string("Check the status for the parent conversation")]),
                display_data: nil,
                created_at: "2025-01-02T03:04:05Z",
                origin: .internalConversation(productConversationId: "pc-parent", transcriptId: "parent-row")),
            .init(
                message_id: "m-historical-input",
                conversation_id: "fixture-conv",
                sequence_id: 3,
                message_type: "user",
                content: .object(["text": .string("Cached input with no verified sender")]),
                display_data: nil,
                created_at: "2025-01-02T03:04:05Z"),
            .init(
                message_id: "m-skill",
                conversation_id: "fixture-conv",
                sequence_id: 4,
                message_type: "skill",
                content: .object([
                    "trigger": .string("/phoenix-development"),
                    "name": .string("phoenix-development"),
                    "body": .string("Expanded skill prompt must not appear in transcript"),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:04:06Z",
                origin: .internalConversation(productConversationId: "pc-parent", transcriptId: "parent-row")),
            .init(
                message_id: "m-system",
                conversation_id: "fixture-conv",
                sequence_id: 5,
                message_type: "system",
                content: .object(["text": .string("Deterministic system note")]),
                display_data: nil,
                created_at: "2025-01-02T03:04:07Z"),
            .init(
                message_id: "m-continuation",
                conversation_id: "fixture-conv",
                sequence_id: 6,
                message_type: "continuation",
                content: .object(["text": .string("Continued from an earlier transcript")]),
                display_data: nil,
                created_at: "2025-01-02T03:04:08Z"),
            .init(
                message_id: "m-agent-1",
                conversation_id: "fixture-conv",
                sequence_id: 7,
                message_type: "agent",
                content: .array([
                    .object([
                        "type": .string("text"),
                        "text": .string("Here is real Markdown:\n\n- item one\n- item two\n- `code`"),
                    ]),
                    .object([
                        "type": .string("tool_use"),
                        "id": .string("tool-think-1"),
                        "name": .string("think"),
                        "input": .object([
                            "thoughts": .string("Reason through the review before changing code."),
                        ]),
                    ]),
                    .object([
                        "type": .string("tool_use"),
                        "id": .string("tool-bash-1"),
                        "name": .string("bash"),
                        "display": .string("swift test --filter FixtureHarness"),
                        "input": .object([
                            "op": .string("run"),
                            "cmd": .string("swift test --filter FixtureHarness"),
                            "label": .string("fixture-validation"),
                        ]),
                    ]),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
            .init(
                message_id: "m-tool-1",
                conversation_id: "fixture-conv",
                sequence_id: 8,
                message_type: "tool",
                content: .object([
                    "tool_use_id": .string("tool-bash-1"),
                    "content": .string(#"{"status":"exited","exit_code":0,"duration_ms":420,"lines":[{"bytes":"Fixture harness validated"},{"bytes":"8 scenarios loaded"}]}"#),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:04:16Z"),
        ]
    }

    static var baseToolIndex: [String: ToolUseRef] {
        [
            "tool-think-1": .init(name: "think", input: .object([
                "thoughts": .string("Reason through the review before changing code."),
            ])),
            "tool-bash-1": .init(name: "bash", input: .object([
                "op": .string("run"),
                "cmd": .string("swift test --filter FixtureHarness"),
                "label": .string("fixture-validation"),
            ])),
        ]
    }

    static var malformedMessages: [Message] {
        [
            baseMessages[0],
            .init(
                message_id: "m-agent-malformed",
                conversation_id: "fixture-conv",
                sequence_id: 2,
                message_type: "agent",
                content: .array([
                    .object([
                        "type": .string("future_block"),
                        "payload": .object(["alpha": .number(1)]),
                    ]),
                    .object([
                        "type": .string("tool_use"),
                        "id": .string("tool-unknown-1"),
                        "name": .string("future_tool"),
                        "input": .object(["alpha": .string("beta")]),
                    ]),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:05:00Z"),
            .init(
                message_id: "m-tool-malformed",
                conversation_id: "fixture-conv",
                sequence_id: 3,
                message_type: "tool",
                content: .object([
                    "tool_use_id": .string("tool-unknown-1"),
                    "content": .string("raw fallback output\nsecond line"),
                    "is_error": .bool(true),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:05:01Z"),
        ]
    }

    static var malformedToolIndex: [String: ToolUseRef] {
        [
            "tool-unknown-1": .init(name: "future_tool", input: .object(["alpha": .string("beta")]))
        ]
    }

    static var errorMessages: [Message] {
        [
            baseMessages[0],
            .init(
                message_id: "m-agent-error",
                conversation_id: "fixture-conv",
                sequence_id: 2,
                message_type: "agent",
                content: .array([
                    .object([
                        "type": .string("text"),
                        "text": .string("The tool failed; inspect the real error surface below."),
                    ]),
                    .object([
                        "type": .string("tool_use"),
                        "id": .string("tool-bash-error"),
                        "name": .string("bash"),
                        "display": .string("cargo test fixture_harness"),
                        "input": .object([
                            "op": .string("run"),
                            "cmd": .string("cargo test fixture_harness"),
                        ]),
                    ]),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:06:00Z"),
            .init(
                message_id: "m-tool-error",
                conversation_id: "fixture-conv",
                sequence_id: 3,
                message_type: "tool",
                content: .object([
                    "tool_use_id": .string("tool-bash-error"),
                    "content": .string(#"{"status":"tombstoned","final_cause":"killed","signal_number":15,"lines":[{"bytes":"Compiling fixture harness…"}],"error_message":"Timed out waiting for fixture output"}"#),
                    "is_error": .bool(true),
                ]),
                display_data: nil,
                created_at: "2025-01-02T03:06:01Z"),
        ]
    }

    static var errorToolIndex: [String: ToolUseRef] {
        [
            "tool-bash-error": .init(name: "bash", input: .object([
                "op": .string("run"),
                "cmd": .string("cargo test fixture_harness"),
            ])),
        ]
    }

}
#endif
