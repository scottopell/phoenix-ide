# ADR-353: Child transcripts can hold several bounded runs

- **Status:** Accepted
- **Date:** 2026-12-02
- **Affects:** REQ-SA-003, REQ-SA-004, REQ-SA-010, REQ-SA-012, REQ-BED-008, REQ-BED-026

## Context

Work children in the Close production audit often exhausted their turn budget
after applying edits. The parent could inspect the child's transcript and
finish the work itself. A parent that discovered a failure during integration
also had no way to give the original child a targeted follow-up.

## Options considered

1. Increase the original run's budget and reopen its outcome. This would
   reuse a run identity whose result the parent may already have accepted.
2. Spawn a new child seeded with a handoff. This supplies fresh execution but
   makes the handoff responsible for reconstructing earlier context.
3. Keep the transcript and add a new bounded run on an explicit parent call.
   Prior outcomes retain their identities and the child sees its own history.

## Decision

Use option 3 for budget exhaustion and explicit completion. Give a continuation
one result under its originating call and keep the existing batch behavior for
spawn. Reuse the durable run admission and settlement boundaries, including the
exact submission receipt introduced by ADR-335. Persist the initiating
instruction with its run. Keep closed or interrupted run evidence and require
current authority for each new admission.

## Consequences

- A child can pick up its prior work after a pause or complete a focused new
  instruction after an accepted success.
- The parent retains each result and can distinguish unfinished work from
  failure and success.
- Run identity must reach timers, cancellation, startup repair, and parent
  settlement. Those operations can outlive the runtime that created them.
