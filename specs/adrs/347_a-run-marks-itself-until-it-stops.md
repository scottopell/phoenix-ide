# ADR-347: A run marks itself until it stops, and a panic keeps its addresses

- **Status:** Proposed
- **Date:** 2026-12-01
- **Affects:** REQ-DEPLOY-006B, REQ-DEPLOY-006C

## Context

A server that dies is restarted by its service manager, and nothing says it happened. A
panic leaves a message and a location, with no backtrace. Released macOS executables are
stripped: every frame resolves to `__mh_execute_header`. Keeping the symbol table would
take the executable from 47.8 to 68.8 MB, and from 14.0 to 17.0 MB compressed.

## Options considered

1. **A row in the database.** Unavailable exactly when the database is why the run ended.
2. **An existing log or recorder.** The log cannot be told from one that was rotated, and the
   resource recorder says when a run was last seen, not how it ended.
3. **A file that a run removes when it stops.** Removing it loses the lock that tells a dead
   run from one still running.
4. **A locked file that a run empties when it stops.**

For the backtrace: `std::backtrace` alone prints no address for a frame it cannot name, and
stores every frame of the stack before anything can be bounded.

## Decision

Option 4. The lock is held by the process, so the system releases it however the process
ends. Addresses are read from the unwinder into a fixed array; names come from
`std::backtrace`, only for a stack that fits in that array.

## Consequences

- **Positive:** every way of dying looks the same to the next start, with no handler that has
  to run while dying.
- **Neutral:** a stop that a service manager ends by force is common, because a shutdown may
  take longer than it allows. The signal handler records that a stop was requested, so such
  an end is shown as a stop that did not finish, not as an unclean one. A panic, an abort
  or a fatal exit marks the run as failed, which a stop request does not soften.
- **Negative:** in a released macOS executable the addresses can be named only with a symbol
  file of the same link, which is not kept.
- **Negative:** the stop signals keep a handler of this process below the runtime's own.
- **Negative:** only the previous run is known, so a restart loop shows its last crash only,
  and only the latest fatal record is kept.
- **Negative:** a run that could not lock or write the mark leaves none, and says so in its log.
  When it could not write, the older mark stays and is reported again.
- **Negative:** a build from before this decision ignores the mark, so after a rollback and a
  return the notice can be old. It shows the dates of the run it is about.
- **Negative:** the last recorded sign of life is the start of the run when the health thread
  did not start.
- **Negative:** a file system that does not answer holds a startup or a shutdown at the mark.
- **Neutral:** a clock that moved can place diagnostics outside the run that wrote them.
