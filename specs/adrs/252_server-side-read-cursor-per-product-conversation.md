# ADR-252: Server-side read cursor per ProductConversation

- **Status:** Accepted
- **Date:** 2026-11-12
- **Affects:** REQ-CONV-027
- **Related:** ADR-334 (closed conversations are never unread)

## Context

The user wants conversations to show when they hold output the user has not
seen, and wants to explicitly mark a conversation unread as a "revisit later"
workflow. This must cover ordinary ProductConversations and the Global
Coordinator. Phoenix is a server that several clients (browser tabs, the iOS
client, `phoenix-client.py`) view concurrently, and a ProductConversation spans
several transcript rows once it continues.

## Options considered

1. **Browser-local read state (localStorage).** No schema change, but state
   diverges per device and tab, and a fresh browser marks everything unread.
2. **Server-side read cursor keyed by transcript row.** Shared across clients,
   but continuation moves the head to a new row, so the cursor must be migrated
   or every continuation reads as a new conversation.
3. **Server-side read cursor keyed by ProductConversation.** One row per
   aggregate (ordinary or Coordinator) holding the message the user last read
   through plus an explicit unread mark.

## Decision

Option 3. `product_conversation_read_state` holds
`read_through_message_id` and `marked_unread`. Viewing records the head
transcript row's latest message as the cursor and clears the mark. A
conversation is unread when it is marked, or when its latest head message is
not user-authored and differs from the cursor. Comparing identity rather than
order avoids depending on cross-row message ordering or timestamps.

The cursor is recorded at the server's latest message rather than at an id the
client rendered, because client transcripts omit represented continuation
openings and so cannot always name the true latest message.

Several clients may view the same conversation at once, so each read request
states its cause. `acknowledged` (the user opened the conversation or chose
"mark read") advances the cursor and clears the explicit mark. `observed`
(output arrived while the conversation was on screen) advances the cursor but
never clears the mark, so an idle window on one device cannot undo a mark set
from another. Clients advance the cursor only while their window is visible
and focused. Keeping this rule on the server rather than in per-client
suppression state makes the mark authoritative for every client.

## Consequences

- **Positive:** read state is shared by every client and survives
  continuation; the Coordinator needs no special case.
- **Negative:** a message landing between render and the read request is
  treated as read; a focused window counts as the user looking, so two focused
  devices both consume new activity; a user message from another conversation landing last hides
  earlier unseen agent output until the agent replies.
- **Neutral:** the migration seeds every existing ProductConversation as read
  so upgrade does not flood the sidebar.

## References

- `Database::list_product_conversation_read_states`,
  `Database::mark_product_conversation_read`,
  `Database::mark_product_conversation_unread`
- `useAutoMarkProductConversationRead` (UI)
- `specs/conversation-ui/requirements.md` REQ-CONV-027
