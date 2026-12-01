# ADR-333: Closed conversations load when a surface shows them

- **Status:** Proposed
- **Date:** 2026-11-30
- **Affects:** REQ-API-001, REQ-CONV-001, REQ-CONV-011

## Context

Every open of the web app, and every list refresh, read and sent a row for each
conversation. In a retained production copy 319 of 340 ordinary conversations were
closed, and their read state alone took most of the query's work. The sidebar shows
them only behind its History tab.

## Options considered

1. **Cache the rows on the server.** Keeps the same work on every miss and adds
   invalidation for every writer of a row.
2. **Page the closed rows.** Bounds one response, but still loads rows nothing shows.
3. **Ask for closed rows only while something shows them.** Removes the work, at the
   cost of a request when History or the command palette opens.

## Decision

Option 3. `GET /api/product-conversations` takes `lifecycle`. It defaults to `all`, so
a client that does not send it, such as the iOS app, is unchanged; an unknown value is
an error rather than a silent full list. Every response carries `history_count`, from
the same root predicate as the rows, so History keeps its number without its rows.

The web client asks for `open` unless a visible surface lists closed conversations.
It keeps the closed rows it last loaded, in memory and in the local cache, so History
shows them at once and offline, and refreshes them when shown. What is stored under
the list's cache key is therefore the newest open rows and the newest closed rows,
which can come from two responses.

## Consequences

- **Positive:** the work of opening a page no longer grows with a transcript lookup per
  closed conversation.
- **Negative:** closed rows can be out of date until History is shown. One closed or
  deleted elsewhere is missing or left over until then, in this browser's cache too; the
  count is current.
- **Negative:** while History or the command palette is open, each refresh lists all.
- **Negative:** reconciling after an event stream connects sees only open
  conversations, so a page showing a closed one rereads itself.
