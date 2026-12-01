# ADR-317: iOS advances the read cursor only for what is shown

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-IOS-023, REQ-CONV-027

## Context

`POST /api/product-conversations/{id}/read` names no message: the server advances
through the newest row's latest message, and `acknowledged` also clears an explicit
unread mark. A phone shows cached transcripts, rows that were continued elsewhere,
and loses its connection, so a request sent on a guess marks output read that nobody
saw, or clears a mark made since. Conversation payloads carry no ProductConversation
identity; the list does.

## Options considered

1. **Trust the cached list.** No extra request. Marks a continued conversation's
   unseen output read until the list catches up.
2. **Confirm with a list response fetched for each advance.** One extra request per
   advance. Leaves the round trip between the two.
3. **Add a message bound to the request.** Removes both. A server contract change
   that the web client shares.

## Decision

Option 2. Opening, which includes a notification tap for the conversation already
shown, acknowledges in one attempt and everything later only observes. Closed
conversations are never unread (REQ-CONV-027), so their history advances nothing.
Option 3 is filed as a task.

## Consequences

- **Positive:** a phone that is behind, covered or in the background changes nothing.
- **Negative:** an explicit mark survives an opening whose attempt failed, until the
  conversation is opened again.
- **Negative:** one list request per advance, and for Ember one more, since its list
  entry names no row. A debounce bounds bursts, not steady traffic.
- **Negative:** leaving within about a second of a message may leave it unread.
- **Neutral:** output that arrives within the last round trip can still be marked read.

## References

- `ReadCursor`, `AppModel.advanceRead(viewing:advance:showsLatest:)`
- `specs/conversation-ui/requirements.md` REQ-CONV-027
