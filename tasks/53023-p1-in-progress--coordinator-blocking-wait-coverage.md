# Coordinator coverage for blocking conversation states, starting with plan review

Requested by the Coordinator (transcript 0c8aa7b5). Deliver as one separate, reviewed PR. No merge, no deployment, no mutation of the real waiting conversations. Keep out of the MCP and reconnect PRs.

## Checkpoint 1 — read-only evidence (source = HEAD 9e22339; deployed = 4a114d3, rc.40)

The 29 commits between the deployed SHA and HEAD touch none of the Coordinator tools, federation, wait-event, or watch files, so source and deployed agree on everything below. Deployed evidence is from `~/.phoenix-ide/deployed.sha` and strings in `~/.phoenix-ide/bin/phoenix-ide`. I did not call the running service.

**Answer: native view/approve/reject/request-changes does not exist for the Coordinator, locally or federated.**

| Layer | Plan review (`AwaitingTaskApproval`) | Question (`AwaitingUserResponse`) |
|---|---|---|
| Implemented, human path | HTTP `POST /api/conversations/{id}/approve-task`, `reject-task`, `task-feedback` (`lifecycle_handlers.rs`). Keyed by transcript id only. No occurrence or digest guard. Feedback is persisted with `InputOrigin::UserApi`. | HTTP `/respond`, request-id guarded. |
| Implemented, Coordinator tool | None. Registered Coordinator tools (`coordinator_tools::tools`): search/read/query/resolve, send_conversation_message, watch/unwatch/list_watched, close, answer_conversation_question, post/withdraw/list_user_questions, goal/authority/tracking, bash, work_scope_load, svg. No task-approval tool. | `answer_conversation_question`, local only, and only for a question already handed to the Coordinator by an active local watch. It reads the local DB directly, so it cannot target a peer. |
| Advertised | Nothing. System prompt and tool list say nothing about task approval. | Tool description and local watch event text name it. |
| Negotiated (federation) | Not negotiated. Peer routes have no inspect or decide route. Only `subscriptions/v2` wait events exist. Negotiation today is "route absent (404/405) means older peer" (`v2_route_absent`). | Same: no peer answer route. |
| Deployed | Binary has the three human HTTP route strings; no Coordinator tool, no peer route. A `native_task_approval_*` schema (migration 173) is created but no Rust code reads or writes it. | `answer_conversation_question` is present in the binary (local only). |

**Why the Coordinator cannot reach it**
1. No tool. `send_conversation_message` into a plan-review wait is refused by the reducer (`TransitionError::AwaitingTaskApproval`, code `awaiting_task_approval`), so it cannot pass feedback either.
2. The wait event does not help. Local: `record_wait_entry_tx` stores a random UUID as the occurrence id, not the proposal's `(assistant_message_id, tool_use_id)`, and the notification carries no plan, title, digest or action hint (questions get detail; plan reviews do not). Federated: `terminal_and_waits_v2` carries identifiers only (REQ-FED-029) and tells the Coordinator to `read_conversation`, then offers no action route.
3. The identity a safe action needs already exists but is not exposed: `ConvState::AwaitingTaskApproval.reviewed_proposal` = occurrence + kind + SHA-256 of the exact body, captured atomically at `propose_task`. Pre-capture rows have `None` and must stay inspect-only.
4. The only existing route is the unsandboxed Coordinator bash calling the human HTTP API. That is not a sanctioned path: no occurrence guard, and feedback would be recorded as user-authored.

**Smallest correction (vertical slice)**
- One read tool `inspect_task_proposal` and one decision tool `decide_task_proposal` with a closed `decision` of `approve | reject | request_changes` (feedback text required for the last). Both take `instance` (omitted/"local" = local, saved peer = remote, never fall back).
- Decision input carries the inspected stable ProductConversation id, current transcript id, proposal occurrence, and body digest. The server re-checks all four under the existing mutation-admission lock before sending `Event::TaskApprovalDecided`. Mismatch returns a typed stale/conflict result naming the current occurrence. Not awaiting returns typed not-waiting.
- Request-changes and reject text is attributed to the Coordinator (internal-conversation origin from the tool's trusted source call), not `UserApi`. Reuse the `QuestionAnswerSource` pattern.
- Idempotency: a deterministic decision message id derived from the source tool call lets an exact retry answer "already applied" and a retry with a different decision answer conflict.
- Approve keeps every existing gate: WorkScope authority, lifecycle admission, and refusal while the target is stopped or paused. No force, no latch clearing, no Goal start/stop. This follows `specs/task-approval-tools` (REQ-TAT-001..008). Decision to settle in the first commit: whether approve ships in the slice or only inspect/reject/request_changes land first with approve behind the receipt work. Default: all three, using the existing reviewed snapshot as the guard, with receipt-backed replay only if the simple deterministic-id replay proves insufficient.
- Federated: two new closed peer routes (inspect, decide) in the `handlers.rs` peer router, resolved through the same saved-peer resolver as `send_conversation_message`. Absent route (404/405 only) maps to an explicit `peer_lacks_capability` result. Every other failure is a failure. Never run the local action for a remote selector.
- Delivery: make the wait occurrence identity the proposal occurrence when one exists, and add a one-line action hint plus the occurrence and digest to the local watch text. Federated wait events stay identifier-only (REQ-FED-029) but the instruction names the new tools.

## Full audit (Checkpoint 2, after the slice is reviewable)

Build the matrix state/occurrence -> entry event (local, federated) -> inspect evidence -> every outgoing transition -> actor/authority/tool or automatic/human/external-only reason.

Method:
- Enumerate all 22 `ConvState` variants from `sm_state.rs` and every outgoing arm in `phoenix-state-machine/src/transition.rs` (parent, core, sub-agent). Back the matrix with an exhaustive Rust test over the enum so a new variant forces a matrix row (same idea as the exhaustive list in the message-admission gate near `transition.rs:395`).
- Waits persisted outside `ConvState`: `coordinator_user_questions` (human-only), `reminders`, `automatic_continuation_admissions`, `approval_continuation_requests` / `approval_request_obligations`, `continuation_dispatch_intents`, creation jobs (`Provisioning`/`CreationFailed`), sub-agent batches, Close attempts/obligations, goal controls, Slack gateway inboxes, federation fact/gap delivery.
- Preliminary rows already established from source: `AwaitingTaskApproval` (approve / reject / feedback, `UserCancel` also rejects; ParentOnly event, absorbs stale); `AwaitingUserResponse` (answer, dismiss, request-id guarded; plain messages refused); `AwaitingRecovery` (automatic: credential available / helper failed; `UserCancel`); `Error` (`DismissError` only when user-resumable; non-resumable refuses messages); `RecoverableContinuationFailure` (`UserTriggerContinuation`); `ContextExhausted` (`UserTriggerContinuation`, `TaskResolved`; already served by `continue_conversation`, local and federated); `AwaitingContinuation`/`ServerOverloadRetrying`/`LlmRequesting`/`ToolExecuting`/`AwaitingSubAgents` (automatic, or `UserCancel`, which is Stop and stays human); `HandedOff`/`Terminal` (none).
- For each row classify: already covered, genuine gap (close it), automatic (visible only), human/Stop-only (visible only), external-only (visible, no privileged button).
- Known gap candidates to confirm: federated question answering (no peer route); `Error`/`RecoverableContinuationFailure` visibility in federated v2 events; local watch text lacks detail for plan reviews.

## Required tests
- Local and federated end to end on the existing two-instance harness (`federation_two_instance`): inspect, each decision, current vs stale occurrence, same-body re-proposal (new occurrence), changed digest, wrong owner or transcript, successor transcript after continuation.
- Duplicate/replay and conflicting retry; stop/pause refusal; sub-agent and non-Coordinator caller refusal; unauthorized peer, unknown/ambiguous peer, self-selection, absent route (old peer), 5xx; proof the local action never runs for a remote selector.
- Exact motivating workflow: a Work plan is proposed, the Coordinator sees the wait, inspects, requests changes, the agent re-proposes, the Coordinator sees a new occurrence and the old one is refused as stale.
- Reducer attribution test: feedback origin is internal-conversation, not user.
- Matrix exhaustiveness test.

## Spec/ADR work (before behavior)
Update `specs/task-approval-tools/requirements.md` (add reject/request-changes; fix `executive.md` status), `specs/federation/requirements.md` (peer routes, capability absence, wait occurrence identity), a new ADR for the decision, and the Allium/executive tables. Follow the `specs/AUTHORING.md` preflight. Migration 173 receipt tables: use or remove, do not leave orphaned.

## Delivery
One PR, staged commits: (1) spec + ADR, (2) local tools + reducer origin + guards, (3) peer routes + capability, (4) delivery enrichment, (5) audit matrix + gap closures. Required checks green via `./dev.py check`/CI. Report matrix, PR, verified checks, and source-verified vs deployed separately. No merge, no deploy.
