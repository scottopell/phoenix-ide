# ADR-343: Permanent delete is removed

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-BED-031B, REQ-BED-032, REQ-API-006

## Context

Conversations had two irreversible exits: Close, which inspects and keeps the transcript in History, and permanent delete, which removed rows for one conversation or a whole chain. Delete carried its own admission, busy checks, cascade, commit classification and events. Its entry points were the History menu, two API routes and an offline queue.

## Options considered

1. Keep permanent delete. Retains a second exit with its own recovery rules.
2. Remove delete and every primitive it used. Also rewrites creation cleanup, sub-agent end and the storage layer.
3. Remove the entry points and code reachable only through them, and keep primitives that other features share.

## Decision

Choose option 3. `POST /api/conversations/{id}/delete` remains, only to discard a creation that never finished; every other conversation is refused. `DELETE /api/chains/{rootId}` is gone. Queued offline deletes from an older UI are dropped without being sent.

## Consequences

- Phoenix offers no way to erase an established conversation, including one that contains a pasted secret.
- `DELETE /api/chains/{rootId}` answers 405, not 404, because GET stays on that path. Clients read 404 as "already deleted" and would remove their local copy.
- The row-delete primitives and the `conversation_hard_deleted` event remain. Discard still emits the event.
- A worktree or branch is never removed by any of this; see ADR-342.

## References

- `discard_unfinished_creation`
- ADR-342
