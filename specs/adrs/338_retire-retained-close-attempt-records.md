# ADR-338: Retire retained Close attempt records

- **Status:** Proposed
- **Date:** 2026-12-01
- **Affects:** REQ-GR-015, REQ-WL-002c, REQ-BED-031B, REQ-BED-032, REQ-DWF-CHAT-015, REQ-CR-018; the Close attempt schema

## Context

[ADR-300](300_close-is-a-rerunnable-inspect-then-retire-loop.md) removed the retained Close operation and left the existing tables as a separate migration decision. After the code that wrote those tables was deleted, triggers still consulted them: an attempt left in any phase but `completed` aborted archival, deletion, continuation and sub-agent admission, with no code able to complete it.

REQ-GR-015 also required a mandatory Coordinator notification for each durably recorded Close cleanup failure. ADR-300 Close records no such failure; its result goes to the caller.

## Options considered

1. **Keep the tables and drop only the triggers.** Smallest change, but leaves a large schema with no writer and no reader.
2. **Complete leftover attempts by data migration and keep everything.** The triggers would stay one stray row away from blocking a conversation again.
3. **Drop the tables and their triggers, keeping unrelated rules of shared triggers.** Selected.

## Decision

Choose option 3. Triggers that also enforce other rules are recreated without the Close clause. Mandatory Close events already in the outbox are kept, without a reference to the dropped failure row, and new ones are rejected. The mandatory cleanup-failure clauses of REQ-GR-015 and the Close-attempt settlement clauses of REQ-DWF-CHAT-015 are withdrawn, and REQ-CR-018 no longer preserves approval states captured by historical attempts.

## Consequences

- **Positive:** No leftover Close row can block work, because none can exist.
- **Negative:** Attempt history is deleted: inspection fingerprints, recorded losses, per-resource dispositions and timings. Outcome messages in the transcripts remain.
- **Negative:** On-disk leftovers of old attempts are orphaned as far as Close is concerned. A `completed` attempt is not a cleaned-up one: its outcome may be `archived_cleanup_attention` or `close_incomplete`. Random quarantine paths are recorded in cleanup plans (`.phoenix-delete-<uuid>`) or in the detail of an unretired resource (`.phoenix-close-<hash>`); Close looks only at a worktree's registered path and its retirement path, so it neither finds nor deletes such a directory. The migration logs a best-effort summary: attempt counts, and up to 50 leftovers of at most 1,000 characters each (unretired resources, then quarantine paths, then Git admin directories of attempts with an unretired resource). It does not read the history or failure tables, and it is not a substitute for an export. Removing the directories is left to the owner.
- **Condition:** Before a database holding Close attempts is migrated, its cleanup plans, retirement resources and their history, cleanup failures and their resources are exported in full, with complete paths.
- **Negative:** The change is one-way. Returning to a release that reads these tables requires a matching database restore offline, as [ADR-230](230_simplify-macos-deployment-to-candidate-migration-and-manual-recovery.md) already requires for a downgrade.
- **Negative:** The Coordinator is no longer told of a Close cleanup failure it did not request.
