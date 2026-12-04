# List stream: send the list first, then changes

`GET /api/product-conversations/events` (`stream_aggregate_events`, `sse::aggregate_event_stream`) sends only changes. It has no starting state, sequence or resume, so every client reads the list over HTTP and opens the stream separately (web `useConversationsRefresh.ts`, iOS list store). A change that lands between the read and the subscription is missed until the next list read: a conversation deleted or created on another device can show stale (REQ-IOS-005). On iOS the gap is wider, because `URLSession.bytes` reports the stream open only at its first body byte, today the keep-alive 15 s later. A lagging receiver is already closed so the client reconnects and reconciles; keep that.

## Design

Use the pattern the per-conversation stream already uses (`stream_conversation`: subscribe before the snapshot read, then an init event):

1. Server: subscribe to the aggregate broadcast, then read the list, then send it as the first event, then forward changes. Nothing can fall into a gap between read and subscription, and the first bytes go out at once.
2. Give changes a monotonic sequence and stamp the snapshot with the sequence it covers, so a client can drop changes already reflected in the snapshot.
3. Typed wire event via ts-rs (`ui/src/generated/`), valibot schema, parity tests.
4. Clients (web, then iOS) take the first event as the list and drop the separate list read on connect. iOS can use a short deadline for the stream to open.
5. Resume from a sequence after a dropout is out of scope while the list is small; a reconnect re-sends the snapshot.

## Done when
- A deletion and a creation landing between subscribe and first event are reflected (server test).
- Web and iOS reconnect without a separate list read; a stale row from the race cannot occur (client tests).
- REQ-IOS-005 and the relevant web spec state the snapshot-first contract.

Order: after the iOS annotations chain (42003 b, 42005). Server PR first, then one client PR each.

## Outcome

Server: #1394 (list first), #1398 (list again on change), #1406 (`attention`). Web: #1404. iOS: each list stream connection's first event is the list, applied with the reconciliation that the separate list read used to feed; delivery waits for it after a launch, a return or a move. Later lists are applied as they come, and one whose sequence is not above the last applied on its connection is ignored. An attempt that brings no list within its deadline (10 s, doubling to 60 s) ends and another starts. Pull to refresh and the close flow still read the list over HTTP.
