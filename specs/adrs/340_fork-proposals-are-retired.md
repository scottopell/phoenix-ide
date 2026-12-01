# ADR-340: Fork proposals are retired

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-PROJ-033, REQ-PROJ-036, REQ-CLI-010

## Context

`propose_task` has one meaning: it stops the conversation for review. The earlier nonblocking meaning, a fork proposal approved into a separate conversation, has no remaining producer. Its review screen, API, resolution actor, deterministic Git recovery and startup sweep still run. Resolving an old proposal can create a worktree and branch, commit a task file, and force-remove recovery paths.

## Options considered

1. Keep resolution for old proposals. Retains Git mutation and recovery code for records nothing creates.
2. Delete the code and the records. Loses history that users may still read.
3. Delete the code, dismiss pending proposals in the database, and keep every record and resource.

## Decision

Choose option 3. Migration 197 marks pending `fork_proposals` rows dismissed and touches nothing else. The table, its resolved rows, the conversations already created from proposals, and their worktrees and branches remain. No code reads, resolves or cleans up proposals.

## Consequences

- An old fork proposal appears in its transcript as its recorded tool result, without status, navigation or actions.
- A worktree or branch left by an interrupted proposal resolution stays until the user removes it.
- Fork creation's writer of `.phoenix/` to `.git/info/exclude` is gone. Ordinary detached creation has its own and still writes it.
- The `seeded_llm_requesting` state and `seeded_fork` occurrence remain readable because conversations created from proposals can hold them.

## References

- ADR-313, ADR-315
- `retire_fork_proposals.sql`
