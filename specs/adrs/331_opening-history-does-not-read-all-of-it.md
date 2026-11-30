# ADR-331: Opening history does not read all of it

- **Status:** Proposed
- **Date:** 2026-11-30
- **Affects:** REQ-API-030, REQ-API-034, REQ-CONV-023

## Context

A history open returns about 50 messages, and its work follows the size of the aggregate in three ways.

- Messages: the aggregate read counts every message of every member (`get_conversation_on`, `message_count`). The page query joined every message too, until it was changed to read members newest first.
- Content: `continuation_handoff_on` reads the full continuation and accepted opening of every boundary to answer one boolean. On a production clone that is 6.0 MB for Ember's 76 members.
- Members: the response carries every boundary, and `AggregateCursor` carries a generation and a ceiling for every member, in the request URL.

The cursor growth is a failure, not only a cost. Ember's cursor is 23,491 bytes. In local checks HTTP/2 refused a 17,000-byte cursor and Ember's own with 431, and HTTP/1.1 refused a 214-member cursor with 414. The web client retries a stale cursor only on 400. The HTTPS server offers HTTP/2 first and keeps hyper's 16 KiB header default. The clone's longest member chains are 251, 228, 119, 92, 76 (Ember) and 61.

A content-free roster of every member takes 12 to 19 ms on that clone for chains of 76 to 251 members, repeat runs, through Python's SQLite.

## Options considered

1. **Page boundaries.** The open returns boundaries of its window; a second paged read serves the rest. Work is constant in members. It needs member ordinals that do not come from walking the chain, a consistency rule between two reads, and on-demand resolution of unloaded targets.
2. **Content-free roster, position cursor.** The open keeps every boundary but reads no content for members outside the page. The cursor names one position. Work is linear in members, at about 0.1 ms each on the clone.
3. **Move today's cursor into the request body.** Removes the size refusals and nothing else.
4. **Keep the contract and cache the aggregate.** Hides the cost and adds invalidation.

## Decision

Not made. The requirements on this branch state option 1, so that its cost can be reviewed against options 2 and 3 before one is accepted.

## Consequences

- **Positive:** history cost becomes a checkable property of the read, as SQLite steps and rows rather than milliseconds.
- **Negative:** option 1 changes the web rail, deep links, live opening reconciliation and the shared ordinary read together.
- **Neutral:** the default `handoff_metadata` projection used by Swift keeps its summaries.

## References

- [ADR-121](121_web-history-selects-original-boundary-messages.md).
- [API requirements](../api/requirements.md), REQ-API-030 and REQ-API-034; [Conversation UI requirements](../conversation-ui/requirements.md), REQ-CONV-023.
- `AggregateCursor`, `history_boundaries`, `continuation_handoff_on`, `get_conversation_on`, `fetchOlderSnapshotWithFreshCursor`.
