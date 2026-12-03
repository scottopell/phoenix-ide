# Let successor parent transcripts continue eligible children

## Product decision

A context-continuation successor inherits access to eligible children of its parent conversation. Scott identified WorkScope as the ownership model for attached work: “I think of WorkScope as the appropriate abstraction to use here in terms of mental model/ownership.”

## Current boundary

`continue_subagent` checks for the spawning transcript in both `RuntimeManager::validate_continued_child_environment` and the database admission transaction. A parent context handoff preserves the ProductConversation and its exact ordinary WorkScope (REQ-BED-030). The resulting transcript has no access to the earlier transcript's children. Each run's result goes to its originating transcript and tool call.

## Proposed scope

- Resolve access through the current parent transcript of the delegating ProductConversation. For an attached child, verify the exact active WorkScope and current execution authority before admitting another run. Use authoritative identities from the existing ownership model (REQ-PROJ-WS-001, ADR-026 and ADR-031).
- For an inline Coordinator child, use durable Coordinator ProductConversation membership for continuity and retain its filesystem-free environment and explicit tool target rules (REQ-GR-007).
- Preserve the spawning transcript as provenance. Bind each new run, instruction, cancellation, and result to the successor's exact invoking call. Preserve earlier accepted outcomes and receipts.
- Specify the inherited access boundary in REQ-SA-012 and its Allium rules. Cover a predecessor's accepted budget-exhausted and explicitly completed runs, repeated handoffs, and an inline Coordinator child. Verify that foreign aggregates, predecessors, and callers with changed or retired WorkScope authority cannot admit a run, and that old deliveries remain attached to their originating calls.

The follow-up from a child transcript's UI is a separate product question.
