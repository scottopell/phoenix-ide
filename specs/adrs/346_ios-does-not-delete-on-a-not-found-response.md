# ADR-346: iOS does not delete on a not-found response

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-IOS-005

## Context

The app took a 404 to a conversation's stream, or to a Product History request, as proof that the conversation had been deleted, and removed its transcript, snapshot and unsent messages. A server can answer 404 to a stream for any failure to read the conversation from its database, so a fault there destroys what only the device holds.

## Options considered

1. Confirm a 404 by another request. More states, and the second answer comes from the same server.
2. A 404 removes nothing. A conversation deleted while the app was away stays on the device until a list without it is applied.
3. Fix only the server. Phones keep the rule for the next fault, or a proxy's 404.

## Decision

Choose option 2. A 404 shows the conversation, or its history, as unavailable, and a stream is tried again as after any drop. The deletion event, and an applied server list that omits a conversation a list had supplied, still remove it. A 404 counts only together with such an omission, for a conversation still being created: its row goes, and its data if a list had supplied its identity.

## Consequences

- A deleted conversation that was open shows as unavailable until its event or the next list.
- Unsent messages to it stay visible; sending them fails and shows why.
- A chat that no list ever named keeps its snapshot and unsent messages on the device, with no row to reach them.

## References

- ADR-343
