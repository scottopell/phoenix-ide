# ADR-334: Closed conversations are never unread

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-CONV-027, REQ-API-001

## Context

ADR-252 gives every ProductConversation a read cursor and an unread mark. A closed
conversation could be unread in two ways: output that arrived late, and an explicit
mark, which the web and iOS clients both offered. The user was asked with both stated
and decided: "Never unread". Closed means done.

## Options considered

1. **Keep unread for closed conversations.** Keeps "revisit later" there, on rows that
   load only when History is shown.
2. **Never unread; refuse the mark with an error.** Tells the client, but a released
   iOS client that still offers the action would show a failure.
3. **Never unread; accept the request and store nothing.** The answer states the
   resulting read state, so a client that still offers the action stays correct.

## Decision

Option 3. A closed ordinary conversation derives as read whatever it stores. Marking one
unread writes nothing, in the same statement that checks its lifecycle, and answers
`read`. Marks and cursors stored before it closed are kept and not shown. The web shows
no dot on a closed row, including a cached one, and offers no Mark unread.

## Consequences

- **Positive:** listing Open conversations needs no read state of closed ones.
- **Negative:** late output in a closed conversation is not announced.
- **Negative:** nothing reopens a closed conversation. If something ever does, its stored
  cursor and mark apply again: output since it was last read, or a mark set before it
  closed, shows it as unread.
