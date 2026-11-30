# ADR-314: Task approval offers Continue or Compact and continue

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-PROJ-004, REQ-PROJ-006, REQ-BED-020, REQ-BED-021, REQ-BED-028, REQ-TAT-003, REQ-IOS-013

## Context

Approval offered to continue in place or to start a separate conversation in a fresh worktree. The second choice left uncommitted work behind, created a second environment and conversation, and had its own provisioning path. What it was for is a clean model context after a long discussion.

## Options considered

1. Keep the separate conversation. Keeps its provisioning and provenance path for a context choice.
2. Approve, then ask the client to call continue. A disconnect or restart between the two loses the choice, and an ordinary model turn can start first.
3. Record the approval and the chosen compaction together, and compose the existing continuation.

## Decision

Choose option 3. The approval transaction also writes one row naming the continuation operation. Committing that operation's summary admits automatic successor work even when the aggregate's automatic-continuation setting is off, because the user asked for it explicitly. Retry, overload handling and restart keep the operation identity, so they keep the choice without carrying it in conversation state. The committed handoff names the approved task and its file, which holds the exact plan.

## Consequences

- Both choices keep the ProductConversation, WorkScope, files and processes.
- Independent work is started as its own conversation rather than through approval.
- Clients that send the removed choice are refused. Accepted creation jobs from that choice still complete.
- Downgrade past the migration that adds the row needs a database restore.
