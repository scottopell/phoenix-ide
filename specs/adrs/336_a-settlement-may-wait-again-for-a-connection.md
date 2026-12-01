# ADR-336: A settlement may wait again for a connection it never got

- **Status:** Proposed
- **Date:** 2026-11-30
- **Affects:** REQ-DWF-043

## Context

ADR-036 stops the process when a required settlement cannot establish its durable
fact, because an ordinary database error proves neither commit nor non-commit. A
pool acquire that times out is a different case: the caller holds no connection, so
none of its statements has been issued. Treating it as lost authority ends every
conversation because one write waited behind busy connections. The user approved a
bounded retry for exactly this case.

## Options considered

1. **Keep failing at the first timeout.** Simplest; one starved write stops Phoenix.
2. **Retry the settlement on any pool or database error.** Covers more, but an error
   after acquisition may follow a commit: it would retry an ambiguous write.
3. **Wait again inside acquiring the connection, bounded.** Retries only where the
   type returned proves nothing was issued; cannot see any later error.
4. **Abandon a write that never began and keep the process up.** Best behavior for a
   user's Stop, but a new settlement outcome and a larger change than was approved.

## Decision

Choose option 3, for the writes that settle a required completion. The retry is a
loop around taking a connection; `BEGIN` and everything after it run once. The two
reads before the save wait too: the last settlement of every round makes them, so
without them every single-tool round would still stop the process. The pool's hooks
report every other connection the settlement takes, and after one nothing waits. One
settlement waits again at most twice within thirty seconds, shared by all its
writes and both reads. Shutdown and a closed fence end the wait. A user's Stop does
not. During the save's wait it is observed and interrupts the batch's resources at
once; during a read's wait nothing polls for it, so it is observed by the save that
follows. Either way it applies when the write settles, before any launch.

## Consequences

- **Positive:** a short starvation no longer ends every conversation.
- **Negative:** a conversation whose write cannot get a connection can stall for up
  to about sixty seconds, thirty in the pool's own timeout and thirty more, before
  the process stops as before. A Stop on it applies only then.
- **Negative:** only these writes and those two reads are covered. Other settlement
  reads, a completed cancellation's writes and the direct-turn terminal write still
  fail at the first timeout, and each disables later waits of its settlement.
- **Negative:** the hooks see the settlement's own task only. A connection taken by a
  task the settlement spawned or asked does not stop it waiting. Such tasks were
  found by reading the code: the next calls' preparations, model request and its
  accounting rows, tool metrics and sub-agent admission. Each
  writes its own facts, under its own error handling. Direct-turn materialization
  writes in a spawned task that its caller awaits, but only the direct-turn worker
  sends the event that reaches it, and no settlement generates that event.
- **Negative:** the pool's own timeout is thirty seconds too, so this is normally one
  further attempt, and it rejoins the pool's queue at its tail. Two is only a limit.
- **Negative:** during a read's wait the conversation polls nothing: control work and
  forced tool cutoffs pause until it ends.
- **Negative:** another bash wait settling in the same batch can end the wait early,
  because the batch's earliest cutoff bounds every settlement in it.
- **Negative:** a coordinated shutdown during the wait fails the settlement, so the
  process can exit 70 instead of cleanly.
- **Neutral:** a direct turn's thirty-second claim can expire while its runtime waits,
  and the worker may claim it again. The write that starts the turn checks its attempt
  in its own transaction, so a replaced attempt cannot start it.
- **Neutral:** authority-loss rules for anything after acquisition are unchanged.

## References

- [ADR-036](036_local-sqlite-authority-loss-fails-stop.md)
- [ADR-330](330_pool-flight-record-is-independent-of-the-database-and-runtime.md)
