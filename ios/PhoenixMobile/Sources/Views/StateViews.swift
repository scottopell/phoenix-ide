import SwiftUI

// State-detail rendering falls into three visual families: working detail,
// needs-action cards, and error cards.

struct WorkingStateRow<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        HStack(spacing: 8) {
            ProgressView()
                .controlSize(.small)
            content()
            Spacer()
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .accessibilityIdentifier("state.working")
    }
}

struct NeedsActionStateCard: View {
    let icon: String
    let title: String
    let detail: String?
    let footnote: String

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Label(title, systemImage: icon)
                .font(.callout.bold())
            if let detail {
                Text(detail)
                    .font(.callout)
                    .textSelection(.enabled)
            }
            Text(footnote)
                .font(.caption2)
                .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(Color.blue.opacity(0.1))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(Color.blue.opacity(0.35), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .accessibilityIdentifier("state.needsAction")
    }
}

/// A context-exhausted conversation: the handoff it continues with, and Continue.
struct ContinuationCard: View {
    let summary: String?
    let isOnline: Bool
    let readiness: ActionReadiness
    let busy: Bool
    let onContinue: (String) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Label(StateCardText.continuationTitle, systemImage: "arrow.triangle.2.circlepath")
                    .font(.callout.bold())
                Spacer()
                if busy { ProgressView().controlSize(.small) }
            }
            if let summary {
                Text(summary)
                    .font(.callout)
                    .textSelection(.enabled)
            } else {
                Text(StateCardText.loadingHandoff)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            HStack {
                Spacer()
                Button(StateCardText.continueHere) {
                    if let summary { onContinue(summary) }
                }
                .buttonStyle(.borderedProminent)
                .disabled(summary == nil || !isOnline || readiness != .ready || busy)
                .accessibilityIdentifier("state.continue")
            }
            .font(.callout)
            Text(StateCardText.continuationFootnote)
                .font(.caption2)
                .foregroundStyle(.secondary)
            StateActionNote(isOnline: isOnline, readiness: readiness, offline: StateCardText.continuationOffline)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(Color.blue.opacity(0.1))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(Color.blue.opacity(0.35), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .accessibilityIdentifier("state.continuation")
    }
}

/// A continuation step that failed: what happened, and the button that tries it again.
struct ContinuationFailedCard: View {
    let title: String
    let message: String
    let button: String
    let buttonID: String
    let isOnline: Bool
    let readiness: ActionReadiness
    let busy: Bool
    let onRetry: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Label(title, systemImage: "exclamationmark.triangle.fill")
                    .font(.callout.bold())
                    .foregroundStyle(.red)
                Spacer()
                if busy { ProgressView().controlSize(.small) }
            }
            Text(message)
                .font(.callout)
            HStack {
                Spacer()
                Button(button, action: onRetry)
                    .font(.callout.bold())
                    .disabled(!isOnline || readiness != .ready || busy)
                    .accessibilityIdentifier(buttonID)
            }
            StateActionNote(isOnline: isOnline, readiness: readiness, offline: StateCardText.continuationOffline)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(Color.red.opacity(0.08))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(Color.red.opacity(0.35), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .accessibilityIdentifier("state.continuationFailed")
    }
}

struct ErrorStateCard: View {
    let message: String
    let dismissible: Bool
    let dismissDisabled: Bool
    let onDismiss: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label(StateCardText.errorTitle, systemImage: "exclamationmark.triangle.fill")
                .font(.callout.bold())
                .foregroundStyle(.red)
            Text(message)
                .font(.callout)
            if dismissible {
                HStack {
                    Spacer()
                    Button(StateCardText.dismissError, action: onDismiss)
                        .font(.callout.bold())
                        .disabled(dismissDisabled)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(Color.red.opacity(0.08))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(Color.red.opacity(0.35), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .accessibilityIdentifier("state.error")
    }
}

/// Why a state card's controls cannot act: offline, or a cached state not yet confirmed.
struct StateActionNote: View {
    let isOnline: Bool
    let readiness: ActionReadiness
    let offline: String

    var body: some View {
        if let text = !isOnline ? offline : readiness == .confirming ? StateCardText.confirming : nil {
            Text(text)
                .font(.caption2)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("state.actionNote")
        }
    }
}

private struct RevealInStateCardKey: EnvironmentKey {
    static let defaultValue: (AnyHashable?) -> Void = { _ in }
}

extension EnvironmentValues {
    /// Called by a card with the id of its focused field, or nil.
    var revealInStateCard: (AnyHashable?) -> Void {
        get { self[RevealInStateCardKey.self] }
        set { self[RevealInStateCardKey.self] = newValue }
    }
}

/// Keeps a needs-action or error card from pushing the composer off screen.
/// The card always lives in the same ScrollView, so a change of available
/// height never resets what the user has entered in it.
struct BoundedStateCard<Content: View>: View {
    let availableHeight: CGFloat
    @ViewBuilder let content: () -> Content
    @State private var focusedField: AnyHashable?

    static func limit(available: CGFloat) -> CGFloat {
        max(120, available * 0.5)
    }

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                content()
                    .environment(\.revealInStateCard) { focusedField = $0 }
                    .background(GeometryReader { geometry in
                        Color.clear.preference(
                            key: StateCardHeightKey.self, value: geometry.size.height)
                    })
            }
            .scrollBounceBehavior(.basedOnSize)
            // A ScrollView's ideal height is its content's, so the card has its
            // height in the first layout pass, without measuring itself.
            .frame(maxHeight: Self.limit(available: availableHeight))
            .fixedSize(horizontal: false, vertical: true)
            .background(GeometryReader { geometry in
                Color.clear.onChange(of: geometry.size.height) { reveal(proxy) }
            })
            .onChange(of: focusedField) { reveal(proxy) }
        }
    }

    private func reveal(_ proxy: ScrollViewProxy) {
        if let focusedField { proxy.scrollTo(focusedField) }
    }
}

/// The full height of the card inside a `BoundedStateCard`.
struct StateCardHeightKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) {
        value = max(value, nextValue())
    }
}

/// Rendered between the transcript and the composer. Quiet when idle.
struct StateDetailView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.conversationRoute) private var route
    let session: ConversationSession
    /// Height left for the screen between its bars and the keyboard.
    var availableHeight: CGFloat = .infinity

    nonisolated static func fallbackErrorMessage(type: String, state: JSONValue?) -> String {
        StateDetailBody.fallbackErrorMessage(type: type, state: state)
    }

    /// Where the continuation of this conversation opens, once it has one.
    private var followTarget: ConversationRoute? {
        Self.followTarget(
            successor: session.successorConversationId,
            isOnline: model.connectivity.isOnline,
            resolve: { successor in
                model.resolvedNavigationConversationId(
                    aggregateId: model.listStore.aggregateId(forTranscriptRowId: successor),
                    latestTranscriptRowId: successor)
            },
            isCached: { ConversationSession.hasCachedSnapshot(conversationId: $0) })
            .map { ConversationRoute($0) }
    }

    /// Online, the successor opens where the list resolves it. Offline, only the successor
    /// itself is followed, and only when this device has read it; otherwise this transcript
    /// stays, never a cached fallback of the product, which can lead back here.
    static func followTarget(
        successor: String?, isOnline: Bool, resolve: (String) -> String, isCached: (String) -> Bool
    ) -> String? {
        guard let successor else { return nil }
        if isOnline { return resolve(successor) }
        return isCached(successor) ? successor : nil
    }

    var body: some View {
        StateDetailBody(
            state: session.typedState,
            presentationMode: session.presentationMode ?? "idle",
            agentWorking: session.agentWorking,
            isOnline: model.connectivity.isOnline,
            readiness: session.actionReadiness,
            busy: session.actionInFlight != nil,
            convState: session.convState,
            availableHeight: availableHeight,
            subAgentActivity: session.subAgentActivity,
            continuedIn: session.conversation?.continued_in_conv_id,
            openingPending: session.continuationOpeningPending,
            ownOpeningPending: session.openingRetryPredecessor.map { $0 != session.conversationId } ?? false,
            openingRetryPredecessor: session.openingRetryPredecessor,
            summaryMessageID: session.continuationSummaryMessageID,
            resolveNavigation: { successorConversationId in
                model.resolvedNavigationConversationId(
                    aggregateId: model.listStore.aggregateId(forTranscriptRowId: successorConversationId),
                    latestTranscriptRowId: successorConversationId)
            },
            onAction: session.actions(session.current))
        .onChange(of: session.continuedInto) {
            if let next = session.takeContinuation() { model.pendingOpenConversationId = next }
        }
        // A conversation that continued is followed to its continuation, as the web follows
        // the product conversation.
        // Watched by where it leads, not only by the successor's id: offline it leads
        // nowhere until the successor is cached.
        .onChange(of: followTarget, initial: true) {
            guard let followTarget, let route, followTarget != route else { return }
            model.continuationToFollow = ContinuationFollow(from: route, to: followTarget)
        }
    }
}

struct StateDetailBody: View {
    let state: ConversationState
    let presentationMode: String
    let agentWorking: Bool
    let isOnline: Bool
    let readiness: ActionReadiness
    let busy: Bool
    let convState: JSONValue?
    var availableHeight: CGFloat = .infinity
    var subAgentActivity: [String: SubAgentActivity] = [:]
    var continuedIn: String? = nil
    var openingPending = false
    /// This conversation is a continuation whose opening was not sent.
    var ownOpeningPending = false
    /// The conversation whose continuation's opening a retry sends.
    var openingRetryPredecessor: String? = nil
    /// The generated summary a Continue names, when the transcript has it.
    var summaryMessageID: String? = nil
    let resolveNavigation: (String) -> String
    let onAction: (ConversationAction) -> Void
    @State private var confirmEmptyQuestionDismissal = false

    private var detail: StateDetail {
        .resolve(
            state: state, presentationMode: presentationMode,
            agentWorking: agentWorking, payload: convState,
            subAgentActivity: subAgentActivity, continuedIn: continuedIn, openingPending: openingPending,
            ownOpeningPending: ownOpeningPending)
    }

    var body: some View {
        switch detail {
        case .none:
            EmptyView()
        case .working(let line, let completed):
            WorkingStateRow {
                HStack(spacing: 4) {
                    lineView(line)
                    if let completed {
                        Text(completed)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        case .card(let card):
            BoundedStateCard(availableHeight: availableHeight) { cardView(card) }
                .id(card.identity)
        case .openConversation(let successorConversationId):
            NavigationLink(value: ConversationRoute(resolveNavigation(successorConversationId))) {
                Label(StateCardText.openConversation, systemImage: "arrow.right.circle")
            }
            .font(.callout.bold())
        }
    }

    @ViewBuilder
    private func lineView(_ line: StateDetail.Line) -> some View {
        switch line {
        case .tool(let text):
            Text(text).font(.caption.bold())
        case .status(let text):
            Text(text).font(.caption).foregroundStyle(.secondary)
        case .overloadRetry:
            TimelineView(.periodic(from: .now, by: 1)) { context in
                Text(line.text(now: context.date))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        case .subAgents(let summary, let children):
            VStack(alignment: .leading, spacing: 2) {
                Text(summary).font(.caption).foregroundStyle(.secondary)
                TimelineView(.periodic(from: .now, by: 1)) { context in
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(children) { child in
                            Text(child.text(now: context.date))
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                    }
                }
            }
        }
    }

    @ViewBuilder
    private func cardView(_ card: StateDetail.Card) -> some View {
        switch card {
        case .questions(let questions, let requestId):
            QuestionCardBody(
                questions: questions,
                isOnline: isOnline,
                readiness: readiness,
                busy: busy,
                onAnswer: { onAction(.respondToQuestions(requestId: requestId, answers: $0, annotations: $1)) },
                onDismiss: { onAction(.dismissQuestion(requestId: requestId)) })
        case .emptyQuestions(let requestId):
            emptyQuestionCard(requestId: requestId)
        case .taskApproval(let title, let priority, let plan):
            TaskApprovalCardBody(
                title: title,
                priority: priority,
                plan: plan,
                isOnline: isOnline,
                readiness: readiness,
                busy: busy,
                onReject: { onAction(.rejectTask) },
                onFeedback: { onAction(.provideTaskFeedback($0)) },
                onApproveHere: {
                    onAction(.approveTask(handoff: .continueInCurrentConversation))
                },
                onApproveCompact: {
                    onAction(.approveTask(handoff: .compactAndContinue))
                })
        case .needsAction(let icon, let title, let detail, let footnote):
            NeedsActionStateCard(icon: icon, title: title, detail: detail, footnote: footnote)
        case .continuation(let summary):
            ContinuationCard(
                summary: summary, isOnline: isOnline, readiness: readiness, busy: busy,
                onContinue: { onAction(.continueConversation(handoff: $0, summaryMessageID: summaryMessageID)) })
        case .continuationFailed(let message):
            ContinuationFailedCard(
                title: StateCardText.continuationFailedTitle, message: message,
                button: StateCardText.retrySummary, buttonID: "state.retrySummary",
                isOnline: isOnline, readiness: readiness, busy: busy,
                onRetry: { onAction(.retryContinuationSummary) })
        case .continuationOpeningPending:
            ContinuationFailedCard(
                title: StateCardText.openingPendingTitle, message: StateCardText.openingPendingDetail,
                button: StateCardText.retryOpening, buttonID: "state.retryOpening",
                isOnline: isOnline, readiness: readiness, busy: busy,
                onRetry: {
                    if let predecessor = openingRetryPredecessor {
                        onAction(.retryContinuationOpening(predecessor: predecessor))
                    }
                })
        case .error(let message, let dismissible):
            ErrorStateCard(
                message: message,
                dismissible: dismissible,
                dismissDisabled: !isOnline || readiness != .ready || busy,
                onDismiss: { onAction(.dismissError) })
        }
    }

    nonisolated static func overloadRetryText(
        attempt: Int,
        maxAttempts: Int,
        retryAt: String?,
        now: Date
    ) -> String {
        let prefix = "Model overloaded… (attempt \(attempt)/\(maxAttempts))"
        guard let retryAt,
              let deadline = ServerTimestamp.parse(retryAt)
        else { return prefix }
        let seconds = max(0, Int(ceil(deadline.timeIntervalSince(now))))
        return "\(prefix) — retrying in \(seconds)s"
    }

    nonisolated static func fallbackErrorMessage(type: String, state: JSONValue?) -> String {
        state?["message"]?.stringValue
            ?? state?["error"]?.stringValue
            ?? state?["failure"]?["message"]?.stringValue
            ?? StateCardText.unrecognizedError
    }

    private func emptyQuestionCard(requestId: String?) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(StateCardText.emptyTitle, systemImage: "questionmark.bubble")
                .font(.callout.bold())
            Text(StateCardText.emptyDetail)
                .font(.caption2)
                .foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button(StateCardText.dismissQuestion) {
                    confirmEmptyQuestionDismissal = true
                }
                .font(.callout.bold())
                .disabled(!isOnline || readiness != .ready || busy)
            }
            StateActionNote(isOnline: isOnline, readiness: readiness, offline: StateCardText.emptyOffline)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(Color.blue.opacity(0.1))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(Color.blue.opacity(0.35), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .confirmationDialog(
            StateCardText.emptyConfirm,
            isPresented: $confirmEmptyQuestionDismissal,
            titleVisibility: .visible
        ) {
            Button(StateCardText.dismissQuestion, role: .destructive) {
                onAction(.dismissQuestion(requestId: requestId))
            }
        }
    }
}

/// Reviews and resolves a proposed task plan.
struct TaskApprovalCard: View {
    @Environment(AppModel.self) private var model
    let session: ConversationSession
    let title: String
    let priority: String
    let plan: String

    var body: some View {
        let act = session.actions(session.current)
        TaskApprovalCardBody(
            title: title,
            priority: priority,
            plan: plan,
            isOnline: model.connectivity.isOnline,
            readiness: session.actionReadiness,
            busy: session.actionInFlight != nil,
            onReject: { act(.rejectTask) },
            onFeedback: { act(.provideTaskFeedback($0)) },
            onApproveHere: {
                act(.approveTask(handoff: .continueInCurrentConversation))
            },
            onApproveCompact: {
                act(.approveTask(handoff: .compactAndContinue))
            })
    }
}

struct TaskApprovalCardBody: View {
    let title: String
    let priority: String
    let plan: String
    let isOnline: Bool
    let readiness: ActionReadiness
    let busy: Bool
    let onReject: () -> Void
    let onFeedback: (TaskFeedback) -> Void
    let onApproveHere: () -> Void
    let onApproveCompact: () -> Void

    @State private var planExpanded = false
    @State private var showFeedbackField = false
    @State private var feedbackText = ""
    @State private var confirmReject = false
    @FocusState private var feedbackFocused: Bool
    @Environment(\.revealInStateCard) private var reveal

    private var actionable: Bool { isOnline && readiness == .ready && !busy }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Label(StateCardText.taskTitle, systemImage: "checklist")
                    .font(.callout.bold())
                Spacer()
                if busy {
                    ProgressView().controlSize(.small)
                }
            }

            HStack(spacing: 6) {
                Text(title.isEmpty ? StateCardText.untitledTask : title)
                    .font(.callout)
                    .lineLimit(2)
                if !priority.isEmpty {
                    Text(priority)
                        .font(.caption2.monospaced().bold())
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1)
                        .background(Color.blue.opacity(0.15))
                        .clipShape(Capsule())
                }
            }

            if !plan.isEmpty {
                VStack(alignment: .leading, spacing: 2) {
                    Text(plan)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(planExpanded ? nil : 4)
                        .textSelection(.enabled)
                    Button(planExpanded ? StateCardText.showLess : StateCardText.showFullPlan) {
                        withAnimation(.easeInOut(duration: 0.15)) {
                            planExpanded.toggle()
                        }
                    }
                    .font(.caption.bold())
                }
            }

            if showFeedbackField {
                TextField(StateCardText.feedbackPrompt, text: $feedbackText, axis: .vertical)
                    .lineLimit(2...5)
                    .textFieldStyle(.roundedBorder)
                    .font(.callout)
                    .accessibilityIdentifier("state.taskFeedback")
                    .id("feedback")
                    .focused($feedbackFocused)
                    .onChange(of: feedbackFocused) { _, focused in
                        reveal(focused ? AnyHashable("feedback") : nil)
                    }
            }

            HStack(spacing: 10) {
                Button(StateCardText.reject, role: .destructive) {
                    confirmReject = true
                }
                .disabled(!actionable)

                Button(showFeedbackField ? StateCardText.sendChanges : StateCardText.requestChanges) {
                    if showFeedbackField {
                        guard let feedback = TaskFeedback(feedbackText) else { return }
                        onFeedback(feedback)
                    } else {
                        withAnimation(.easeInOut(duration: 0.15)) {
                            showFeedbackField = true
                        }
                    }
                }
                .disabled(!actionable
                    || (showFeedbackField
                        && feedbackText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty))

                Spacer()

                Menu {
                    Button(StateCardText.approveHere, action: onApproveHere)
                    Button(StateCardText.approveCompact, action: onApproveCompact)
                } label: {
                    Label(StateCardText.approve, systemImage: "checkmark")
                }
                .buttonStyle(.borderedProminent)
                .disabled(!actionable)
            }
            .font(.callout)

            StateActionNote(isOnline: isOnline, readiness: readiness, offline: StateCardText.taskOffline)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
        .background(Color.blue.opacity(0.1))
        .overlay(
            RoundedRectangle(cornerRadius: 10)
                .strokeBorder(Color.blue.opacity(0.35), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 10))
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("state.taskApprovalCard")
        .confirmationDialog(
            StateCardText.rejectConfirm,
            isPresented: $confirmReject, titleVisibility: .visible
        ) {
            Button(StateCardText.rejectPlan, role: .destructive, action: onReject)
        }
    }
}
