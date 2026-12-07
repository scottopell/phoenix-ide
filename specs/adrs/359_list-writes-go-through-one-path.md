# ADR-359: List writes go through one path

- **Status:** Accepted
- **Date:** 2026-12-03
- **Affects:** REQ-API-035, REQ-IOS-005, REQ-CONV-001

## Context

ADR-358 made the list stream send the list first, but nothing told the stream when the list changed afterwards: iOS showed another device's create, close or rename only after a pull to refresh, and the web read the list every 5 seconds. A list row is read from nine tables (`conversations`, `product_conversations`, `product_conversation_read_state`, `messages`, `coordinator_watches`, `coordinator_watch_events`, `work_scope_pr_associations`, and the creation jobs that decide whether a new root is listed yet, `product_creation_jobs` and `conversation_creation_jobs`), written by about 150 production statements across 17 files, most inside larger transactions. The database layer has no shared write helper to hang a notification on.

## Options considered

1. **Publish from each writer.** A call at each write site. A missed or future writer leaves the list stale with no failure.
2. **SQLite update and commit hooks** on each pool connection. Catches every writer, but couples the product contract to driver hooks and fires inside transactions that later roll back.
3. **Read the list on a server timer while a client is connected.** No write-side change; a read every second whether or not anything changed, and up to a second of delay.
4. **One write path, checked mechanically.** Every statement that writes one of the nine tables runs through `phoenix_db::list_write`, which counts the write after it executes. An ast-grep rule rejects such SQL elsewhere in production code. The stream waits for the count to move, lets writes settle for 250 ms, takes and releases SQLite's write lock so any transaction open at the count has ended, then reads the list and sends it if it differs. One such reader per lifecycle serves every connected stream in the process.

## Decision

Option 4. Module privacy cannot hide `sqlx` from the rest of the workspace, so the rule carries the enforcement: SQL text naming a list table in a write is an error unless it is the argument of a `list_write` constructor. Counting at execution rather than at commit needs no transaction wrapper; taking the write lock before the read covers a transaction that is still open, and a write that rolls back costs one read of an unchanged list. The count is process-wide, which is correct for the one database a process serves; tests rely on nextest running each test in its own process.

## Consequences

- **Positive:** a new writer to a list table fails `./dev.py check` until it goes through the path; clients can stop polling; a property test over random sequences of list writes, through the real write paths and including rolled-back transactions, checks the stream against the list read.
- **Negative:** every list write bumps a counter; while writes continue, as during an agent turn, the process reads the list at most once per 250 ms per lifecycle, shared by every connected stream, and briefly takes the write lock each time. Each stream that connects reads the list once more for its first event. With no stream connected nothing is read. SQL built at runtime from fragments the rule cannot see, and test code, are outside the check.
- **Keeping the table set in sync:** the rule's table list is checked against the list read itself. A test runs the list read under SQLite's authorizer, which reports every table a statement reads, and requires that set to equal the rule's. A read that joins a new table fails it until the rule, and that table's writers, follow.
- **Neutral:** the list event's sequence is the write count the list covers; it grows on a connection but is not dense.

## References

- ADR-358
- `phoenix_db::list_write`, `Database::settle_list_writes`, `list_snapshots`
- `ast-grep-rules/rust-list-writes-through-list-write.yml`, `tests/devpy/test_list_writes_rule.py`, `list_write_rule_covers_every_table_the_list_reads`
