# ADR-337: Startup repairs newest rounds

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-BED-007, REQ-SA-003

## Context

Startup closes tool calls that were left without a result. It read the whole history of
every conversation that is not frozen, finished sub-agents included: 524,557 messages and
3.08 GB in a retained production copy, about 39 seconds of a 44 second start. Of the 9,102
interrupted results in that copy, every one closed a call in the newest round its
conversation had when the result was written.

## Options considered

1. **Skip sub-agents that settled before the last repair.** Needs a proof that nothing is
   written to one afterwards.
2. **A durable mark kept by every writer.** Exact, but needs a migration and a backfill
   that is the full read, and a writer that forgets it loses repair silently.
3. **Read each conversation from its newest agent message.** A round is written in one
   transaction, so an open call is in the newest round unless a later agent message was
   written over it.

## Decision

Option 3, after one full pass recorded in `app_settings` when it succeeds. The full pass
repeats when its record is missing, unreadable, of another version, in the future, or 30
days old.

## Consequences

- **Positive:** what startup reads no longer grows with the length of histories.
- **Negative:** it still seeks once per finished sub-agent.
- **Negative:** nothing proves that no path writes an agent message over an open call,
  for example in a conversation that was frozen during the full pass. Such a call waits
  for the next full pass, at most 30 days and a restart later. Repairing it then appends
  the result at the end of the history, not next to its call, as a full pass always has.
- **Negative:** a restored database carries its own record, so a start after a restore may
  repeat the full pass.
- **Negative:** a row whose content does not decode is skipped, and a full pass that skipped
  one is still recorded. A change that makes such rows decode should raise
  `ORPHAN_REPAIR_FULL_PASS_VERSION`, so the next start reads everything again.
- **Neutral:** a build from before this decision ignores the record and reads everything at
  each start. Returning to this one keeps the record, so it reads newest rounds again unless
  the record has expired.
