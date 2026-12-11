# ADR-372: Coordinators review task proposals through guarded inspect and decide actions

- **Status:** Accepted
- **Date:** 2026-12-10
- **Affects:** REQ-TAT-001–007, REQ-BW-001–005, REQ-FED-031; REQ-BED-028; supersedes ADR-287

## Context

A conversation that calls `propose_task` blocks in `AwaitingTaskApproval`. Only the user's HTTP routes can approve, reject or give feedback. The Coordinator is told of the wait but has no tool: `send_conversation_message` into the wait is refused, and the unsandboxed shell could only call the user's routes, which carry no occurrence guard and record feedback as the user's. A federated wait event is identifier-only by design, so a Coordinator watching a peer could neither read nor act on the plan.

The pending state already carries the identity a safe action needs: the proposal occurrence and a digest of the exact reviewed body, captured when the proposal was made. The earlier design for native approval (ADR-287) added a source-call receipt table, a canonical-round receipt, a Stop latch and a continuation obligation inside the approval transaction. That work was removed unfinished and left two unread tables.

## Options considered

1. **Let the shell call the user's HTTP routes.** No code, but no occurrence guard, user-attributed feedback, and no peer reach. Rejected: it impersonates the user.
2. **Complete ADR-287.** Strongest exactly-once story, largest change, and its Stop latch does not exist in the product. A user Stop already returns a pending plan to idle, which makes a later decision stale. Rejected as disproportionate.
3. **Guarded inspect and decide over the existing event and gates, with a small receipt.** The decision carries the inspected guard; the reducer and the service both check it; a receipt keyed by the deciding tool call and the occurrence makes retries return the original result. Chosen.
4. **A generic wait-action tool for every waiting state.** One surface, but it would be a generic transition. Rejected; each action is typed.

## Decision

Option 3. `inspect_task_proposal` is read-only. `decide_task_proposal` accepts approve, reject or request changes bound to the stable owner, current transcript and guard. `TaskApprovalOutcome::Delegated` carries the guard and a server-built source; the reducer refuses any mismatch, never absorbing it silently. The decision is recorded with the Coordinator's origin and a message id derived from the tool call. A durable claim in `task_proposal_decisions` is inserted before dispatch and released if the decision does not take effect, so a retry replays, a different request under the same call conflicts, and a second call on a decided occurrence conflicts. The same service backs local tools and new peer routes; a missing route is a reported missing capability, with no local fallback.

Approval keeps every existing gate and continues in the current conversation. Compact-and-continue stays with the user.

The same pattern answers questions on saved peers: the destination answers only a question it reported to the caller's active wait-profile subscription, and an exact retry is recognized by a per-call receipt in `remote_question_answers` that binds the call to its exact transcript, request and answers; replay detection and settlement run under the conversation's one mutation admission.

## Consequences

- **Positive:** The Coordinator can complete the plan-review workflow, including request-changes, locally and on peers, attributed to itself. Stale occurrences are refused at two layers. Retries are safe.
- **Negative:** The exact-once guarantee is the claim plus the state machine, not an atomic receipt inside the approval transaction. A crash between claim and dispatch leaves a claim that the next call on a still-pending occurrence releases. Peers must be upgraded before they can be reviewed remotely. Human HTTP decisions stay unguarded by occurrence.
- **Neutral:** The two unread `native_task_approval_*` tables are dropped. A watched wait's event text names the tools but never carries the plan.

## References

- Supersedes [287](287_native-task-approval-source-snapshot-and-receipt.md).
- Code: `TaskProposalService`, `TaskApprovalOutcome::Delegated`, `Database::claim_task_proposal_decision`, `federation::task_proposals`, `federation::question_answers`.
- Specs: `specs/task-approval-tools/`, `specs/blocking-waits/`, REQ-FED-031.
