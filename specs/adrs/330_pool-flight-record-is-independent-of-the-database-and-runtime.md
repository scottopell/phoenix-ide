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
3. **Name owners by the call stack at acquire.** Names everything without labels,
   but std's backtrace capture and symbol resolution share one process-wide lock,
   so resolving one stack blocks every acquire: a new way to stall the pool.
4. **Name owners by static labels set at each entry point.** Cheap and unable to
   block, but names only what is labeled, and spawned tasks do not inherit it.

## Decision

Choose option 4, governed by REQ-DEPLOY-007e. The pool's own acquire and release
hooks record owners, so no call site can forget; what it can lack is a label, which
is counted. Storage is a fixed slot per connection, reserved when the connection
opens and freed by `SQLite`'s own destructor for that handle, plus one entry per
acquire the pool can admit, so expiry, close-on-drop and cancelled returns cannot
leave an owner behind. The pool's size is set from the same constant.

sqlx's ping before each acquire is off: the hook asks the connection's worker for
its identity instead, which answers the same liveness question, and the owner is
recorded before that first await.

A watcher thread writes episode records and one line a minute. An episode ends after
four quiet seconds, longer than the gap the probe leaves when its own acquire times
out, so one long starvation stays one episode and keeps its onset record. A second thread only
writes the fatal record, so nothing the watcher does can delay it. Host state is
read only with an episode record, so REQ-DEPLOY-007a's limit on recurring host
sampling stands.

## Consequences

- **Positive:** a starvation or stall names its owners by operation, including an
  acquire that was polled once and abandoned, and a connection that is still held.
- **Negative:** each acquire and each return makes one round trip to the
  connection's worker; acquire drops sqlx's ping, return keeps its own.
- **Negative:** labels are coarse. All HTTP requests share one, and work after a
  response has begun, such as streamed bodies and upgraded connections, has none.
- **Negative:** sqlx's own opening of a connection precedes the hook, so an acquire
  abandoned there is not named; it shows only as an unlisted connection.
- **Negative:** a probe takes one connection once a second, which keeps up to one
  connection from being reaped as idle. A fatal exit waits up to two seconds.
- **Negative:** sqlx does not expose its wait queue, so waiters are not listed.
  Migrations precede the watcher and are not observed. A single blocked worker,
  with others running, is not detected. The unlisted count compares two numbers
  read apart, so a single non-zero value means little.
- **Neutral:** no history, API, UI, metric export, alert or general monitoring
  framework.

## References

- [ADR-259](259_bounded-resource-recorder-reuses-shared-observations.md)
- [ADR-036](036_local-sqlite-authority-loss-fails-stop.md)
- [Deployment requirements](../deployment-info/requirements.md)
