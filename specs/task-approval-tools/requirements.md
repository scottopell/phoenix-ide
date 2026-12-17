# Coordinator Task Proposal Review — Requirements

## User need

A Coordinator supervising conversations must be able to read a plan a conversation proposed and is blocked on, and to approve it, reject it, or send it back with feedback, on this instance or on a saved peer. It must do so without impersonating the user, without acting on a plan other than the one it read, and without bypassing the gates the user's own decision passes through.

Terms. A **proposal occurrence** is the assistant message and tool use of one `propose_task` call; re-proposing identical Markdown is a new occurrence. A **guard** is a proposal occurrence plus the SHA-256 of the exact reviewed body. A **decision** is approve, reject or request changes.

Related contracts: [bedrock](../bedrock/requirements.md) REQ-BED-028 (approval) and REQ-BED-046 (authority publication); [federation](../federation/requirements.md) REQ-FED-031; [blocking waits](../blocking-waits/requirements.md).

## REQ-TAT-001 — Read-only inspection with a guard

WHEN a Coordinator inspects a ProductConversation
THE SYSTEM SHALL return the exact reviewed body, path, title and priority of the pending proposal, the current transcript, and the guard
AND SHALL report a conversation that is not awaiting a plan as not pending
AND SHALL NOT approve, reject, resume, write, or change any lifecycle state.

WHEN the pending proposal predates occurrence capture and has no guard
THE SYSTEM SHALL return it as inspectable and report native decisions unavailable with the reason
AND SHALL NOT infer a guard from a matching message, an equal plan, or the file on disk.

WHEN the complete serialized inspection, including JSON escaping and metadata, would exceed the bound below the tool-output truncation limit
THE SYSTEM SHALL withhold the proposal in the result, stating why, with no body and no guard
AND SHALL NOT return a truncated plan.

WHEN the caller is remote and the plan, title or path carries text shaped like a peer bearer credential
THE SYSTEM SHALL withhold the proposal in the result rather than send or alter the reviewed body (REQ-FED-028).

## REQ-TAT-002 — Decisions bind the inspected occurrence

THE SYSTEM SHALL accept a decision only with the stable ProductConversation, the current transcript, and the guard the caller inspected
AND SHALL apply it only if that exact occurrence and digest are the conversation's pending proposal when the decision meets the conversation's own state, evaluated under the conversation's mutation admission and again by the state machine
AND SHALL report a replaced proposal, a changed digest or a new transcript as stale, naming the current guard or transcript where one exists
AND SHALL report a conversation that is not awaiting a plan as not pending
AND SHALL change nothing in any of these cases.

A same-body re-proposal is a different occurrence and is stale for a guard from the earlier one.

## REQ-TAT-003 — Closed decisions through existing gates

THE SYSTEM SHALL offer exactly approve, reject and request changes; request changes requires nonblank bounded feedback and the other two accept none
AND SHALL provide no generic transition, no forced state change, and no decision that skips a gate
AND SHALL keep every gate the user's decision passes through: task lifecycle admission, sub-agent exclusion, and for approval an active WorkScope and the reread of the reviewed task file against the reviewed body
AND SHALL continue an approved plan in the current conversation, leaving compact-and-continue to the user.

THE SYSTEM SHALL advertise a required `decision` object with closed variants selected by `action`
AND SHALL include a required `feedback` string only in the `request_changes` variant
AND SHALL reject blank feedback or feedback over 32,768 UTF-8 bytes without changing the proposal.

THE SYSTEM SHALL also accept valid flat `decision` string calls: `approve` and `reject` with omitted or null `feedback`, and `request_changes` with the same nonblank, byte-bounded feedback
AND SHALL reject calls mixing nested and flat decision fields, even when the flat feedback is null
AND SHALL treat either accepted representation of the same decision identically for retries.

Stop is not bypassed: a user Stop returns a pending plan to idle, so a later decision on it is stale.

WHEN approval cannot complete and the proposal remains pending
THE SYSTEM SHALL report the decision as refused and leave the proposal decidable.

## REQ-TAT-004 — Decisions are attributed to the Coordinator

THE SYSTEM SHALL record every Coordinator decision, including a rejection, with an origin that names the deciding Coordinator conversation and tool call, locally or from a remote instance, while a user's rejection keeps its own origin
AND SHALL word the notice the agent sees so that it states a Coordinator, not the user, decided
AND SHALL derive the recorded message's identity from the deciding tool call.

THE SYSTEM SHALL NOT record a Coordinator decision with the user's origin.

## REQ-TAT-005 — Idempotent, conflict-detecting retries

THE SYSTEM SHALL claim each decision durably against its deciding tool call and the proposal occurrence before dispatch
AND SHALL return the original result for an exact retry of the same call without redoing it, answered from the call's own receipt before the current-transcript gate so a retry still replays after the conversation moved to a successor transcript, and treating a claim whose decision message never landed as never having taken effect
AND SHALL report a different request under the same call as a conflict
AND SHALL report a second call on an occurrence an earlier call already decided as a conflict, unless the occurrence is still pending, in which case the earlier claim never took effect and is released.

WHEN a decision is refused or fails before taking effect
THE SYSTEM SHALL release its claim so the occurrence stays decidable.

## REQ-TAT-006 — Authority and federation

WHEN the caller is a remote Coordinator
THE SYSTEM SHALL verify the caller's active enrollment in the transaction that claims the decision, and in the same transaction that reads the proposal for inspection
AND SHALL attribute the decision to the authenticated caller instance
AND SHALL apply the same destination-owned service a local Coordinator uses.

THE SYSTEM SHALL expose inspection and decision to the current Coordinator only, on this instance by default or one saved peer by explicit selector, with no local fallback for a remote selector
AND SHALL mark a peer's free text in results as the peer's.

## REQ-TAT-007 — Visibility of the wait

WHEN a watched conversation enters a plan review
THE SYSTEM SHALL tell the Coordinator how to read and decide it, without copying the agent's plan into the notification
AND SHALL say plainly when the proposal cannot be decided natively and why.
