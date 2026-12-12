import XCTest

@testable import PhoenixMobile

// Contract tests for the typed conversation-state decode. The contract is
// the ConvState discriminated union as serialized on the wire (mirrored by
// ConversationState in ui/src/api.ts): one test per parsing rule, plus the
// fallback rules that keep a newer server from breaking rendering.
final class ConversationStateTests: XCTestCase {

    private func parse(_ raw: String) -> ConversationState {
        let json = try? JSONDecoder().decode(JSONValue.self, from: Data(raw.utf8))
        return ConversationState.parse(json)
    }

    func testBareStringState() {
        XCTAssertEqual(parse("\"idle\""), .idle)
    }

    func testTaggedObjectState() {
        XCTAssertEqual(parse("{\"type\":\"idle\"}"), .idle)
    }

    func testLlmRequestingCarriesAttempt() {
        XCTAssertEqual(
            parse("{\"type\":\"llm_requesting\",\"attempt\":3}"),
            .llmRequesting(attempt: 3))
    }

    func testSeededLlmRequestingCollapsesToLlmRequesting() {
        XCTAssertEqual(
            parse("{\"type\":\"seeded_llm_requesting\",\"seed_message_id\":\"m1\",\"attempt\":1}"),
            .llmRequesting(attempt: 1))
    }

    func testServerOverloadRetryingCarriesScheduleAndLifecycleBehavior() {
        let waiting = parse("""
        {"type":"server_overload_retrying","retry":{"attempt":3,"phase":{"type":"waiting","retry_at":"2026-01-01T00:00:20Z"}}}
        """)
        XCTAssertEqual(
            waiting,
            .serverOverloadRetrying(attempt: 3, maxAttempts: 5, retryAt: "2026-01-01T00:00:20Z", continuationTarget: false))
        XCTAssertTrue(waiting.isKnownWorkingState)
        XCTAssertTrue(waiting.isCancellable)
        XCTAssertTrue(waiting.acceptsChatMessage)

        XCTAssertEqual(
            parse("""
            {"type":"server_overload_retrying","retry":{"attempt":4,"phase":{"type":"in_flight"}}}
            """),
            .serverOverloadRetrying(attempt: 4, maxAttempts: 5, retryAt: nil, continuationTarget: false))
    }

    func testContinuationOverloadDoesNotAcceptChatMessage() throws {
        let continuation = try XCTUnwrap(parse("""
        {
          "type":"server_overload_retrying",
          "attempt":2,
          "max_attempts":5,
          "retry_at":null,
          "target":"continuation"
        }
        """))
        XCTAssertEqual(
            continuation,
            .serverOverloadRetrying(
                attempt: 2,
                maxAttempts: 5,
                retryAt: nil,
                continuationTarget: true))
        XCTAssertFalse(continuation.acceptsChatMessage)
    }

    func testOverloadRetryCountdownParsesFractionalServerTimestamp() throws {
        let now = try XCTUnwrap(ServerTimestamp.parse("2026-01-01T00:00:15Z"))

        XCTAssertEqual(
            StateDetailBody.overloadRetryText(
                attempt: 3,
                maxAttempts: 5,
                retryAt: "2026-01-01T00:00:20.250Z",
                now: now),
            "Model overloaded… (attempt 3/5) — retrying in 6s")
    }

    func testOverloadRetryCountdownFallsBackToNonfractionalServerTimestamp() throws {
        let now = try XCTUnwrap(ServerTimestamp.parse("2026-01-01T00:00:15.250Z"))

        XCTAssertEqual(
            StateDetailBody.overloadRetryText(
                attempt: 4,
                maxAttempts: 5,
                retryAt: "2026-01-01T00:00:20Z",
                now: now),
            "Model overloaded… (attempt 4/5) — retrying in 5s")
    }

    func testToolExecutingCarriesToolAndCounts() {
        let raw = """
        {"type":"tool_executing",
         "current_tool":{"id":"t3","name":"bash","input":{"cmd":"ls"}},
         "remaining_tools":[{"id":"t4","name":"patch"},{"id":"t5","name":"think"}],
         "completed_results":[{"tool_use_id":"t1"},{"tool_use_id":"t2"}]}
        """
        XCTAssertEqual(
            parse(raw),
            .toolExecuting(toolName: "bash", pendingCount: 3, completedCount: 2))
    }

    func testAwaitingSubAgentsCarriesCounts() {
        let raw = """
        {"type":"awaiting_sub_agents",
         "pending":[{"id":"a"},{"id":"b"},{"id":"c"}],
         "completed_results":[{"id":"d"}]}
        """
        XCTAssertEqual(parse(raw), .awaitingSubAgents(pendingCount: 3, completedCount: 1))
    }

    func testAwaitingUserResponseCarriesTypedQuestions() {
        let raw = """
        {"type":"awaiting_user_response","request_id":"request-q2",
         "questions":[{"question":"Which db?","header":"DB",
                       "options":[{"label":"sqlite","description":"file-backed"},
                                  {"label":"postgres","description":""}],
                       "multiSelect":false},
                      {"question":"Which features?","header":"Feat","options":[],"multiSelect":true}]}
        """
        XCTAssertEqual(
            parse(raw),
            .awaitingUserResponse(questions: [
                UserQuestion(
                    question: "Which db?", header: "DB",
                    options: [
                        .init(label: "sqlite", description: "file-backed"),
                        .init(label: "postgres", description: ""),
                    ],
                    multiSelect: false),
                UserQuestion(
                    question: "Which features?", header: "Feat",
                    options: [], multiSelect: true),
            ], requestId: "request-q2"))
    }

    func testLegacyAwaitingUserResponsePreservesAbsentRequestIdentity() {
        for raw in [
            "{\"type\":\"awaiting_user_response\",\"questions\":[]}",
            "{\"type\":\"awaiting_user_response\",\"request_id\":null,\"questions\":[]}",
        ] {
            XCTAssertEqual(
                parse(raw),
                .awaitingUserResponse(questions: [], requestId: nil))
        }
    }

    func testAwaitingTaskApprovalCarriesTitlePriorityPlan() {
        XCTAssertEqual(
            parse("{\"type\":\"awaiting_task_approval\",\"title\":\"Fix login\",\"priority\":\"p1\",\"plan\":\"1. do it\"}"),
            .awaitingTaskApproval(title: "Fix login", priority: "p1", plan: "1. do it"))
    }

    func testIncompleteTaskApprovalIsNonActionable() {
        XCTAssertEqual(
            parse("{\"type\":\"awaiting_task_approval\",\"title\":\"Hidden plan\"}"),
            .other(type: "awaiting_task_approval"))
    }

    func testCancellableParentStatesRemainTyped() {
        XCTAssertEqual(
            parse("{\"type\":\"awaiting_recovery\",\"message\":\"Retrying\"}"),
            .awaitingRecovery(message: "Retrying"))
        XCTAssertEqual(
            parse("{\"type\":\"provisioning\",\"job_id\":\"creation-job\"}"),
            .provisioning(jobId: "creation-job"))
        XCTAssertTrue(ConversationState.awaitingRecovery(message: "Retrying").isCancellable)
        XCTAssertTrue(ConversationState.provisioning(jobId: "creation-job").isCancellable)
    }

    func testErrorCarriesMessage() {
        XCTAssertEqual(
            parse("{\"type\":\"error\",\"message\":\"rate limited\",\"error_kind\":\"rate_limit\"}"),
            .error(message: "rate limited", kind: .rateLimit))
    }

    func testCreationFailedCarriesServerError() {
        XCTAssertEqual(
            parse("{\"type\":\"creation_failed\",\"error\":\"worktree setup failed\"}"),
            .creationFailed(message: "worktree setup failed"))
    }

    func testTerminalAndContinuationFailureStatesAreTyped() {
        XCTAssertEqual(
            parse(#"{"type":"creation_cancelled","job_id":"job","prompt":"Fix login"}"#),
            .creationCancelled(prompt: "Fix login"))
        XCTAssertEqual(parse(#"{"type":"creation_cancelled","job_id":"job"}"#), .creationCancelled(prompt: nil))
        XCTAssertEqual(parse(#"{"type":"completed","result":"done"}"#), .completed)
        XCTAssertEqual(
            parse(#"{"type":"failed","error":"tool crashed","error_kind":"sub_agent_error"}"#),
            .failed(message: "tool crashed"))
        let failure = #"{"type":"recoverable_continuation_failure","failure":{"request":{"operation_id":"op","rejected_tool_calls":[],"attempt":2},"error_kind":"server_error","message":"summary failed"}}"#
        XCTAssertEqual(parse(failure), .recoverableContinuationFailure(message: "summary failed", kind: .serverError))
        let conflict = #"{"type":"recoverable_continuation_failure","failure":{"request":{"operation_id":"op","rejected_tool_calls":[],"attempt":1},"error_kind":"context_capacity_conflict","message":"cannot fit"}}"#
        XCTAssertEqual(parse(conflict), .recoverableContinuationFailure(message: "cannot fit", kind: .contextCapacityConflict))
        XCTAssertEqual(
            parse(#"{"type":"recoverable_continuation_failure"}"#), .other(type: "recoverable_continuation_failure"))
        let newer = #"{"type":"recoverable_continuation_failure","failure":{"request":{},"error_kind":"from_the_future","message":"m"}}"#
        XCTAssertEqual(parse(newer), .recoverableContinuationFailure(message: "m", kind: .unknown))
        for state in [ConversationState.creationCancelled(prompt: nil), .completed, .failed(message: "x"),
                      .recoverableContinuationFailure(message: "x", kind: .serverError)] {
            XCTAssertFalse(state.acceptsChatMessage, "\(state)")
            XCTAssertFalse(state.isCancellable, "\(state)")
        }
    }

    func testCancellingVariantsRemainStructurallyDistinct() {
        XCTAssertEqual(parse("{\"type\":\"cancelling\"}"), .cancelling)
        XCTAssertEqual(
            parse("{\"type\":\"cancelling_tool\",\"tool_use_id\":\"t1\"}"),
            .cancellingTool)
        XCTAssertEqual(
            parse("{\"type\":\"cancelling_sub_agents\",\"pending\":[]}"),
            .cancellingSubAgents)
    }

    func testContextExhaustedCarriesHandoffSummary() {
        XCTAssertEqual(
            parse("{\"type\":\"context_exhausted\",\"summary\":\"Continue from here\"}"),
            .contextExhausted(summary: "Continue from here"))
    }

    func testActionLockUsesStableLifecycleFamilies() {
        let origin = ConversationState.toolExecuting(
            toolName: "first", pendingCount: 2, completedCount: 0)
        let progress = ConversationState.toolExecuting(
            toolName: "second", pendingCount: 1, completedCount: 1)
        XCTAssertTrue(ConversationSession.actionStillAwaitsOriginalState(
            action: .cancel, origin: origin, current: progress))
        XCTAssertFalse(ConversationSession.actionStillAwaitsOriginalState(
            action: .cancel, origin: origin, current: .cancelling))
    }

    func testHandedOffCarriesSuccessorConversationId() {
        XCTAssertEqual(
            parse("{\"type\":\"handed_off\",\"successor_conv_id\":\"next-123\"}"),
            .handedOff(successorConversationId: "next-123"))
        XCTAssertEqual(
            parse("{\"type\":\"handed_off\"}"),
            .handedOff(successorConversationId: nil))
    }

    func testAwaitingContinuationIsWorkingButNotInteractive() {
        let state = parse("{\"type\":\"awaiting_continuation\",\"attempt\":1}")
        XCTAssertEqual(state, .awaitingContinuation)
        XCTAssertTrue(state.isKnownWorkingState)
        XCTAssertFalse(state.isCancellable)
        XCTAssertFalse(state.acceptsChatMessage)
    }

    func testChatEligibilityDistinguishesCancellationFamilies() {
        XCTAssertFalse(ConversationState.cancelling.acceptsChatMessage)
        XCTAssertTrue(ConversationState.cancellingTool.acceptsChatMessage)
        XCTAssertTrue(ConversationState.cancellingSubAgents.acceptsChatMessage)
    }

    func testCancellationAvailabilityTracksServerTransitionStates() {
        XCTAssertTrue(ConversationState.llmRequesting(attempt: 1).isCancellable)
        XCTAssertTrue(
            ConversationState.toolExecuting(
                toolName: "bash", pendingCount: 0, completedCount: 0).isCancellable)
        XCTAssertTrue(
            ConversationState.awaitingSubAgents(pendingCount: 1, completedCount: 0)
                .isCancellable)
        XCTAssertFalse(ConversationState.awaitingLlm.isCancellable)
        XCTAssertFalse(ConversationState.awaitingContinuation.isCancellable)
        XCTAssertFalse(ConversationState.cancellingTool.isCancellable)
    }

    // MARK: - Fallback rules (a newer server must degrade, not break)

    func testUnhandledVariantBecomesOtherWithTypeName() {
        XCTAssertEqual(
            parse("{\"type\":\"recoverable_continuation_failure\",\"message\":\"x\"}"),
            .other(type: "recoverable_continuation_failure"))
    }

    func testFutureUnknownVariantBecomesOther() {
        XCTAssertEqual(
            parse("{\"type\":\"quantum_reticulating\",\"spline_count\":7}"),
            .other(type: "quantum_reticulating"))
    }

    func testFallbackErrorDetailsCoverCreationAndContinuationFailures() throws {
        let creation = try JSONDecoder().decode(
            JSONValue.self,
            from: Data(#"{"type":"creation_failed","error":"directory vanished"}"#.utf8))
        let continuation = try JSONDecoder().decode(
            JSONValue.self,
            from: Data(
                #"{"type":"recoverable_continuation_failure","failure":{"message":"handoff failed"}}"#.utf8))

        XCTAssertEqual(
            StateDetailView.fallbackErrorMessage(type: "creation_failed", state: creation),
            "directory vanished")
        XCTAssertEqual(
            StateDetailView.fallbackErrorMessage(
                type: "recoverable_continuation_failure", state: continuation),
            "handoff failed")
        XCTAssertEqual(
            StateDetailView.fallbackErrorMessage(type: "made_up_state", state: nil),
            "Something went wrong. See the web UI.")
    }

    func testMissingTypeBecomesUnknown() {
        XCTAssertEqual(parse("{\"attempt\":1}"), .unknown)
        XCTAssertEqual(ConversationState.parse(nil), .unknown)
    }

    func testFieldlessPayloadsUseDefaults() {
        // Absent detail fields degrade to defaults rather than failing.
        XCTAssertEqual(
            parse("{\"type\":\"llm_requesting\"}"), .llmRequesting(attempt: 1))
        XCTAssertEqual(
            parse("{\"type\":\"tool_executing\"}"),
            .toolExecuting(toolName: "tool", pendingCount: 0, completedCount: 0))
        XCTAssertEqual(
            parse("{\"type\":\"error\"}"),
            .error(message: "Unknown error", kind: .unknown))
    }
    func testDeliveryPolicyCoversChatArchiveAndSessionActions() {
        XCTAssertEqual(ClientOperation.chat.policy, .outboxed)
        XCTAssertEqual(ClientOperation.archive.policy, .onlineOnly)
        XCTAssertEqual(
            ClientOperation.conversationAction(.cancel).policy, .onlineOnly)
    }

    func testTaskResolutionWaitsForAuthoritativeStateChange() {
        XCTAssertTrue(
            ConversationAction.approveTask(
                handoff: .continueInCurrentConversation)
                .waitsForAuthoritativeStateChange)
        XCTAssertTrue(ConversationAction.rejectTask.waitsForAuthoritativeStateChange)
        let feedback = TaskFeedback("revise")!
        XCTAssertTrue(
            ConversationAction.provideTaskFeedback(feedback)
                .waitsForAuthoritativeStateChange)
        XCTAssertTrue(ConversationAction.cancel.waitsForAuthoritativeStateChange)
        XCTAssertTrue(ConversationAction.dismissError.waitsForAuthoritativeStateChange)
    }

    func testTaskFeedbackIsNonEmptyByConstruction() {
        XCTAssertNil(TaskFeedback(" \n "))
        XCTAssertEqual(TaskFeedback("  revise this  ")?.text, "revise this")
    }

    func testQuestionActionUnlocksWhenPromptIdentityChanges() {
        let original = ConversationState.awaitingUserResponse(
            questions: [
                UserQuestion(
                    question: "Same?", header: "One", options: [], multiSelect: false),
            ],
            requestId: "request-q1")
        let followUp = ConversationState.awaitingUserResponse(
            questions: [
                UserQuestion(
                    question: "Same?", header: "One", options: [], multiSelect: false),
            ],
            requestId: "request-q2")
        let action = ConversationAction.respondToQuestions(
            requestId: "request-q1", answers: ["Same?": "yes"])

        XCTAssertTrue(ConversationSession.actionStillAwaitsOriginalState(
            action: action, origin: original, current: original))
        XCTAssertFalse(ConversationSession.actionStillAwaitsOriginalState(
            action: action, origin: original, current: followUp))
    }

    func testChatEligibilityMatchesInteractiveStateFamilies() {
        XCTAssertTrue(ConversationState.idle.acceptsChatMessage)
        XCTAssertTrue(
            ConversationState.error(message: "retryable", kind: .serverError)
                .acceptsChatMessage)
        XCTAssertTrue(
            ConversationState.error(message: "Bad request (400)", kind: .invalidRequest)
                .acceptsChatMessage)
        XCTAssertFalse(
            ConversationState.error(message: "terminal", kind: .contentFilter)
                .acceptsChatMessage)
        XCTAssertFalse(
            ConversationState.error(message: "unknown", kind: .unknown)
                .acceptsChatMessage)
        XCTAssertTrue(ConversationState.llmRequesting(attempt: 1).acceptsChatMessage)
        XCTAssertFalse(
            ConversationState.awaitingUserResponse(
                questions: [], requestId: nil).acceptsChatMessage)
        XCTAssertFalse(
            ConversationState.awaitingTaskApproval(title: "", priority: "", plan: "")
                .acceptsChatMessage)
        XCTAssertFalse(
            ConversationState.contextExhausted(summary: nil).acceptsChatMessage)
        XCTAssertFalse(
            ConversationState.handedOff(successorConversationId: nil).acceptsChatMessage)
        XCTAssertFalse(ConversationState.terminal.acceptsChatMessage)
        XCTAssertFalse(ConversationState.other(type: "provisioning").acceptsChatMessage)
    }
}
