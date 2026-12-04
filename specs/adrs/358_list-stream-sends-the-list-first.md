# ADR-358: The list stream sends the list first

- **Status:** Accepted
- **Date:** 2026-12-03
- **Affects:** REQ-API-035, REQ-IOS-005, REQ-CONV-001

## Context

`GET /api/product-conversations/events` forwards list changes and nothing else. Clients read the list over HTTP and open the stream separately, so a change that lands between the two is missed until the next list read. On iOS, `URLSession.bytes` reports a stream open only at its first body byte, which was the keep-alive 15 seconds later, so the app requested the list while the stream opened and could not tell an open stream from a stalled one. No server path publishes a list change on the stream at this point: the only one, the hard-delete event, left with permanent delete.

## Options considered

1. **Keep the separate list read.** No server change; the gap and the silent first 15 seconds remain.
2. **Subscribe, then read the list, then send it as the first event, then forward changes, each with a monotonic sequence.** The pattern the per-conversation stream uses for `init`. A reconnect re-sends the list.
3. **Option 2 plus resume from a sequence after a dropout.** Saves re-sending the list on reconnect; needs a replay buffer on the server and cursor bookkeeping on each client, for a list that is small.

## Decision

Option 2. Subscribing before the read means a change is either in the list or delivered after it, and the first bytes go out at once. The snapshot carries the highest sequence sent before the subscription, so a client can tell which later changes the list already reflects. The stream takes the same `lifecycle` query as the list read, so each client receives the list it already asks for. Resume from a sequence is left out while the list stays small.

## Consequences

- **Positive:** a client needs no separate list read on connect or reconnect; the first event tells it the stream is open.
- **Negative:** every connect and reconnect re-reads and re-sends the whole list.
- **Neutral:** nothing publishes a change on the stream yet, so the snapshot's sequence is 0 and clients still learn of later changes by reading the list again.

## References

- `stream_aggregate_events`, `AggregateBroadcaster::subscribe`, `ProductConversationsSnapshot`
- `stream_conversation` (the per-conversation pattern)
- ADR-346
- ADR-359 (the list is sent again when list writes change it)
