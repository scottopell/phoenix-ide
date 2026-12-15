#if DEBUG
import SwiftUI
import XCTest
@testable import PhoenixMobile

@MainActor
final class StateDetailTests: XCTestCase {
    // MARK: - One value for every state, mode and working flag

    private static let modes = ["idle", "working", "needs_action", "error", "done", "", "future_mode"]

    private static let workingLine = StateDetail.working(.status("Working…"), completed: nil)
    private static let exhausted = StateDetail.card(.continuation(summary: "some_summary"))
    private static let actionNeeded = StateDetail.card(.needsAction(
        icon: "person.crop.circle.badge.exclamationmark", title: "Action needed", detail: nil,
        footnote: "This app does not know this state yet. Handle it from the web UI."))
    private static let somethingWrong = StateDetail.card(.error(
        "Something went wrong. See the web UI.", dismissible: false))

    private struct Row {
        var state: ConversationState
        var quiet: StateDetail
        var working: StateDetail
        /// Modes in which neither of the above is shown.
        var byMode: [String: StateDetail] = [:]

        init(_ state: ConversationState, _ always: StateDetail, byMode: [String: StateDetail] = [:]) {
            self.init(state, quiet: always, working: always, byMode: byMode)
        }

        init(
            _ state: ConversationState, quiet: StateDetail, working: StateDetail,
            byMode: [String: StateDetail] = [:]
        ) {
            self.state = state
            self.quiet = quiet
            self.working = working
            self.byMode = byMode
        }
    }

    private static let question = UserQuestion(
        question: "which_one?", header: "", options: [], multiSelect: false)

    private static func status(_ text: String) -> StateDetail {
        .working(.status(text), completed: nil)
    }

    private static let rows: [Row] = [
        Row(.idle, quiet: .none, working: workingLine),
        Row(.awaitingLlm, quiet: .none, working: workingLine),
        Row(.awaitingContinuation, quiet: .none, working: workingLine),
        Row(.terminal, quiet: .none, working: workingLine),
        Row(.completed, quiet: .none, working: workingLine),
        Row(.failed(message: "child_broke"), .card(.error("child_broke", dismissible: false))),
        Row(.creationCancelled(prompt: "the_prompt"), .card(.needsAction(
            icon: "xmark.circle", title: "Conversation creation cancelled", detail: "the_prompt",
            footnote: "Start over or discard it from the web UI."))),
        Row(.recoverableContinuationFailure(message: "summary_broke", kind: .serverError),
            .card(.continuationFailed("summary_broke"))),
        Row(.recoverableContinuationFailure(message: "too_big", kind: .contextCapacityConflict), .card(.needsAction(
            icon: "arrow.triangle.2.circlepath", title: "Continuation summary failed", detail: "too_big",
            footnote: "Revise the handoff from the web UI."))),
        Row(.llmRequesting(attempt: 1), status("Thinking…")),
        Row(.llmRequesting(attempt: 3), status("Thinking… (attempt 3)")),
        Row(
            .serverOverloadRetrying(attempt: 2, maxAttempts: 5, retryAt: nil, continuationTarget: false),
            .working(.overloadRetry(attempt: 2, maxAttempts: 5, retryAt: nil), completed: nil)),
        Row(
            .toolExecuting(toolName: "keyword_search", pendingCount: 1, completedCount: 0),
            .working(.tool("Running keyword search"), completed: nil)),
        Row(
            .toolExecuting(toolName: "bash", pendingCount: 3, completedCount: 2),
            .working(.tool("3 tools pending"), completed: "2 done")),
        Row(
            .awaitingSubAgents(pendingCount: 3, completedCount: 1),
            status("Sub-agents: 1 done, 3 running")),
        Row(
            .awaitingUserResponse(questions: [question], requestId: "r"),
            .card(.questions([question], requestId: "r"))),
        Row(
            .awaitingUserResponse(questions: [], requestId: "r"),
            .card(.emptyQuestions(requestId: "r"))),
        Row(
            .awaitingTaskApproval(title: "a_title", priority: "p1", plan: "a_plan"),
            .card(.taskApproval(title: "a_title", priority: "p1", plan: "a_plan"))),
        Row(.awaitingRecovery(message: "server_said"), status("server_said")),
        Row(.provisioning(jobId: "job"), status("Preparing conversation…")),
        Row(.error(message: "tool_call failed", kind: .unknown),
            .card(.error("tool_call failed", dismissible: true))),
        Row(.creationFailed(message: "no_disk"), .card(.error("no_disk", dismissible: false))),
        Row(.contextExhausted(summary: "some_summary"), exhausted, byMode: ["done": .none]),
        Row(.cancelling, status("Cancelling…")),
        Row(.cancellingTool, status("Cancelling…")),
        Row(.cancellingSubAgents, status("Cancelling…")),
        Row(.handedOff(successorConversationId: "next"), .openConversation("next")),
        Row(.handedOff(successorConversationId: nil), .none),
        Row(
            .other(type: "made_up_state"), quiet: .none, working: workingLine,
            byMode: ["needs_action": actionNeeded, "error": somethingWrong]),
        Row(
            .unknown, quiet: .none, working: workingLine,
            byMode: ["needs_action": actionNeeded, "error": somethingWrong]),
    ]

    func testEveryStateModeAndWorkingFlagShowsExactlyOneValue() {
        for row in Self.rows {
            for mode in Self.modes {
                for working in [false, true] {
                    XCTAssertEqual(
                        StateDetail.resolve(
                            state: row.state, presentationMode: mode, agentWorking: working,
                            payload: .object(["type": .string("made_up_state")])),
                        row.byMode[mode] ?? (working ? row.working : row.quiet),
                        "\(row.state) / \(mode) / \(working)")
                }
            }
        }
    }

    func testAContinuedConversationOpensItsContinuation() {
        for mode in Self.modes {
            XCTAssertEqual(
                StateDetail.resolve(
                    state: .contextExhausted(summary: "s"), presentationMode: mode, agentWorking: false,
                    payload: nil, continuedIn: "next"),
                .openConversation("next"), mode)
        }
    }

    func testTheTableCoversEveryState() {
        // Exhaustive, so a new state does not compile until it is named here.
        func name(_ state: ConversationState) -> String {
            switch state {
            case .idle: "idle"
            case .awaitingLlm: "awaitingLlm"
            case .llmRequesting: "llmRequesting"
            case .serverOverloadRetrying: "serverOverloadRetrying"
            case .toolExecuting: "toolExecuting"
            case .awaitingSubAgents: "awaitingSubAgents"
            case .awaitingContinuation: "awaitingContinuation"
            case .awaitingUserResponse: "awaitingUserResponse"
            case .awaitingTaskApproval: "awaitingTaskApproval"
            case .awaitingRecovery: "awaitingRecovery"
            case .provisioning: "provisioning"
            case .error: "error"
            case .creationFailed: "creationFailed"
            case .creationCancelled: "creationCancelled"
            case .recoverableContinuationFailure: "recoverableContinuationFailure"
            case .completed: "completed"
            case .failed: "failed"
            case .contextExhausted: "contextExhausted"
            case .cancelling: "cancelling"
            case .cancellingTool: "cancellingTool"
            case .cancellingSubAgents: "cancellingSubAgents"
            case .terminal: "terminal"
            case .handedOff: "handedOff"
            case .other: "other"
            case .unknown: "unknown"
            }
        }
        XCTAssertEqual(Set(Self.rows.map { name($0.state) }).count, 25)
    }

    func testUnrecognizedErrorShowsTheServerMessageVerbatim() {
        for state in [ConversationState.other(type: "made_up_state"), .unknown] {
            XCTAssertEqual(
                StateDetail.resolve(
                    state: state, presentationMode: "error", agentWorking: false,
                    payload: .object(["message": .string("tool_call failed")])),
                .card(.error("tool_call failed", dismissible: false)))
        }
    }

    func testLineText() throws {
        let now = try XCTUnwrap(ServerTimestamp.parse("2026-01-01T00:00:00Z"))
        XCTAssertEqual(StateDetail.Line.tool("a").text(now: now), "a")
        XCTAssertEqual(StateDetail.Line.status("b").text(now: now), "b")
        XCTAssertEqual(
            StateDetail.Line.overloadRetry(attempt: 2, maxAttempts: 5, retryAt: nil).text(now: now),
            "Model overloaded… (attempt 2/5)")
        XCTAssertEqual(
            StateDetail.Line.overloadRetry(
                attempt: 2, maxAttempts: 5, retryAt: "2026-01-01T00:00:09Z").text(now: now),
            "Model overloaded… (attempt 2/5) — retrying in 9s")
    }

    func testCardWords() {
        let words: [(String, String)] = [
            (StateCardText.openConversation, "Open new conversation"),
            (StateCardText.errorTitle, "Agent error"),
            (StateCardText.unrecognizedError, "Something went wrong. See the web UI."),
            (StateCardText.dismissError, "Dismiss error"),
            (StateCardText.emptyTitle, "The agent is waiting for a response"),
            (StateCardText.emptyDetail, "The question payload is empty. Dismiss it to unblock the conversation."),
            (StateCardText.dismissQuestion, "Dismiss question"),
            (StateCardText.emptyConfirm, "Dismiss this unanswered prompt?"),
            (StateCardText.emptyOffline, "Offline — dismissal needs a connection and is never queued."),
            (StateCardText.taskTitle, "Task plan awaiting approval"),
            (StateCardText.untitledTask, "(untitled task)"),
            (StateCardText.showFullPlan, "Show full plan"),
            (StateCardText.showLess, "Show less"),
            (StateCardText.feedbackPrompt, "What should change?"),
            (StateCardText.reject, "Reject"),
            (StateCardText.requestChanges, "Request changes"),
            (StateCardText.sendChanges, "Send changes"),
            (StateCardText.approve, "Approve…"),
            (StateCardText.approveHere, "Continue"),
            (StateCardText.approveCompact, "Compact and continue"),
            (StateCardText.taskOffline, "Offline — approval needs a connection and is never queued."),
            (StateCardText.rejectConfirm, "Reject this task plan?"),
            (StateCardText.rejectPlan, "Reject plan"),
            (StateCardText.questionTitle(count: 1), "The agent asked a question"),
            (StateCardText.questionTitle(count: 4), "The agent asked 4 questions"),
            (StateCardText.dismissQuestions, "Dismiss"),
            (StateCardText.sendAnswers, "Send answers"),
            (StateCardText.questionOffline, "Offline — answering needs a connection and is never queued."),
            (StateCardText.questionConfirm, "Dismiss without answering? The conversation will return to idle."),
            (StateCardText.questionConfirmButton, "Dismiss questions"),
            (StateCardText.selectAll, "select all that apply"),
            (StateCardText.other, "Other…"),
            (StateCardText.answerPrompt, "Your answer"),
        ]
        for (shown, expected) in words { XCTAssertEqual(shown, expected) }
    }

    func testACardKeepsItsIdentityOnlyForTheSameRequest() {
        func identity(_ requestId: String?, _ text: String) -> AnyHashable {
            StateDetail.Card.questions(
                [UserQuestion(question: text, header: "", options: [], multiSelect: false)],
                requestId: requestId).identity
        }
        XCTAssertEqual(identity("a", "x"), identity("a", "y"))
        XCTAssertNotEqual(identity("a", "x"), identity("b", "x"))
        XCTAssertNotEqual(identity(nil, "x"), identity(nil, "y"))
        func plan(_ title: String, _ priority: String, _ plan: String) -> AnyHashable {
            StateDetail.Card.taskApproval(title: title, priority: priority, plan: plan).identity
        }
        XCTAssertEqual(plan("a", "p1", "x"), plan("a", "p1", "x"))
        for other in [plan("b", "p1", "x"), plan("a", "p2", "x"), plan("a", "p1", "y")] {
            XCTAssertNotEqual(plan("a", "p1", "x"), other)
        }
        let cards: [StateDetail.Card] = [
            .questions([], requestId: nil), .emptyQuestions(requestId: nil),
            .taskApproval(title: "", priority: "", plan: ""),
            .needsAction(icon: "", title: "", detail: nil, footnote: ""),
            .error("", dismissible: true),
        ]
        XCTAssertEqual(Set(cards.map(\.identity)).count, cards.count)
    }

    /// What a card keeps is kept by its view, so a replaced card must be a new one.
    func testAReplacedCardIsANewViewAndAnUnchangedOneIsNot() throws {
        func plan(_ text: String) -> ConversationState {
            .awaitingTaskApproval(title: "t", priority: "p1", plan: text)
        }
        func question(_ text: String, _ requestId: String?) -> ConversationState {
            .awaitingUserResponse(
                questions: [UserQuestion(question: text, header: "", options: [], multiSelect: false)],
                requestId: requestId)
        }
        let cases: [(ConversationState, ConversationState, Bool)] = [
            (plan("one"), plan("one"), false),
            (plan("one"), plan("two"), true),
            (question("a", "r1"), question("a", "r1"), false),
            (question("a", "r1"), question("b", "r1"), false),
            (question("a", "r1"), question("a", "r2"), true),
            (question("a", nil), question("b", nil), true),
            (plan("one"), question("a", "r1"), true),
        ]
        for (first, second, replaced) in cases {
            let host = Host(
                state: first, mode: "needs_action", size: CGSize(width: 320, height: 568),
                type: .large)
            let before = try XCTUnwrap(host.cardScrollView)
            host.update(state: second, mode: "needs_action")
            let after = try XCTUnwrap(host.cardScrollView)
            XCTAssertEqual(before !== after, replaced, "\(first) then \(second)")
        }
    }

    // MARK: - Bounded card

    func testShortCardTakesOnlyItsOwnHeight() throws {
        let host = Host(
            state: .error(message: "Short.", kind: .unknown), mode: "error",
            size: CGSize(width: 320, height: 568), type: .large)
        let scroll = try XCTUnwrap(host.cardScrollView)
        XCTAssertGreaterThan(scroll.bounds.height, 40)
        XCTAssertEqual(scroll.bounds.height, scroll.contentSize.height, accuracy: 1)
    }

    func testTallCardsStayBoundedAndScrollToTheirEnd() throws {
        for card in [FixtureBoundedCard.questions, .plan, .error] {
            let host = Host(
                state: card.state, mode: card == .error ? "error" : "needs_action",
                size: CGSize(width: 320, height: 260), type: .accessibility5)
            let scroll = try XCTUnwrap(host.cardScrollView, card.rawValue)
            XCTAssertEqual(scroll.bounds.height, 130, accuracy: 1, card.rawValue)
            XCTAssertGreaterThan(scroll.contentSize.height, scroll.bounds.height, card.rawValue)
            let end = CGPoint(x: 0, y: scroll.contentSize.height - scroll.bounds.height)
            scroll.setContentOffset(end, animated: false)
            XCTAssertEqual(scroll.contentOffset.y, end.y, accuracy: 1, card.rawValue)
            let composer = try XCTUnwrap(host.composerFrame, card.rawValue)
            XCTAssertLessThanOrEqual(composer.maxY, 261, card.rawValue)
            XCTAssertGreaterThanOrEqual(composer.minY, 129, card.rawValue)
        }
    }

    /// The card knows its height before it has been laid out or shown, so a
    /// card that replaces another is never at zero height.
    func testACardHasItsHeightBeforeItsFirstLayout() {
        for (content, available, expected) in [
            (100, 400, 100), (900, 400, 200), (900, 200, 120), (900, .infinity, 900),
        ] as [(CGFloat, CGFloat, CGFloat)] {
            let card = BoundedStateCard(availableHeight: available) {
                Color.gray.frame(height: content)
            }
            let size = UIHostingController(rootView: card)
                .sizeThatFits(in: CGSize(width: 320, height: 10_000))
            XCTAssertEqual(size.height, expected, accuracy: 1, "\(content) in \(available)")
        }
    }

    /// Nothing but the reveal moves this card: it holds no text field.
    func testTheFocusedFieldIsRevealedAndStaysRevealedWhenTheCardShrinks() throws {
        struct Content: View {
            let focused: Bool
            @Environment(\.revealInStateCard) private var reveal

            var body: some View {
                VStack(spacing: 0) {
                    Color.gray.frame(height: 600)
                    Color.red.frame(height: 40).id("field")
                    Color.gray.frame(height: 600)
                }
                .onChange(of: focused, initial: true) { reveal(focused ? "field" : nil) }
            }
        }
        func view(available: CGFloat, focused: Bool) -> AnyView {
            AnyView(VStack(spacing: 0) {
                BoundedStateCard(availableHeight: available) { Content(focused: focused) }
                Spacer(minLength: 0)
            })
        }
        let controller = UIHostingController(rootView: view(available: 500, focused: false))
        controller.safeAreaRegions = []
        let size = CGSize(width: 320, height: 568)
        let window = UIWindow(frame: CGRect(origin: .zero, size: size))
        // Without a scene, a hosted view does not process later updates.
        window.windowScene = UIApplication.shared.connectedScenes.lazy
            .compactMap { $0 as? UIWindowScene }.first
        window.rootViewController = controller
        window.isHidden = false
        func settle() {
            for _ in 0..<10 {
                controller.view.layoutIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.05))
            }
        }
        func find(_ view: UIView) -> UIScrollView? {
            (view as? UIScrollView) ?? view.subviews.lazy.compactMap(find).first
        }
        settle()
        let scroll = try XCTUnwrap(find(controller.view))
        XCTAssertEqual(scroll.contentOffset.y, 0, accuracy: 1)
        for available in [500.0, 260.0] {
            controller.rootView = view(available: available, focused: true)
            settle()
            XCTAssertEqual(scroll.bounds.height, available / 2, accuracy: 1)
            XCTAssertLessThanOrEqual(scroll.contentOffset.y, 601, "\(available)")
            XCTAssertGreaterThanOrEqual(scroll.bounds.maxY, 639, "\(available)")
        }
    }

    @MainActor
    private final class Host {
        private let window: UIWindow
        private let root: UIView

        private let controller: UIHostingController<AnyView>
        private let size: CGSize
        private let type: DynamicTypeSize

        init(state: ConversationState, mode: String, size: CGSize, type: DynamicTypeSize) {
            self.size = size
            self.type = type
            controller = UIHostingController(rootView: Self.view(state, mode, size, type))
            // The bare window lies under the status bar, and a ScrollView that
            // reaches the safe area grows into it. ConversationView keeps its
            // cards inside the safe area.
            controller.safeAreaRegions = []
            window = UIWindow(frame: CGRect(origin: .zero, size: size))
            // Without a scene, a hosted view does not process later updates.
            window.windowScene = UIApplication.shared.connectedScenes.lazy
                .compactMap { $0 as? UIWindowScene }.first
            window.rootViewController = controller
            window.isHidden = false
            root = controller.view
            root.frame = window.bounds
            settle()
        }

        func update(state: ConversationState, mode: String) {
            controller.rootView = Self.view(state, mode, size, type)
            settle()
        }

        private func settle() {
            for _ in 0..<5 {
                root.layoutIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.05))
            }
        }

        private static func view(
            _ state: ConversationState, _ mode: String, _ size: CGSize, _ type: DynamicTypeSize
        ) -> AnyView {
            AnyView(VStack(spacing: 0) {
                Spacer(minLength: 0)
                StateDetailBody(
                    state: state, presentationMode: mode, agentWorking: false, isOnline: true,
                    readiness: .ready, busy: false, convState: nil,
                    availableHeight: size.height, resolveNavigation: { $0 }, onAction: { _ in })
                ComposerInputRow(
                    draft: .constant(""), isOnline: true, canSend: false, showsCancel: false,
                    onSend: {}, onCancel: {}, attachmentControl: AnyView(EmptyView()))
            }
            .frame(width: size.width, height: size.height)
            .environment(\.dynamicTypeSize, type))
        }

        private func descendants(_ view: UIView) -> [UIView] {
            view.subviews.flatMap { [$0] + descendants($0) }
        }

        var cardScrollView: UIScrollView? {
            descendants(root).compactMap { $0 as? UIScrollView }
                .first { !($0 is UITextView) }
        }

        var composerFrame: CGRect? {
            let card = cardScrollView
            return descendants(root)
                .first { view in
                    (view is UITextField || view is UITextView)
                        && !(card.map { view.isDescendant(of: $0) } ?? false)
                }
                .map { $0.convert($0.bounds, to: root) }
        }
    }

    // MARK: - Cards show their whole text

    /// Task 42009: an error and a needs-action detail are laid out whole, not cut to a few
    /// lines: each card is at least as tall as its text alone. The card scrolls inside
    /// `BoundedStateCard`, so the composer keeps its room.
    func testStateCardsShowTheirWholeText() {
        let long = String(repeating: "A long line of text from the server that wraps. ", count: 12)
        func height(_ view: some View) -> CGFloat {
            UIHostingController(rootView: view).sizeThatFits(in: CGSize(width: 390, height: CGFloat.greatestFiniteMagnitude)).height
        }
        let text = height(Text(long).font(.callout).padding(.horizontal, 22))
        XCTAssertGreaterThan(text, 200, "the text runs to many lines")
        let error = height(ErrorStateCard(message: long, dismissible: true, dismissDisabled: false, onDismiss: {}))
        let needsAction = height(NeedsActionStateCard(icon: "circle", title: "Context exhausted", detail: long, footnote: "Footnote"))
        XCTAssertGreaterThanOrEqual(error, text, "the error card holds the whole message")
        XCTAssertGreaterThanOrEqual(needsAction, text, "the needs-action card holds the whole detail")
    }
}
#endif
