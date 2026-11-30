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
                    .lineLimit(3)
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

struct ErrorStateCard: View {
    let message: String
    let dismissible: Bool
    let dismissDisabled: Bool
    let onDismiss: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label("Agent error", systemImage: "exclamationmark.triangle.fill")
                .font(.callout.bold())
                .foregroundStyle(.red)
            Text(message)
                .font(.callout)
                .lineLimit(4)
            if dismissible {
                HStack {
                    Spacer()
                    Button("Dismiss error", action: onDismiss)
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

/// Status wording that never exposes a protocol identifier (REQ-IOS-011).
/// Text supplied by the server is shown verbatim.
enum StateDetailText {
    enum Unrecognized: Equatable {
        case none
        case working(String)
        case needsAction(title: String, footnote: String)
        case error(String)
    }

    static let unrecognizedError = "Something went wrong. See the web UI."

    static func tool(name: String, pending: Int) -> String {
        pending == 1
            ? "Running \(name.replacingOccurrences(of: "_", with: " "))"
            : "\(pending) tools pending"
    }

    static func unrecognized(
        presentationMode: String, agentWorking: Bool, state: JSONValue?
    ) -> Unrecognized {
        if presentationMode == "error" {
            return .error(StateDetailBody.fallbackErrorMessage(type: "", state: state))
        }
        if presentationMode == "needs_action" {
            return .needsAction(
                title: "Action needed", footnote: "Handle this from the web UI.")
        }
        return agentWorking ? .working("Working…") : .none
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
    @State private var contentHeight: CGFloat = 0
    @State private var focusedField: AnyHashable?

    static func height(content: CGFloat, available: CGFloat) -> CGFloat {
        min(content, max(120, available * 0.5))
    }

    private var height: CGFloat {
        Self.height(content: contentHeight, available: availableHeight)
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
            .frame(height: height)
            .scrollBounceBehavior(.basedOnSize)
            .onPreferenceChange(StateCardHeightKey.self) { contentHeight = $0 }
            .onChange(of: focusedField) { reveal(proxy) }
            .onChange(of: height) { reveal(proxy) }
        }
    }

    private func reveal(_ proxy: ScrollViewProxy) {
        if let focusedField { proxy.scrollTo(focusedField) }
    }
}

private struct StateCardHeightKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) {
        value = max(value, nextValue())
    }
}

/// Rendered between the transcript and the composer. Quiet when idle.
struct StateDetailView: View {
    @Environment(AppModel.self) private var model
    let session: ConversationSession
    /// Height left for the screen between its bars and the keyboard.
    var availableHeight: CGFloat = .infinity

    nonisolated static func fallbackErrorMessage(type: String, state: JSONValue?) -> String {
        StateDetailBody.fallbackErrorMessage(type: type, state: state)
    }

    var body: some View {
        StateDetailBody(
            state: session.typedState,
            presentationMode: session.presentationMode ?? "idle",
            agentWorking: session.agentWorking,
            isOnline: model.connectivity.isOnline,
            acceptsActions: session.acceptsConversationActions,
            busy: session.actionInFlight != nil,
            convState: session.convState,
            availableHeight: availableHeight,
            resolveNavigation: { successorConversationId in
                model.resolvedNavigationConversationId(
                    aggregateId: model.listStore.aggregateId(forTranscriptRowId: successorConversationId),
                    latestTranscriptRowId: successorConversationId)
            },
            onAction: { session.perform($0) })
    }
}

private struct QuestionPresentationIdentity: Hashable {
    let requestId: String?
    let legacyQuestions: [UserQuestion]
}

struct StateDetailBody: View {
    let state: ConversationState
    let presentationMode: String
    let agentWorking: Bool
    let isOnline: Bool
    let acceptsActions: Bool
    let busy: Bool
    let convState: JSONValue?
    var availableHeight: CGFloat = .infinity
    let resolveNavigation: (String) -> String
    let onAction: (ConversationAction) -> Void
    @State private var confirmEmptyQuestionDismissal = false

    var body: some View {
        switch state {
        case .toolExecuting(let toolName, let pending, let completed):
            workingRow {
                HStack(spacing: 4) {
                    Text(StateDetailText.tool(name: toolName, pending: pending))
                        .font(.caption.bold())
                    // Queue depth per REQ-API-011: evidence of progress.
                    Text(completed > 0 ? "\(completed) done" : "")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

        case .llmRequesting(let attempt):
            workingRow {
                Text(attempt > 1 ? "Thinking… (attempt \(attempt))" : "Thinking…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

        case .serverOverloadRetrying(let attempt, let maxAttempts, let retryAt, _):
            workingRow {
                TimelineView(.periodic(from: .now, by: 1)) { context in
                    Text(Self.overloadRetryText(
                        attempt: attempt,
                        maxAttempts: maxAttempts,
                        retryAt: retryAt,
                        now: context.date))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

        case .awaitingSubAgents(let pending, let completed):
            workingRow {
                Text("Sub-agents: \(completed) done, \(pending) running")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

        case .awaitingUserResponse(let questions, let requestId):
            if questions.isEmpty {
                BoundedStateCard(availableHeight: availableHeight) {
                    emptyQuestionCard(requestId: requestId)
                }
            } else {
                BoundedStateCard(availableHeight: availableHeight) {
                    QuestionCardBody(
                    questions: questions,
                    isOnline: isOnline,
                    acceptsActions: acceptsActions,
                    busy: busy,
                    onAnswer: {
                        onAction(.respondToQuestions(requestId: requestId, answers: $0))
                    },
                    onDismiss: { onAction(.dismissQuestion(requestId: requestId)) })
                    .id(QuestionPresentationIdentity(
                        requestId: requestId,
                        legacyQuestions: requestId == nil ? questions : []))
                }
            }

        case .awaitingTaskApproval(let title, let priority, let plan):
            BoundedStateCard(availableHeight: availableHeight) {
              TaskApprovalCardBody(
                title: title,
                priority: priority,
                plan: plan,
                isOnline: isOnline,
                acceptsActions: acceptsActions,
                busy: busy,
                onReject: { onAction(.rejectTask) },
                onFeedback: { onAction(.provideTaskFeedback($0)) },
                onApproveHere: {
                    onAction(.approveTask(handoff: .continueInCurrentConversation))
                },
                onApproveFresh: {
                    onAction(.approveTask(handoff: .startFreshWorkConversation))
                })
            }

        case .awaitingRecovery(let message):
            workingRow {
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

        case .provisioning:
            workingRow {
                Text("Preparing conversation…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

        case .error(let message, _):
            errorCard(message: message)

        case .creationFailed(let message):
            errorCard(message: message, dismissible: false)

        case .contextExhausted(let summary):
            if presentationMode != "done" {
                needsActionCard(
                    icon: "arrow.triangle.2.circlepath",
                    title: "Context exhausted",
                    detail: summary,
                    footnote: "Continue this work from the web UI.")
            }

        case .cancelling, .cancellingTool, .cancellingSubAgents:
            workingRow {
                Text("Cancelling…")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

        case .other:
            fallbackState()

        case .unknown:
            fallbackState()

        case .handedOff(let successorConversationId):
            if let successorConversationId {
                NavigationLink(value: resolveNavigation(successorConversationId)) {
                    Label("Open new conversation", systemImage: "arrow.right.circle")
                }
                .font(.callout.bold())
            }

        case .idle, .awaitingLlm, .awaitingContinuation, .terminal:
            if agentWorking {
                workingRow {
                    Text("Working…")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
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
            ?? StateDetailText.unrecognizedError
    }

    @ViewBuilder
    private func fallbackState() -> some View {
        switch StateDetailText.unrecognized(
            presentationMode: presentationMode, agentWorking: agentWorking, state: convState)
        {
        case .error(let message):
            errorCard(message: message, dismissible: false)
        case .needsAction(let title, let footnote):
            needsActionCard(
                icon: "person.crop.circle.badge.exclamationmark",
                title: title,
                detail: nil,
                footnote: footnote)
        case .working(let text):
            workingRow {
                Text(text)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        case .none:
            EmptyView()
        }
    }

    private func workingRow(@ViewBuilder _ content: @escaping () -> some View) -> some View {
        WorkingStateRow(content: content)
    }

    private func needsActionCard(
        icon: String, title: String, detail: String?, footnote: String
    ) -> some View {
        BoundedStateCard(availableHeight: availableHeight) {
            NeedsActionStateCard(
                icon: icon, title: title, detail: detail, footnote: footnote)
        }
    }

    private func errorCard(message: String, dismissible: Bool = true) -> some View {
        BoundedStateCard(availableHeight: availableHeight) {
            ErrorStateCard(
                message: message,
                dismissible: dismissible,
                dismissDisabled: !isOnline
                    || !acceptsActions
                    || busy,
                onDismiss: { onAction(.dismissError) })
        }
    }

    private func emptyQuestionCard(requestId: String?) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("The agent is waiting for a response", systemImage: "questionmark.bubble")
                .font(.callout.bold())
            Text("The question payload is empty. Dismiss it to unblock the conversation.")
                .font(.caption2)
                .foregroundStyle(.secondary)
            HStack {
                Spacer()
                Button("Dismiss question") {
                    confirmEmptyQuestionDismissal = true
                }
                .font(.callout.bold())
                .disabled(!isOnline || busy)
            }
            if !isOnline {
                Text("Offline — dismissal needs a connection and is never queued.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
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
            "Dismiss this unanswered prompt?",
            isPresented: $confirmEmptyQuestionDismissal,
            titleVisibility: .visible
        ) {
            Button("Dismiss question", role: .destructive) {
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
        TaskApprovalCardBody(
            title: title,
            priority: priority,
            plan: plan,
            isOnline: model.connectivity.isOnline,
            acceptsActions: session.acceptsConversationActions,
            busy: session.actionInFlight != nil,
            onReject: { session.perform(.rejectTask) },
            onFeedback: { session.perform(.provideTaskFeedback($0)) },
            onApproveHere: {
                session.perform(.approveTask(handoff: .continueInCurrentConversation))
            },
            onApproveFresh: {
                session.perform(.approveTask(handoff: .startFreshWorkConversation))
            })
    }
}

struct TaskApprovalCardBody: View {
    let title: String
    let priority: String
    let plan: String
    let isOnline: Bool
    let acceptsActions: Bool
    let busy: Bool
    let onReject: () -> Void
    let onFeedback: (TaskFeedback) -> Void
    let onApproveHere: () -> Void
    let onApproveFresh: () -> Void

    @State private var planExpanded = false
    @State private var showFeedbackField = false
    @State private var feedbackText = ""
    @State private var confirmReject = false
    @FocusState private var feedbackFocused: Bool
    @Environment(\.revealInStateCard) private var reveal

    private var actionable: Bool { isOnline && acceptsActions && !busy }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Label("Task plan awaiting approval", systemImage: "checklist")
                    .font(.callout.bold())
                Spacer()
                if busy {
                    ProgressView().controlSize(.small)
                }
            }

            HStack(spacing: 6) {
                Text(title.isEmpty ? "(untitled task)" : title)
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
                    Button(planExpanded ? "Show less" : "Show full plan") {
                        withAnimation(.easeInOut(duration: 0.15)) {
                            planExpanded.toggle()
                        }
                    }
                    .font(.caption.bold())
                }
            }

            if showFeedbackField {
                TextField("What should change?", text: $feedbackText, axis: .vertical)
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
                Button("Reject", role: .destructive) {
                    confirmReject = true
                }
                .disabled(!actionable)

                Button(showFeedbackField ? "Send changes" : "Request changes") {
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
                    Button("Start here", action: onApproveHere)
                    Button("New chat", action: onApproveFresh)
                } label: {
                    Label("Approve…", systemImage: "checkmark")
                }
                .buttonStyle(.borderedProminent)
                .disabled(!actionable)
            }
            .font(.callout)

            if !isOnline {
                Text("Offline — approval needs a connection and is never queued.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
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
            "Reject this task plan?",
            isPresented: $confirmReject, titleVisibility: .visible
        ) {
            Button("Reject plan", role: .destructive, action: onReject)
        }
    }
}
