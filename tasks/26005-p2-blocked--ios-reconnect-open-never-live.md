iOS test flake: `ForegroundReconnectTests.testQueuedMessagesAreSentAfterTheListThoughNoEventArrives` failed on main at 1f37349ff (CI run 48223384552) in `open()`'s first wait, before the test does anything of its own: "never: live; ["0.55 GET /api/conversations/X/stream"]" after 60 s.

What the log and code establish:
- The stub server received the conversation stream request (0.55 s) and answers it at once: headers and the `init` event in one send (`StreamServer.route`, `snapshotDelay` 0). So this is not the 42016 class (a stale listener answering instead of the test's own server: there the test's server logged nothing).
- No second `/stream` request came in 60 s, although the first open has a 20 s deadline (`ConversationSession.firstOpenDeadline`) and a timeout retries after ~1 s. So either (a) the headers arrived, the session went `.live`, and the `init` event was never decoded into a snapshot (`hasStreamSnapshot` stayed false), or (b) `PhoenixAPI.openBytes` hung past its deadline: its `withThrowingTaskGroup` returns only once every child has ended, so a `URLSession.bytes(for:)` child that does not end on cancellation holds the whole open, and no retry ever runs.
- The failure message cannot tell (a) from (b): it does not include `session.connection`.

Not reproduced: the class 10 of 10 and the full unit suite 3 of 3 on an iPhone 17 Pro simulator at main (with a probe printing the connection state on failure; it never failed).

Done: the deadline of `PhoenixAPI.openBytes` can no longer be held (`Deadline.race`), and every live wait in `ForegroundReconnectTests` now reports the stream state (connection, snapshot received, last sequence) on failure. Still open: whether this failure was (a) or (b); the next occurrence's message says which.

Blocked (2026-12-11): on the next failure of this test, whose message now carries the stream state that tells (a) from (b). Nothing to do until it fails again.
