# ADR-341: The startup reconcile compares pages

- **Status:** Proposed
- **Date:** 2026-12-01
- **Affects:** REQ-RET-003, `specs/conversation-retrieval/reconciliation.allium`

## Context

Startup compares the retrieval index with every message. It read all messages, with their
display data and images, into one list, then opened a transaction per message. On a database
of 1,239,316 messages the process footprint peaked at 23 to 25 GiB on each of the 15 recorded
starts, on a machine with 32 GB of memory, and the pass took 6 to 13 minutes. Resident memory
does not show this: most of it was compressed or swapped. Of the ten logged passes before this
decision, seven indexed at most one message and none reindexed or pruned any.

## Options considered

1. **Pages, every start.** Same comparison, bounded memory. Still reads all content.
2. **Ids at every start, content in a periodic full pass.** Seconds instead of a full read. A
   changed message whose index write failed waits for the next full pass, and one writer
   commits content before it indexes it.
3. **A dirty table kept by schema triggers.** Exact and small, but a migration, a write on
   every message write, and a mark that an older write must not clear.
4. **A watermark on row id or time.** Misses changes and deletes; the row id of a table
   without an integer primary key is not stable across `VACUUM`.
5. **A comparison in SQL only.** Impossible: the text is a typed extraction (REQ-RET-004).

For the locator check, `message_fts_docsize` is much smaller than the text table and answers
the same question unless the two differ, which needs a damaged index.

## Decision

Option 1. It removes the memory risk and changes no guarantee of REQ-RET-003. The locator
check keeps reading the text table, in pages: REQ-RET-003 treats a corrupt index as something
startup rebuilds, and a check against `docsize` would accept a row whose text is gone.

## Consequences

- **Positive:** memory is bounded by one page of at most 250 messages and 8 MiB of stored
  content, or one larger message, and a message that matches costs no transaction
  of its own.
- **Positive:** image data is not read; the index text does not contain it.
- **Negative:** every start still reads all message content and the whole text table.
- **Negative:** one message larger than memory allows still fails the pass, as before.
- **Negative:** when the locator check finds a difference, its repair is still one transaction
  over both tables.
- **Neutral:** a page cursor over row ids is safe within a pass. `VACUUM` during a pass, by
  another process, could renumber rows and skip some until the next start.
- **Neutral:** options 2 and 3 stay open, and would build on the same comparison.
