# ADR-360: List rows name what they wait for

- **Status:** Accepted
- **Date:** 2026-12-04
- **Affects:** REQ-API-035, REQ-CONV-001

## Context

ADR-359 lets clients learn of list changes from the list stream instead of timers. The web also keeps the transcript rows of conversations that are not open, and reads their state to notify the user when one of them needs attention; without a timer, it rereads those rows only when the list says something about them changed. A row's `presentation` follows its latest state, but folds waiting on a task approval, on an answer, and on a successor for used-up context into one `needs_action` mode. A conversation that switched between two of those changed no list field the client watches, so a "Question asked" notification for a background conversation could be missed.

## Options considered

1. **Reread on any row change, `updated_at` included.** Catches every state write, but rereads on nearly every list event while an agent works.
2. **Name the kind of waiting in the list row.** A switch between kinds changes the row by construction; the client's trigger stays narrow.
3. **Keep a timer for transcript rows.** A backstop that hides what the stream fails to signal.

## Decision

Option 2. Each list row carries `attention`: `task_approval`, `question`, `context_exhausted` (only while no successor continues it), or null. The mapping from conversation state matches every state explicitly, so a new waiting state must be given a value or none on purpose.

## Consequences

- **Positive:** the web can drop its transcript-row timer; a switch between kinds of waiting reaches clients as a list change.
- **Negative:** one more field on every list row, partly overlapping `presentation`.
- **Neutral:** clients that ignore the field are unaffected.

## References

- ADR-359
- `attention` in `api::product_conversations`, `ProductConversationAttentionView`
