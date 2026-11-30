# ADR-330: The pool flight record is independent of the database and the runtime

- **Status:** Proposed
- **Date:** 2026-11-30
- **Affects:** REQ-DEPLOY-007a, REQ-DEPLOY-007b, REQ-DEPLOY-007e

## Context

Phoenix stopped itself when a pool acquire timed out. Every other fact about that
stop had to be inferred: nothing recorded which operations held the connections,
whether the async runtime was running, or what the host was doing. ADR-259's
resource recorder samples once a minute from the async runtime, is forbidden a
tracking registry, and promises no change to the fatal path, so it cannot answer
those questions and must not be stretched to.

## Options considered

1. **Log more.** Cheap, but a log line written by a stalled runtime or a task
   waiting on the pool is exactly what does not appear when it is needed.
2. **Extend the resource recorder.** Reuses its storage, but breaks its privacy,
   cadence and no-registry rules and its independence from the fatal path.
3. **A separate watcher on its own OS thread, with a small registry of pool
   owners.** Works with the pool empty and the runtime blocked; costs a little on
   every acquire and adds a bounded wait to a fatal exit.

## Decision

Choose option 3, governed by REQ-DEPLOY-007e. Owners are recorded by the pool's own
acquire and release hooks, so no call site changes and no operation can forget.
The call stack at acquire names the operation; no SQL, parameter or row data is
kept. sqlx's ping before each acquire is turned off: the hook asks the connection's
worker for its identity instead, which answers the same liveness question, and the
owner is recorded before the first await. Host state is read only when a record is
written, so REQ-DEPLOY-007a's limit on recurring host sampling stands.

A fixed line of the same facts is logged each minute, so a trend is visible before a
threshold is crossed. It is a log line, not an exported metric or an alert.

## Consequences

- **Positive:** the next starvation or stall names its owners, including an acquire
  that was polled once and abandoned.
- **Negative:** each acquire captures a call stack and registers an owner. Measured
  on one Mac with unoptimized Phoenix code: median 36 to 72 microseconds for a trivial query, once
  per acquire. A probe takes one connection once a second.
- **Negative:** a fatal exit waits up to two seconds for the record.
- **Negative:** sqlx does not expose its wait queue, so waiters are not listed. A
  connection discarded without being returned stays listed until its address is
  reused. A single blocked worker, with others running, is not detected.
- **Negative:** naming a long checkout reads symbols at most once a minute; its cost is
  not measured.
- **Neutral:** no history, API, UI, metric export or general monitoring framework.

## References

- [ADR-259](259_bounded-resource-recorder-reuses-shared-observations.md)
- [ADR-036](036_local-sqlite-authority-loss-fails-stop.md)
- [Deployment requirements](../deployment-info/requirements.md)
