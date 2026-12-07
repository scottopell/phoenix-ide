# ADR-365: Child access follows the delegating conversation

- **Status:** Accepted
- **Date:** 2026-12-02
- **Affects:** REQ-SA-012, REQ-BED-030, REQ-PROJ-WS-001, REQ-GR-007

## Context

A parent can resume an eligible child with a new budget. A context handoff
creates a new transcript for the same ProductConversation, but the original
admission check grants access through the spawning transcript. This makes a
handoff lose access to an existing child despite retaining the work and its
execution environment.

## Options considered

1. Reassign children from a predecessor transcript to its successor at handoff.
   This couples delegation to every handoff path and rewrites the source of the
   original delegation.
2. Resolve delegation access through the existing ProductConversation. Keep the
   original WorkScope as the resource boundary for attached children and keep
   exact per-run delivery distinct from access.

## Decision

Use option 2. The current parent transcript can continue eligible children of
the same delegating ProductConversation. An ordinary successor inherits access
within the aggregate's exact active WorkScope and current execution authority. Inline
Coordinator children use Coordinator membership and their existing targeted
tool authority.

Keep the spawning transcript as provenance. Use the new invocation's transcript
and tool call as the destination for its run's result. Earlier runs retain
their original delivery and acceptance records.

## Consequences

- Access survives repeated parent handoffs without reparenting the child or
  copying receipts.
- Admission must verify current transcript membership and exact WorkScope
  authority. Delivery, recovery, and cancellation must resolve the exact run.
