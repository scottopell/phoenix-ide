# Coordinator Task Proposal Review — Executive

## Status

| Requirement | Status | Evidence |
|---|---|---|
| REQ-TAT-001 | Implemented | `TaskProposalService::inspect`; tests `inspect_returns_the_guard_and_exact_body`, `legacy_proposal_is_inspectable_but_never_decidable`, `an_idle_conversation_reports_not_pending` |
| REQ-TAT-002 | Implemented | Guard check in the reducer (`delegated_decision_with_the_wrong_occurrence_or_digest_changes_nothing`) and the service (`a_replacement_proposal_makes_the_old_guard_stale_even_with_the_same_body`, `a_changed_digest_for_the_same_occurrence_is_stale`, `a_named_transcript_that_is_not_current_is_stale`) |
| REQ-TAT-003 | Implemented | `decide_task_proposal_registered_wire_contract`; `decide_task_proposal_provider_arguments_reach_registered_decoder`; `decision_contract_on_this_instance` and `decision_contract_on_a_saved_peer` |
| REQ-TAT-004 | Implemented | `delegated_request_changes_is_attributed_to_the_coordinator_not_the_user`, `coordinator_approval_message_names_the_coordinator_and_its_decision_id` |
| REQ-TAT-005 | Implemented | `task_proposal_decisions` receipts (migration 205); `a_claim_replays_conflicts_and_is_exclusive_per_occurrence`, `request_changes_is_attributed_to_the_coordinator_and_replays` |
| REQ-TAT-006 | Implemented | Two-instance tests in `federation_two_instance::task_proposals` (workflow, revoked peer, no local fallback, older peer) |
| REQ-TAT-007 | Implemented | `plan_review_event_names_the_tools_and_never_carries_the_plan` |

## Current reality

`inspect_task_proposal` and `decide_task_proposal` are registered on the current Coordinator and accept an optional saved-peer `instance`. Peer routes `/api/federation/peer/task-proposal-inspect` and `/api/federation/peer/task-proposal-decide` serve them. A peer without the routes answers 404 or 405, which the caller reports as `peer_lacks_capability`.

`decide_task_proposal` is declared eagerly, including when discovery is enabled. Its `decision` object has three closed branches: `{"action":"approve"}`, `{"action":"reject"}`, and `{"action":"request_changes","feedback":"…"}`. Only the decoder accepts the flat form. Provider fixtures verify what Phoenix sends, not how a gateway or provider presents it to a model. On the same boundary, `instance` on all three review/answer tools and `notes` on `answer_conversation_question` remain optional and nonnullable; those neighboring contracts are unchanged.

Verified at source level. Deployment is a separate step: an instance runs the tools only after it is built and deployed with this change, and a Coordinator can use them on a peer only after that peer is too.

The user's HTTP approve, reject and feedback routes are unchanged and remain unguarded by occurrence.

The earlier unused `native_task_approval_*` tables are replaced by `task_proposal_decisions`.

Remote question answers are receipted in `remote_question_answers` (migration 205).
