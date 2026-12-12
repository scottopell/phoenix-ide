# Complete iOS vNext conversation status and actions

## Outcome

Represent ProductConversation lifecycle, live execution state, and available actions honestly in the native client.

## Dependencies

ProductConversation migration (04004) is done. The fixture harness is done. The list state indicator and state-row wording are task 42004.

## Scope

Inventory the shipped ProductConversation and execution-state contract, then create numbered leaf tasks for each missing or incorrect native state/action presentation. Include Open, History, closing/repair, working, blocking decisions, errors, cancellation, and read-only behavior.

Leaf tasks must cite the owning REQ IDs and prove behavior through focused tests plus deterministic fixtures.

## Acceptance

- Every shipped state has an intentional native presentation.
- Actions derive from server-owned capability/lifecycle truth.
- Offline, cached, stale, in-flight, and read-only states cannot expose invalid actions.
- The section has no untracked generic or invisible state fallbacks.

## Out of scope

Tool-result rendering and file/reader surfaces.

## Inventory (2026-12-12)

Read against main: the server's `ConvState` (`crates/phoenix-core/src/domain/sm_state.rs`) and its presentation modes, the ProductConversation lifecycle and close phases, the conversation and product-conversation action routes, and iOS's `ConversationState`, `StateDetail`, `StateViews`, `ConversationAction` and `PhoenixAPI`.

### States

| Server state | Mode | iOS |
|---|---|---|
| Idle | idle | typed |
| LlmRequesting, SeededLlmRequesting | working | typed (one case) |
| ServerOverloadRetrying | working | typed, with its retry countdown |
| Provisioning | working | typed: "Preparing conversation…" |
| ToolExecuting, AwaitingSubAgents | working | typed, with counts |
| CancellingTool, CancellingSubAgents | working | typed: "Cancelling…" |
| AwaitingRecovery, AwaitingContinuation | working | typed |
| AwaitingTaskApproval | needs_action | typed: approve, reject, feedback |
| AwaitingUserResponse | needs_action | typed: question card, dismiss |
| ContextExhausted | needs_action / done | typed; "continue from the web UI" (71006) |
| Error | error | typed, dismissible |
| CreationFailed | error | typed |
| HandedOff | done | typed, with Open conversation |
| Terminal | done | typed |
| CreationCancelled, Completed, Failed | done | **untyped**: `.other`, drawn from the mode (71010) |
| RecoverableContinuationFailure | error | **untyped**: `.other` (71010) |

### Lifecycle

Open and History, and every close phase (awaiting blocker resolution, stop-work confirmation, settling, cancel during settlement, retirement inspection, loss confirmation, retirement, needs repair, completed), are typed on iOS with their actions (close, cancel close, confirm stop work, confirm loss, retry retirement). Earlier contexts are read only by construction (43012).

### Actions the server offers that iOS does not

- abandon-task and mark-merged (71005)
- continuing a context-exhausted conversation (71006)
- rename and regenerate the name (71007)
- the goal and its state (71008)
- retrying a creation's delivery (71009)

### Action gating

Offline disables every state action, and archive or deletion disables all of them. A state card restored from the cache is actionable before the stream's snapshot confirms the state (71004).

The leaves above each cite their REQ IDs and owe tests and fixtures. With them tracked, this umbrella is closed.
