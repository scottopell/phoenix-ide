# ADR-335: Accepting a submission answers its call

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-SA-003

## Context

A sub-agent that submits a result or an error ends with an assistant message whose
tool call had no result. The next startup found the open call and wrote one. In a
retained production copy that was 9,388 of the 9,393 results startup repair had ever
written, so a repair meant for interrupted work ran for every sub-agent that finished
normally, and until a restart the child's history could not be replayed to a model.

## Options considered

1. **Persist the round with its result, then the terminal.** Reuses the round writer,
   but a crash between the two leaves a receipt for a submission nothing accepted, and
   that writer also commits the terminal state before the terminal cause.
2. **Write the receipt when accepting the submission.** One transaction holds the
   child's state, its terminal cause and the receipt.
3. **Keep repairing at startup.** No change, and every start pays for it.

## Decision

Option 2. The transaction that records the terminal reads the child's newest assistant
message and, when it carries exactly the accepted submission, writes the receipt startup
repair would have written, with the same identity. It does not compare
clocks: the message is read under the write lock, so it is the one being accepted. The
runtime allocates the receipt's sequence only when it is about to be inserted and
publishes it. If the transaction then fails, the attempt is retried under another number
and an update that changes nothing uses the first, so a client neither waits for a number
nothing uses nor shows a failure that is not final. Every failed attempt that took a
number needs one of these, because holding the number open would stall every event after
it. An unclassified commit passes nothing on: it may be the receipt, and the runtime
stops.

## Consequences

- **Positive:** a receipt exists exactly when the acceptance does, and a finished child's
  history is complete at once.
- **Positive:** a crash before acceptance still leaves an open call, and startup repair
  still marks it interrupted.
- **Negative:** children that ended any other way while a call was open, and children
  accepted outside the runtime, still depend on startup repair.
